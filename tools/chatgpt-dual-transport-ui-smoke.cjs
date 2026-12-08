// Shipped desktop/mobile/workflow UI against private IPC/HTTP fixtures; no model or native app.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const puppeteer = require(process.env.LINGER_PUPPETEER_PATH || path.join(process.env.TEMP || require('node:os').tmpdir(), 'linger-mobile-probe/node_modules/puppeteer-core'));
const repo = path.resolve(__dirname, '..');
const desktopRoot = path.join(repo, 'frontend');
const mobileRoot = path.join(repo, 'src-tauri/src/mobile/web');
const output = path.resolve(process.argv[2] || path.join(repo, '.linger-recon/dual-transport-implementation/ui-tests'));
fs.mkdirSync(output, {recursive:true});
const project = process.argv.includes('--mac')?'/Users/fixture/dual-transport':'C:/fixture/dual-transport';
const routingError = process.env.LINGER_TEST_SEND_ERROR || 'ChatGPT 账号工作区连接超时，请检查网络或切换可用的代理节点后重试。';
const tinyImage = path.join(output, 'image.png');
fs.writeFileSync(tinyImage, Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+j15kAAAAASUVORK5CYII=', 'base64'));
const settings = fs.readFileSync(path.join(__dirname, 'settings-smoke.cjs'), 'utf8');
const desktopResponses = new Function(settings.slice(settings.indexOf('const settingsJson ='), settings.indexOf('const stubJs =')) + '\nreturn responses;')();
desktopResponses.get_state.sessions = [{id:'chatgpt-original',platform:'chatgpt',title:'Original',workspace:project,messages:[]}];
desktopResponses.get_state.activeSessionId = 'chatgpt-original';
desktopResponses.get_state.bridgeCwd = project;
const catalog = {ok:true,engine:'chatgpt',model:'fixture-model',effort:'low',serviceTier:'',
  models:[{id:'fixture-model',label:'Fixture model',efforts:[{id:'low',label:'轻度'}],params:[]}],
  modelLabel:'Fixture model',effortLabel:'轻度',applied:true};
const desktopStub = `
localStorage.clear();localStorage.setItem('linger:client-engine','chatgpt');
if(location.search==='?legacy')localStorage.setItem('linger.desktopOutbox.v1',JSON.stringify({'chatgpt-original':[{_key:'ob-legacy',type:'text',draft:'Legacy ambiguous question'}]}));
window.__responses=${JSON.stringify(desktopResponses)};window.__calls=[];window.__created=[];window.__confirm='match';window.__sendMode='ok';
window.__routingError=${JSON.stringify(routingError)};
const listeners=new Map();let counter=1;
window.__emitState=()=>{for(const [id,row]of listeners)if(row.event==='linger:state')window['_cb'+row.handler]({event:row.event,id,payload:structuredClone(__responses.get_state)});};
window.__TAURI_INTERNALS__={invoke:async(cmd,args={})=>{
  __calls.push([cmd,structuredClone(args)]);
  if(cmd==='plugin:event|listen'){const id=counter++;listeners.set(id,args);return id;}
  if(cmd==='plugin:event|unlisten'){listeners.delete(args.eventId);return null;}
  if(cmd==='set_active_session'){__responses.get_state.activeSessionId=args.id;__emitState();return null;}
  if(cmd==='get_recent_workspaces')return [${JSON.stringify(project)}];
  if(cmd==='linger_workspace_branches')return {};
  if(cmd==='linger_compose_catalog'||cmd==='linger_get_session_model'||cmd==='linger_get_chatgpt_models')return ${JSON.stringify(catalog)};
  if(cmd==='linger_create_chatgpt_desktop_session'||cmd==='linger_create_acp_session'){
    const engine=args.engine||'chatgpt',row={id:engine+'-created-'+counter++,platform:engine,workspace:args.cwd,messages:[],draft:true};
    if(engine==='chatgpt'&&__confirm==='match')row.chatgptTransport=args.transport||'desktop';
    __responses.get_state.sessions.push(row);
    return {ok:true,sessionId:row.id,draft:true,...(__confirm==='match'?{transport:args.transport||'desktop'}:{})};
  }
  if(cmd==='submit_reply'||cmd==='submit_reply_payload'){
    if(__sendMode==='held'){
      const outcome=await new Promise(resolve=>window.__releaseSend=resolve);
      if(outcome==='rejected')throw new Error('fixture delayed refusal');
    }
    if(__sendMode==='busy')return false;
    if(__sendMode==='offline')throw new Error('fixture desktop disconnected');
    if(__sendMode==='routing-timeout')throw new Error(__routingError);
    if(__sendMode==='unknown-string')throw '[delivery_unknown] fixture uncertain IPC string';
    if(__sendMode==='unknown')throw Object.assign(new Error('[delivery_unknown] fixture uncertain send'),{deliveryUnknown:true});
    const row=__responses.get_state.sessions.find(s=>s.id===args.sessionId);if(row){row.messages.push({id:'fixture-user-'+counter++,role:'user',body:args.text,ts:Date.now()});__emitState();}return true;
  }
  return structuredClone(__responses[cmd]??null);
},transformCallback:cb=>{const id=counter++;window['_cb'+id]=cb;return id;},
metadata:{currentWindow:{label:'linger-authorized-main'},currentWebview:{label:'linger-authorized-main'}},plugins:{path:{sep:'\\\\',delimiter:';'}}};`;
const sessions = [
  {id:'chatgpt-existing',platform:'chatgpt',title:'Legacy existing',workspace:project,messages:[],lastTs:200,messageCount:0},
  {id:'chatgpt-silent-existing',platform:'chatgpt',chatgptTransport:'silent',title:'Silent existing',workspace:project,messages:[],lastTs:100,messageCount:0},
  {id:'claude-existing',platform:'claude',title:'Claude existing',workspace:project,messages:[],lastTs:50,messageCount:0},
];
const requests=[], streams=new Map();
let mobileConfirmation='match', mobileReplyMode='ok', mobileReceiptMode='unknown', mobileRuntimeStatus='', revision=0;
const mobileFrame = view => ({sessions,viewSessionId:view||null,activeSession:sessions.find(s=>s.id===view)||null,
  bridgeConnected:true,chatgptPortUp:false,composerLive:{},busyAuto:{sessions:{},sent:{},pending:[],draftSessionIds:[]},
  waitSnapshot:{queueLength:0,pendingWaits:[],sessionQueueCounts:{},sessionFronts:{},sessionRuntimeStatuses:mobileRuntimeStatus&&view?{[view]:{status:mobileRuntimeStatus}}:{}},
  outbox:[],outboxCounts:{},ts:++revision});
const push = () => {for(const entry of streams.values())entry.res.write('event: state\ndata: '+JSON.stringify(mobileFrame(entry.view))+'\n\n');};
const template={schemaVersion:1,id:'fixture',revision:1,name:'Dual transport workflow',workspace:project,runtimeFiles:[],verificationCommands:[],
  limits:{maxReworks:1,stepTimeoutMs:1800000,runTimeoutMs:7200000},steps:[
    {id:'plan',name:'ChatGPT plan',role:'plan',target:{engine:'chatgpt',model:null,mode:null,sessionId:null},instruction:'Plan',inputs:[],repairTarget:null,confirmAfter:false},
    {id:'execute',name:'Grok execute',role:'execute',target:{engine:'grok',model:null,mode:null,sessionId:null},instruction:'Execute',inputs:['plan'],repairTarget:null,confirmAfter:false},
  ]};
const pausedRun={id:'run-fixture',revision:1,definition:template,status:'paused',currentStep:0,requirement:'Fixture task',
  attempts:[{stepIndex:0,status:'queued',prompt:'Fixture queued'}],artifacts:[],startedAt:Date.now(),updatedAt:Date.now()};
const workflowStub = `window.__calls=[];window.__legacyCatalog=false;window.__dropTransport=false;window.__templates=[${JSON.stringify(template)}];window.__runs=[${JSON.stringify(pausedRun)}];
window.__TAURI_INTERNALS__={transformCallback:fn=>{window.__workflowEvent=fn;return 1;},invoke:async(cmd,args={})=>{
  __calls.push([cmd,structuredClone(args)]);
  if(cmd==='plugin:event|listen')return 1;
  if(cmd==='workflow_catalog')return {templates:[${JSON.stringify(template)}],executionEnabled:true,capabilities:[],...(__legacyCatalog?{}:{chatgptTransports:['desktop','silent']})};
  if(cmd==='workflow_list')return __templates;
  if(cmd==='workflow_runs')return __runs;
  if(cmd==='workflow_sessions')return [{id:'chatgpt-silent-existing',title:'Silent existing',chatgptTransport:'silent'},{id:'chatgpt-existing',title:'Legacy existing'}];
  if(cmd==='workflow_models')return ${JSON.stringify(catalog)};
  if(cmd==='workflow_save'){const d=structuredClone(args.definition);d.revision++;if(__dropTransport)d.steps.forEach(s=>delete s.target.transport);__templates=[d];return d;}
  if(cmd==='workflow_start'){const r=structuredClone(__runs[0]);r.definition=args.definition;r.status='running';__runs=[r];return r;}
  if(cmd==='workflow_retarget'){const r=structuredClone(__runs[0]);r.revision++;r.definition.steps.find(s=>s.id===args.stepId).target=structuredClone(args.target);if(__dropTransport)r.definition.steps.forEach(s=>delete s.target.transport);__runs=[r];return r;}
  if(cmd==='workflow_get_run')return __runs[0];
  throw Error('unexpected '+cmd);
}};`;
function serveFile(res,file,inject){
  if(!fs.existsSync(file)||!fs.statSync(file).isFile()){res.statusCode=404;res.end();return;}
  res.setHeader('content-type',file.endsWith('.js')?'text/javascript; charset=utf-8':file.endsWith('.css')?'text/css; charset=utf-8':file.endsWith('.html')?'text/html; charset=utf-8':'application/octet-stream');
  let content=fs.readFileSync(file);if(inject)content=content.toString().replace('<head>','<head><script>'+inject+'</script>');res.end(content);
}
const server=http.createServer(async(req,res)=>{
  const url=new URL(req.url,'http://fixture'),route=url.pathname;
  if(route==='/desktop')return serveFile(res,path.join(desktopRoot,'index.html'),desktopStub);
  if(route==='/workflow'){
    res.setHeader('content-type','text/html; charset=utf-8');return res.end('<!doctype html><html><head><meta charset="utf-8"><link rel="stylesheet" href="/assets/linger-workflows.css"></head><body><button id="workflow-launch" onclick="lingerWorkflows.open()">工作流</button><script>'+workflowStub+'</script><script defer src="/assets/linger-workflows.js"></script></body></html>');
  }
  if(route.startsWith('/api/')){
    let raw='';for await(const chunk of req)raw+=chunk;const body=raw?JSON.parse(raw):{};
    requests.push({route,method:req.method,body,query:Object.fromEntries(url.searchParams)});const json=value=>{res.setHeader('content-type','application/json');res.end(JSON.stringify(value));};
    if(route==='/api/events'){
      res.writeHead(200,{'content-type':'text/event-stream'});const id=url.searchParams.get('client'),entry={res,view:null};streams.set(id,entry);
      res.on('close',()=>{if(streams.get(id)===entry)streams.delete(id);});return push();
    }
    if(route==='/api/state')return json(mobileFrame(url.searchParams.get('view')));
    if(route==='/api/view'){const entry=streams.get(url.searchParams.get('client'));if(entry)entry.view=body.sessionId;return json({ok:true,frame:mobileFrame(body.sessionId)});}
    if(route==='/api/claude/models')return json({ok:true,engine:'claude',model:'claude-a',mode:'default',
      models:[{id:'claude-a',label:'Claude A',effortHeading:'Effort',efforts:[{id:'low',label:'Low',default:true}],params:[{id:'fast',name:'Fast mode',tooltip:'Faster responses on supported models',values:[{value:'on',label:'On'},{value:'off',label:'Off',default:true}]}]},
        {id:'claude-b',label:'Claude B',efforts:[{id:'high',label:'High',default:true}]},{id:'claude-c',label:'Claude C'}],
      modes:[{id:'default',name:'正常'},{id:'agent-custom',name:'Agent Custom'}]});
    if(route==='/api/connection')return json({ok:true,protocolVersion:1,workspaceId:'fixture-workspace',userId:null,generation:1,capabilities:['account-switch-v1','workspace-guard-v1']});
    if(route==='/api/session-model'||route.endsWith('/models'))return json(catalog);
    if(/^\/api\/(chatgpt|claude|kiro)\/create$/.test(route)){
      const engine=route.split('/')[2],id=engine+'-created-'+sessions.length;
      const row={id,platform:engine,workspace:body.cwd,title:id,messages:[],lastTs:Date.now(),messageCount:0};
      if(engine==='chatgpt'&&mobileConfirmation==='match')row.chatgptTransport=body.transport||'desktop';sessions.push(row);
      json({ok:true,sessionId:id,draft:true,...(mobileConfirmation==='match'?{transport:body.transport||'desktop'}:{})});push();return;
    }
    if(route==='/api/reply'){
      if(mobileReplyMode==='unknown')return json({ok:false,deliveryUnknown:true});
      const row=sessions.find(s=>s.id===body.sessionId);if(row){row.messages.push({id:'user-'+row.messages.length,role:'user',body:body.text,ts:Date.now()});row.messageCount=row.messages.length;}return json({ok:true});
    }
    if(route==='/api/reply-status')return json(mobileReceiptMode==='accepted'?{ok:true}:{ok:false,deliveryUnknown:true});
    if(route==='/api/mirror/subscribe'||route==='/api/mirror/get')return json({composerId:body.composerId,order:[],steps:[],totalSteps:0});
    return json({ok:true,models:[],clients:[],commands:[],steps:[]});
  }
  if(route.startsWith('/phone/'))return serveFile(res,path.join(mobileRoot,route==='/phone/'?'index.html':route.slice(7)));
  if(route.startsWith('/format-assets/'))return serveFile(res,path.join(desktopRoot,'assets',path.basename(route)));
  if(['/mirror-history.js','/artifacts.js','/artifacts.css'].includes(route))return serveFile(res,path.join(desktopRoot,'assets','linger-'+route.slice(1)));
  if(route.startsWith('/assets/'))return serveFile(res,path.join(desktopRoot,route.slice(1)));
  if(['/workflows.js','/workflows.css','/dev-teams.js','/dev-teams.css'].includes(route))return serveFile(res,path.join(desktopRoot,'assets','linger-'+route.slice(1)));
  const mobileFile=path.resolve(mobileRoot,route.slice(1));
  if(mobileFile.startsWith(mobileRoot+path.sep)&&fs.existsSync(mobileFile))return serveFile(res,mobileFile);
  res.statusCode=404;res.end();
});
const results=[];
const selectedCase = process.argv.includes('--case') ? process.argv[process.argv.indexOf('--case') + 1] : '';
async function checked(name,fn){if(selectedCase&&!name.includes(selectedCase))return;await fn();results.push({name,passed:true});console.log('PASS: '+name);}
// Dismiss controls require a real pointer press before click. A bare DOM
// click skips that guard and leaves old compose dialogs over later cases.
async function tap(page,selector){
  const node=await page.$(selector);assert.ok(node,'Control exists: '+selector);
  try{
    const box=await node.boundingBox();
    if(!box||!box.width||!box.height){
      const point=await node.evaluate(node=>{
        let parent=node.parentElement;
        while(parent){
          const rect=parent.getBoundingClientRect();
          if(rect.width&&rect.height){parent.scrollIntoView({block:'nearest'});const r=parent.getBoundingClientRect();return {x:r.x+r.width/2,y:r.y+r.height/2};}
          parent=parent.parentElement;
        }
      });
      if(point)await page.mouse.move(point.x,point.y);
    }
    await node.evaluate(node=>node.scrollIntoView({block:'center',inline:'nearest'}));
    // Lists can animate/reorder between controls. Locator waits for a stable,
    // visible target before the real pointer press instead of clicking an old
    // center while a newly rendered row is still moving.
    await page.waitForFunction(selector=>{
      const node=document.querySelector(selector);
      if(!node||node.closest('[hidden],[inert]'))return false;
      const box=node.getBoundingClientRect();
      if(!box.width||!box.height)return false;
      const hit=document.elementFromPoint(box.x+box.width/2,box.y+box.height/2);
      return hit===node||node.contains(hit);
    },{},selector);
    await page.locator(selector).click();
  }finally{await node.dispose();}
}
async function openDesktop(page,engine='Chatgpt'){
  await page.evaluate((engine,project)=>window['lingerOpen'+engine+'Compose']({paths:[project],preferred:project,current:project,onCreated:v=>window.__created.push(v)}),engine,project);
  await page.waitForSelector('.linger-compose textarea',{visible:true});
  await page.waitForFunction(()=>{
    const box=document.querySelector('.linger-compose textarea');
    return box&&!box.closest('[hidden],[inert]');
  });
}
async function openMobile(page){
  if(!await page.$eval('#chat-screen',n=>n.hidden))await tap(page,'#back-btn');
  await page.waitForFunction(()=>!document.querySelector('#compose-btn').disabled);
  await tap(page,'#compose-btn');await page.waitForSelector('#create-mode-sheet:not([hidden])');
  await tap(page,'#create-conversation');await page.waitForSelector('#compose-sheet:not([hidden])');
  await page.waitForFunction(()=>!document.querySelector('#compose-send').disabled);
}
async function sendDesktopDraft(page,text){
  await page.$eval('.linger-ui-composer__editable',(node,text)=>{node.textContent=text;node.dispatchEvent(new InputEvent('input',{bubbles:true,inputType:'insertText',data:text}));},text);
  await page.waitForFunction(()=>!document.querySelector('.linger-ui-composer__send-inline').disabled);
  await tap(page,'.linger-ui-composer__send-inline');
}
async function selectPhoneChatgpt(page){
  await page.waitForSelector('#engine-more',{visible:true});
  await tap(page,'#engine-more');
  await tap(page,'.engine-filter-wrap [data-engine="chatgpt"]');
}
async function phoneReceipt(page, id) {
  return page.evaluate(async id => {
    const store = await LingerAccountStore.AccountStore.open();
    try { return await store.tx(['submissions'], 'readonly', s => new Promise(resolve => {
      const r = s.submissions.getAll(); r.onsuccess = () => resolve(r.result.find(row => row.requestId === id));
    })); } finally { store.db.close(); }
  }, id);
}
async function main(){
  const previous=path.join(output,'result.json');if(fs.existsSync(previous))fs.copyFileSync(previous,path.join(output,'attempt-'+Date.now()+'.json'));
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
  const origin='http://127.0.0.1:'+server.address().port;
  const browser=await puppeteer.launch({executablePath:process.env.CHROME_PATH || (process.platform==='darwin'?'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome':'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe'),headless:true,args:['--no-first-run','--disable-gpu']});
  process.once('SIGINT',async()=>{try{await browser.close();}finally{for(const entry of streams.values())entry.res.end();server.close();process.exit(1);}});
  let current;
  try{
    const desktop=await browser.newPage();current=desktop;desktop.setDefaultTimeout(10000);
    if(process.argv.includes('--mac'))await desktop.setUserAgent('Mozilla/5.0 (Macintosh; Intel Mac OS X 14_7) AppleWebKit/537.36 Chrome/130.0.0.0 Safari/537.36');
    // This is an isolated browser fixture, never the native desktop WebView.
    await desktop.setViewport({width:1280,height:820});
    const desktopErrors=[];desktop.on('pageerror',e=>desktopErrors.push(e.message));
    await desktop.goto(origin+'/desktop',{waitUntil:'networkidle2'});await desktop.waitForFunction(()=>!!window.lingerOpenChatgptCompose);
    await checked('desktop project-group creation opens shared transport picker and preserves project for both channels',async()=>{
      const context=await browser.createBrowserContext(),page=await context.newPage();
      try {
        await page.goto(origin+'/desktop',{waitUntil:'networkidle2'});
        await page.waitForSelector('.linger-ui-sidebar__group-more');
        await page.evaluate(()=>{__responses.get_state.bridgeCwd='C:/fixture/other-project';__emitState();});
        const openGroup=async()=>{
          await page.$$eval('.linger-ui-sidebar__group-more',buttons=>buttons.find(n=>n.dataset.lingerGroup.toLowerCase().includes('dual-transport')).click());
          await page.waitForSelector('.linger-ui-sidebar-group-menu .linger-ui-sidebar__group-add');
          await tap(page,'.linger-ui-sidebar-group-menu .linger-ui-sidebar__group-add');
          await page.waitForSelector('.linger-compose textarea',{visible:true});
        };
        await openGroup();
        assert.equal(await page.$eval('[data-chatgpt-transport="desktop"]',n=>n.getAttribute('aria-pressed')),'true');
        assert.equal(await page.evaluate(()=>__calls.filter(([c])=>c==='linger_create_chatgpt_desktop_session').length),0,'opening the group picker must not create a desktop session');
        await tap(page,'[data-chatgpt-transport="silent"]');
        await tap(page,'.linger-compose .linger-modal__close');
        assert.equal(await page.evaluate(()=>__calls.filter(([c])=>c==='linger_create_chatgpt_desktop_session').length),0,'cancelling must not create a session');
        await openGroup();
        assert.equal(await page.$eval('[data-chatgpt-transport="silent"]',n=>n.getAttribute('aria-pressed')),'true');
        await page.waitForFunction(()=>!document.querySelector('.linger-compose .linger-btn-pri').disabled);
        await tap(page,'.linger-compose .linger-btn-pri');
        await page.waitForFunction(()=>__calls.filter(([c])=>c==='linger_create_chatgpt_desktop_session').length===1);
        await page.waitForSelector('.linger-compose',{hidden:true});
        let creates=await page.evaluate(()=>__calls.filter(([c])=>c==='linger_create_chatgpt_desktop_session'));
        assert.equal(creates[0][1].cwd,project);assert.equal(creates[0][1].transport,'silent');
        await openGroup();await tap(page,'[data-chatgpt-transport="desktop"]');
        await page.waitForFunction(()=>!document.querySelector('.linger-compose .linger-btn-pri').disabled);
        await tap(page,'.linger-compose .linger-btn-pri');
        await page.waitForFunction(()=>__calls.filter(([c])=>c==='linger_create_chatgpt_desktop_session').length===2);
        creates=await page.evaluate(()=>__calls.filter(([c])=>c==='linger_create_chatgpt_desktop_session'));
        assert.equal(creates[1][1].cwd,project);assert.equal(creates[1][1].transport,'desktop');
        assert.equal(await page.evaluate(()=>__calls.filter(([c])=>c==='submit_reply'||c==='submit_reply_payload').length),0,'empty project creation must not send a prompt');
      } finally {await context.close();}
    });
    await checked('desktop defaults to desktop transport and sends explicit payload',async()=>{
      await openDesktop(desktop);assert.equal(await desktop.$eval('[data-chatgpt-transport="desktop"]',n=>n.getAttribute('aria-pressed')),'true');
      await desktop.waitForFunction(()=>!document.querySelector('.linger-compose .linger-btn-pri').disabled);await tap(desktop,'.linger-compose .linger-btn-pri');
      await desktop.waitForFunction(()=>__created.length===1);
      assert.equal(await desktop.evaluate(()=>__calls.find(([cmd])=>cmd==='linger_create_chatgpt_desktop_session')[1].transport),'desktop');
    });
    await checked('desktop remembers silent choice and preserves keyboard focus',async()=>{
      await openDesktop(desktop);await desktop.focus('[data-chatgpt-transport="silent"]');await desktop.keyboard.press('Enter');
      assert.equal(await desktop.evaluate(()=>document.activeElement.dataset.chatgptTransport),'silent');
      await tap(desktop,'.linger-compose .linger-modal__close');await openDesktop(desktop);
      assert.equal(await desktop.$eval('[data-chatgpt-transport="silent"]',n=>n.getAttribute('aria-pressed')),'true');
    });
    await checked('desktop unconfirmed silent creation preserves prompt/image and never submits',async()=>{
      await desktop.evaluate(()=>{__confirm='missing';__calls=[];});await desktop.type('.linger-compose textarea','Keep exact desktop prompt');
      await (await desktop.$('.linger-compose input[type=file]')).uploadFile(tinyImage);
      await desktop.waitForFunction(()=>document.querySelectorAll('.linger-compose__shots img').length===1);
      await tap(desktop,'.linger-compose .linger-btn-pri');await desktop.waitForFunction(()=>document.querySelector('.linger-compose')?.textContent.includes('未确认静默通道'));
      assert.equal(await desktop.$eval('.linger-compose textarea',n=>n.value),'Keep exact desktop prompt');assert.equal(await desktop.$$('.linger-compose__shots img').then(a=>a.length),1);
      assert.equal(await desktop.evaluate(()=>__calls.filter(([c])=>c==='submit_reply'||c==='submit_reply_payload').length),0);
      assert.equal(await desktop.evaluate(()=>__calls.find(([c])=>c==='linger_create_chatgpt_desktop_session')[1].transport),'silent');
    });
    await checked('desktop confirmed silent sends one exact first message with image',async()=>{
      await desktop.evaluate(()=>{__confirm='match';__calls=[];});await tap(desktop,'.linger-compose .linger-btn-pri');
      await desktop.waitForFunction(()=>__calls.some(([c])=>c==='submit_reply_payload'));
      const sends=await desktop.evaluate(()=>__calls.filter(([c])=>c==='submit_reply_payload'));assert.equal(sends.length,1);assert.equal(sends[0][1].text,'Keep exact desktop prompt');assert.equal(sends[0][1].images.length,1);
    });
    await checked('desktop other clients neither expose nor send ChatGPT transport',async()=>{
      await openDesktop(desktop,'Claude');assert.equal(await desktop.$eval('.linger-compose__transport',n=>n.hidden),true);
      await desktop.evaluate(()=>__calls=[]);await tap(desktop,'.linger-compose .linger-btn-pri');await desktop.waitForFunction(()=>__calls.some(([c])=>c==='linger_create_acp_session'));
      assert.equal(await desktop.evaluate(()=>Object.hasOwn(__calls.find(([c])=>c==='linger_create_acp_session')[1],'transport')),false);
      await openDesktop(desktop);assert.equal(await desktop.$eval('[data-chatgpt-transport="silent"]',n=>n.getAttribute('aria-pressed')),'true');await tap(desktop,'.linger-compose .linger-modal__close');
    });
    await checked('desktop existing session transport is a read-only model-menu note',async()=>{
      await desktop.evaluate(()=>{__responses.get_state.sessions[0].chatgptTransport='silent';__emitState();});
      await desktop.waitForSelector('.linger-ui-composer__model');await tap(desktop,'.linger-ui-composer__model');await desktop.waitForSelector('.linger-ui-composer__transport-info');
      assert.match(await desktop.$eval('.linger-ui-composer__transport-info',n=>n.textContent),/静默后台/);
      assert.equal(await desktop.$$('.linger-ui-composer__transport-info button').then(a=>a.length),0);
      await desktop.$eval('.linger-ui-composer__mode-catch',node=>node.dispatchEvent(new MouseEvent('mousedown',{bubbles:true})));
      await desktop.waitForFunction(()=>!document.querySelector('.linger-ui-composer__transport-info'));
    });
    await checked('desktop identical text from distinct composer actions receives different delivery IDs',async()=>{
      await desktop.evaluate(()=>{__calls=[];__sendMode='ok';});
      for(let count=1;count<=2;count++){
        await sendDesktopDraft(desktop,'Identical legitimate desktop intent');
        await desktop.waitForFunction(count=>__calls.filter(([c])=>c==='submit_reply').length===count,{},count);
        await desktop.waitForFunction(()=>!document.querySelector('.linger-ui-composer__editable').textContent);
      }
      const sends=await desktop.evaluate(()=>__calls.filter(([c])=>c==='submit_reply').map(([,a])=>a));
      assert.equal(sends[0].sessionId,sends[1].sessionId);assert.ok(sends[0].deliveryId);assert.notEqual(sends[0].deliveryId,sends[1].deliveryId);
      assert.ok(await desktop.$('.linger-send-note[data-result="accepted"]'), 'Confirmed desktop acceptance produces feedback');
    });
    await checked('desktop routing timeout explains proxy failure and preserves the draft for manual retry',async()=>{
      if(await desktop.$eval('.linger-compose',node=>{
        const rect=node.getBoundingClientRect();return rect.width>0&&rect.height>0;
      }).catch(()=>false)){
        await tap(desktop,'.linger-compose .linger-modal__close');
        await desktop.waitForSelector('.linger-compose',{hidden:true});
      }
      const prompt='Keep this question after the workspace routing timeout';
      const before=await desktop.evaluate(()=>__responses.get_state.sessions.find(s=>s.id===__responses.get_state.activeSessionId).messages.length);
      await desktop.evaluate(()=>{__calls=[];__sendMode='routing-timeout';});
      await sendDesktopDraft(desktop,prompt);
      await desktop.waitForFunction(hint=>document.body.innerText.includes(hint),{},routingError);
      assert.equal(await desktop.$eval('.linger-ui-composer__editable',n=>n.textContent),prompt);
      assert.equal(await desktop.evaluate(()=>__calls.filter(([c])=>c==='submit_reply').length),1);
      assert.equal(await desktop.evaluate(()=>__responses.get_state.sessions.find(s=>s.id===__responses.get_state.activeSessionId).messages.length),before);
      assert.equal(await desktop.$$('.linger-ui-composer__queue--outbox').then(rows=>rows.length),0);
      await desktop.screenshot({path:path.join(output,'desktop-routing-failure.png')});
      await desktop.evaluate(()=>__sendMode='ok');
      await sendDesktopDraft(desktop,prompt);
      await desktop.waitForFunction(()=>!document.querySelector('.linger-ui-composer__editable').textContent);
      assert.equal(await desktop.evaluate(()=>__responses.get_state.sessions.find(s=>s.id===__responses.get_state.activeSessionId).messages.length),before+1);
      assert.equal(await desktop.evaluate(()=>__calls.filter(([c])=>c==='submit_reply').length),2);
    });
    await checked('desktop stale replying display cannot queue a reply before backend acceptance',async()=>{
      await desktop.evaluate(()=>{
        __calls=[];__sendMode='ok';
        const snap=__responses.get_state.waitSnapshot;
        snap.front=null;snap.sessionQueueCounts={};snap.sessionFronts={};
        snap.sessionRuntimeStatuses={'chatgpt-original':{status:'replying',since:Date.now()-1200000}};
        __emitState();
      });
      await desktop.waitForFunction(async()=>{
        const store=(await import('/assets/sessionStore-CmvC1bsE.js')).t();
        return store.session_runtime_statuses['chatgpt-original']?.status==='replying';
      });
      await sendDesktopDraft(desktop,'Reply to a wait whose display is stale');
      await desktop.waitForFunction(()=>__calls.some(([c])=>c==='submit_reply'),{timeout:3000});
      assert.equal(await desktop.evaluate(()=>__calls.filter(([c])=>c==='submit_reply').length),1);
      assert.equal(await desktop.evaluate(async()=>{
        const store=(await import('/assets/sessionStore-CmvC1bsE.js')).t();
        return (store.outbox_by_session['chatgpt-original']||[]).length;
      }),0,'an accepted waiting reply must never enter the outbox');
      // A waiting status can arrive before the active front after tab switching.
      await desktop.evaluate(()=>{
        __calls=[];
        __responses.get_state.waitSnapshot.sessionRuntimeStatuses={'chatgpt-original':{status:'waitingUser'}};
        __emitState();
      });
      await desktop.waitForFunction(async()=>{
        const store=(await import('/assets/sessionStore-CmvC1bsE.js')).t();
        return store.session_runtime_statuses['chatgpt-original']?.status==='waitingUser';
      });
      await desktop.$eval('.linger-ui-composer__editable',node=>{
        node.textContent='Waiting reply by keyboard';
        node.dispatchEvent(new InputEvent('input',{bubbles:true,inputType:'insertText',data:node.textContent}));
      });
      await desktop.waitForFunction(()=>document.querySelector('.linger-ui-composer__send-inline').getAttribute('aria-label')!=='中断');
      await desktop.focus('.linger-ui-composer__editable');
      await desktop.keyboard.press('Enter');
      await desktop.waitForFunction(()=>__calls.some(([c])=>c==='submit_reply'),{timeout:3000});
      assert.equal(await desktop.evaluate(()=>__calls.filter(([c])=>c==='submit_reply').length),1);
      assert.ok(!await desktop.$('.linger-ui-composer__queue--outbox'));
      assert.equal(await desktop.$eval('.linger-ui-composer__send-inline',node=>node.getAttribute('aria-label')),'中断',
        'the empty composer still offers stop while waiting');
      await desktop.evaluate(()=>{__responses.get_state.waitSnapshot.sessionRuntimeStatuses={};__emitState();});
    });
    await checked('desktop new question cannot bypass an unresolved older queue head',async()=>{
      await desktop.evaluate(async()=>{
        __calls=[];__sendMode='ok';
        const store=(await import('/assets/sessionStore-CmvC1bsE.js')).t();
        store.enqueueAction('chatgpt-original',{type:'text',draft:'Older unresolved question',deliveryId:'fifo-older',deliveryUnknown:true});
      });
      await sendDesktopDraft(desktop,'Newer question must follow the older one');
      assert.equal(await desktop.evaluate(()=>__calls.filter(([c])=>c==='submit_reply').length),0);
      const queued=await desktop.evaluate(async()=>{
        const store=(await import('/assets/sessionStore-CmvC1bsE.js')).t();
        return store.outbox_by_session['chatgpt-original'].map(item=>item.draft);
      });
      assert.deepEqual(queued,['Older unresolved question','Newer question must follow the older one']);
      await desktop.evaluate(async()=>{
        const store=(await import('/assets/sessionStore-CmvC1bsE.js')).t();
        const {lingerDispatchQueuedSend}=await import('/assets/linger-outbox-dispatch.js');
        await lingerDispatchQueuedSend(store,'chatgpt-original',undefined,true);
      });
      await desktop.waitForFunction(()=>!document.querySelector('.linger-ui-composer__queue--outbox'));
      assert.deepEqual(await desktop.evaluate(()=>__calls.filter(([c])=>c==='submit_reply').map(([,a])=>a.text)),queued);
    });
    await checked('desktop offline conversation submits exact text and image without an MCP front',async()=>{
      await desktop.evaluate(()=>{
        __calls=[];__sendMode='ok';
        __responses.get_state.bridgeConnected=false;
        __responses.get_state.waitSnapshot.sessionRuntimeStatuses={};__emitState();
      });
      const imageInput=await desktop.$('input[type=file][multiple]');
      await imageInput.uploadFile(tinyImage);
      await desktop.waitForSelector('.linger-ui-composer__thumb');
      await sendDesktopDraft(desktop,'Offline existing thread with image');
      await desktop.waitForFunction(()=>__calls.some(([c])=>c==='submit_reply_payload'));
      const calls=await desktop.evaluate(()=>__calls.filter(([c])=>c==='submit_reply_payload'));
      assert.equal(calls.length,1);assert.equal(calls[0][1].sessionId,'chatgpt-original');
      assert.equal(calls[0][1].text,'Offline existing thread with image');assert.equal(calls[0][1].images.length,1);
      assert.ok(calls[0][1].images[0].data);assert.ok(calls[0][1].deliveryId);
      await desktop.evaluate(()=>{__responses.get_state.bridgeConnected=true;__emitState();});
    });
    await checked('desktop busy outbox retry keeps the original delivery ID',async()=>{
      await desktop.evaluate(()=>{__calls=[];__sendMode='busy';});await sendDesktopDraft(desktop,'Busy retained desktop intent');
      await desktop.waitForFunction(()=>__calls.filter(([c])=>c==='submit_reply').length>=2);
      assert.ok(await desktop.$('.linger-send-note[data-result="queued"]'), 'Queued desktop messages use queue feedback');
      await desktop.evaluate(()=>{__sendMode='ok';__emitState();});
      await desktop.waitForFunction(()=>!document.querySelector('.linger-ui-composer__queue--outbox'));
      const ids=await desktop.evaluate(()=>__calls.filter(([c])=>c==='submit_reply').map(([,a])=>a.deliveryId));
      assert.ok(ids.length>=3);assert.ok(ids[0]);assert.equal(new Set(ids).size,1);
    });
    await checked('desktop ready wait and idle completion immediately release busy backoff',async()=>{
      for(const readyState of ['waitingUser','idle']){
        await desktop.evaluate(()=>{
          __calls=[];__sendMode='busy';
          const snap=__responses.get_state.waitSnapshot;
          snap.front=null;snap.sessionFronts={};snap.sessionQueueCounts={};
          snap.sessionRuntimeStatuses={'chatgpt-original':{status:'replying',since:Date.now()}};
          __emitState();
        });
        await sendDesktopDraft(desktop,'Immediate after '+readyState);
        await desktop.waitForFunction(async()=>{
          const s=(await import('/assets/sessionStore-CmvC1bsE.js')).t();
          return s.outbox_by_session['chatgpt-original']?.[0]?._lingerRetryAt>Date.now();
        });
        const before=await desktop.evaluate(()=>__calls.filter(([c])=>c==='submit_reply').length);
        await desktop.evaluate(async readyState=>{
          const s=(await import('/assets/sessionStore-CmvC1bsE.js')).t();
          s.outbox_by_session['chatgpt-original'][0]._lingerRetryAt=Date.now()+60000;
          __sendMode='ok';
          const snap=__responses.get_state.waitSnapshot;
          snap.sessionRuntimeStatuses=readyState==='idle'?{}:{'chatgpt-original':{status:'waitingUser'}};
          if(readyState==='waitingUser'){
            snap.sessionQueueCounts={'chatgpt-original':1};
            snap.sessionFronts={'chatgpt-original':{requestId:'new-ready-wait',sessionId:'chatgpt-original',parked:false}};
          }
          __emitState();
        },readyState);
        try {
          await desktop.waitForFunction(async()=>!(await import('/assets/sessionStore-CmvC1bsE.js')).t().outbox_by_session['chatgpt-original']?.length,{timeout:1500});
        } catch(error) {
          console.error('ready-state failure',readyState,await desktop.evaluate(async()=>{
            const s=(await import('/assets/sessionStore-CmvC1bsE.js')).t();
            return {status:s.session_runtime_statuses,fronts:s.session_fronts,counts:s.session_queue_counts,head:s.outbox_by_session['chatgpt-original']?.[0],sends:__calls.filter(([c])=>c==='submit_reply')};
          }));
          throw error;
        }
        const sends=await desktop.evaluate(()=>__calls.filter(([c])=>c==='submit_reply').map(([,a])=>a));
        assert.equal(sends.length,before+1,'one immediate retry, no timer required');
        assert.equal(new Set(sends.map(a=>a.deliveryId)).size,1);
      }
      await desktop.evaluate(()=>{const snap=__responses.get_state.waitSnapshot;snap.sessionRuntimeStatuses={};snap.sessionQueueCounts={};snap.sessionFronts={};__emitState();});
    });
    await checked('desktop queued reply retries backend while the displayed replying state stays unchanged',async()=>{
      await desktop.evaluate(()=>{
        __calls=[];__sendMode='busy';
        const snap=__responses.get_state.waitSnapshot;
        snap.front=null;snap.sessionQueueCounts={};snap.sessionFronts={};
        snap.sessionRuntimeStatuses={'chatgpt-original':{status:'replying',since:Date.now()-1200000}};
        __emitState();
      });
      await sendDesktopDraft(desktop,'Queued during a stale reply label');
      await desktop.waitForSelector('.linger-ui-composer__queue--outbox');
      // No status/front event is emitted when the backend becomes ready.
      await desktop.evaluate(()=>__sendMode='ok');
      await desktop.waitForFunction(()=>!document.querySelector('.linger-ui-composer__queue--outbox'),{timeout:6500});
      const sends=await desktop.evaluate(()=>__calls.filter(([c])=>c==='submit_reply').map(([,a])=>a));
      assert.ok(sends.length>=2);assert.equal(new Set(sends.map(a=>a.deliveryId)).size,1);
      assert.ok(sends.every(a=>a.text==='Queued during a stale reply label'));
      await desktop.evaluate(()=>{__responses.get_state.waitSnapshot.sessionRuntimeStatuses={};__emitState();});
    });
    await checked('desktop waiting reply removes the old loading bubble before a queued followup is accepted',async()=>{
      await desktop.evaluate(()=>{
        __calls=[];__sendMode='busy';
        const snap=__responses.get_state.waitSnapshot;
        snap.front=null;snap.sessionQueueCounts={};snap.sessionFronts={};
        snap.sessionRuntimeStatuses={'chatgpt-original':{status:'replying',since:Date.now()-1200000}};
        __emitState();
      });
      await desktop.waitForSelector('.linger-ui-typing-bubble');
      await sendDesktopDraft(desktop,'Followup held until the waiter is ready');
      await desktop.evaluate(()=>{
        const snap=__responses.get_state.waitSnapshot;
        snap.sessionRuntimeStatuses={'chatgpt-original':{status:'waitingUser'}};
        snap.sessionQueueCounts={'chatgpt-original':1};
        snap.sessionFronts={'chatgpt-original':{requestId:'renewed-wait',parked:false}};
        __emitState();
      });
      await desktop.waitForFunction(()=>!document.querySelector('.linger-ui-typing-bubble'));
      assert.ok(await desktop.$('.linger-ui-composer__queue--outbox'),'unaccepted text is still queued');
      await desktop.screenshot({path:path.join(output,'waiting-with-queued-followup.png')});
      await desktop.evaluate(()=>__sendMode='ok');
      await desktop.waitForFunction(()=>!document.querySelector('.linger-ui-composer__queue--outbox'),{timeout:6500});
      await desktop.evaluate(()=>{
        const snap=__responses.get_state.waitSnapshot;
        snap.sessionRuntimeStatuses={};snap.sessionQueueCounts={};snap.sessionFronts={};__emitState();
      });
    });
    await checked('desktop unknown delivery pauses automatic outbox flush and explicit check reuses ID',async()=>{
      await desktop.evaluate(()=>{__calls=[];__sendMode='unknown-string';});await sendDesktopDraft(desktop,'Unknown retained desktop intent');
      await desktop.waitForFunction(()=>document.querySelector('.linger-ui-composer__queue--outbox')?.textContent.includes('发送结果待核对'));
      assert.ok(await desktop.$('.linger-send-note[data-result="unknown"]'), 'Uncertain delivery is never celebrated as accepted');
      await new Promise(resolve=>setTimeout(resolve,1200));
      assert.equal(await desktop.evaluate(()=>__calls.filter(([c])=>c==='submit_reply').length),1);
      await desktop.evaluate(()=>__sendMode='ok');await tap(desktop,'[title="核对发送状态"]');
      await desktop.waitForFunction(()=>!document.querySelector('.linger-ui-composer__queue--outbox'));
      const ids=await desktop.evaluate(()=>__calls.filter(([c])=>c==='submit_reply').map(([,a])=>a.deliveryId));assert.equal(ids.length,2);assert.equal(ids[0],ids[1]);
    });
    await checked('desktop offline queued failure pauses without a retry loop; explicit retry keeps its intent',async()=>{
      await desktop.evaluate(()=>{__calls=[];__sendMode='busy';});await sendDesktopDraft(desktop,'Offline retained desktop intent');
      await desktop.waitForFunction(()=>__calls.filter(([c])=>c==='submit_reply').length>=2);
      await desktop.evaluate(()=>{__sendMode='offline';__emitState();});
      await desktop.waitForFunction(()=>document.querySelector('.linger-ui-composer__queue--outbox')?.textContent.includes('发送失败，已暂停'));
      const pausedCount=await desktop.evaluate(()=>__calls.filter(([c])=>c==='submit_reply').length);
      await new Promise(resolve=>setTimeout(resolve,1200));
      assert.equal(await desktop.evaluate(()=>__calls.filter(([c])=>c==='submit_reply').length),pausedCount);
      await desktop.evaluate(()=>__sendMode='ok');await tap(desktop,'[title="重试发送"]');
      await desktop.waitForFunction(()=>!document.querySelector('.linger-ui-composer__queue--outbox'));
      const ids=await desktop.evaluate(()=>__calls.filter(([c])=>c==='submit_reply').map(([,a])=>a.deliveryId));assert.equal(new Set(ids).size,1);
    });
    await checked('desktop reconnect wakes the exact parked wait without changing queue counts',async()=>{
      await desktop.evaluate(()=>{
        __calls=[];__sendMode='ok';
        const snap=__responses.get_state.waitSnapshot;
        snap.sessionQueueCounts={'chatgpt-original':1};snap.sessionFronts={'chatgpt-original':{requestId:'fixture-parked',parked:true}};
        snap.sessionRuntimeStatuses={'chatgpt-original':{status:'waitingUser'}};
        __emitState();
      });
      await desktop.waitForFunction(async()=>{const store=(await import('/assets/sessionStore-CmvC1bsE.js')).t();return store.session_fronts?.['chatgpt-original']?.parked===true;});
      await desktop.evaluate(async()=>{
        const store=(await import('/assets/sessionStore-CmvC1bsE.js')).t();
        store.enqueueAction('chatgpt-original',{type:'text',draft:'Parked reconnect intent',deliveryId:'fixture-parked-intent'});
      });
      await new Promise(resolve=>setTimeout(resolve,300));
      assert.equal(await desktop.evaluate(()=>__calls.filter(([c])=>c==='submit_reply').length),0);
      await desktop.evaluate(()=>{__responses.get_state.waitSnapshot.sessionFronts['chatgpt-original'].parked=false;__emitState();});
      await desktop.waitForFunction(()=>!document.querySelector('.linger-ui-composer__queue--outbox'));
      assert.equal(await desktop.evaluate(()=>__calls.filter(([c])=>c==='submit_reply').length),1);
      await desktop.evaluate(()=>{const snap=__responses.get_state.waitSnapshot;snap.sessionQueueCounts={};snap.sessionFronts={};snap.sessionRuntimeStatuses={};__emitState();});
    });
    await checked('desktop unknown first message retries the original session and delivery without a second create',async()=>{
      await desktop.evaluate(project=>{__calls=[];__sendMode='unknown';lingerOpenChatgptCompose({paths:[project],preferred:project,current:project});},project);
      await desktop.waitForSelector('.linger-compose textarea',{visible:true});await desktop.type('.linger-compose textarea','Unknown first message');await tap(desktop,'.linger-compose .linger-btn-pri');
      await desktop.waitForFunction(()=>document.querySelector('.linger-compose')?.textContent.includes('核对将沿用原会话'));
      await desktop.evaluate(()=>__sendMode='busy');await tap(desktop,'.linger-compose .linger-btn-pri');
      await desktop.waitForFunction(()=>__calls.filter(([c])=>c==='submit_reply').length===2);
      await desktop.waitForFunction(()=>!document.querySelector('.linger-compose .linger-btn-pri').disabled);
      await desktop.evaluate(()=>__sendMode='ok');await tap(desktop,'.linger-compose .linger-btn-pri');await desktop.waitForSelector('.linger-compose',{hidden:true});
      const info=await desktop.evaluate(()=>({creates:__calls.filter(([c])=>c==='linger_create_chatgpt_desktop_session').length,sends:__calls.filter(([c])=>c==='submit_reply').map(([,a])=>a)}));
      assert.equal(info.creates,1);assert.equal(info.sends.length,3);assert.equal(new Set(info.sends.map(a=>a.sessionId)).size,1);assert.equal(new Set(info.sends.map(a=>a.deliveryId)).size,1);
    });
    assert.deepEqual(desktopErrors,[]);await desktop.screenshot({path:path.join(output,'desktop.png')});
    await checked('desktop legacy queue without a delivery receipt never auto-sends or resubmits on check',async()=>{
      const legacyContext=await browser.createBrowserContext(),legacy=await legacyContext.newPage();current=legacy;
      try {
        await legacy.goto(origin+'/desktop?legacy',{waitUntil:'networkidle2'});
        await legacy.waitForFunction(()=>document.querySelector('.linger-ui-composer__queue--outbox')?.textContent.includes('发送结果待核对'));
        assert.equal(await legacy.evaluate(()=>__calls.filter(([c])=>c==='submit_reply').length),0);
        await tap(legacy,'[title="核对发送状态"]');
        await legacy.waitForFunction(()=>document.body.textContent.includes('旧版待发项没有投递回执'));
        assert.equal(await legacy.evaluate(()=>__calls.filter(([c])=>c==='submit_reply').length),0);
      } finally {await legacyContext.close();current=desktop;}
    });
    await checked('desktop delayed receipts preserve newer drafts and scope rejected intent to the original chat',async()=>{
      await desktop.evaluate(()=>{
        const s=__responses.get_state;
        if(!s.sessions.some(row=>row.id==='chatgpt-other'))s.sessions.push({id:'chatgpt-other',platform:'chatgpt',title:'Other draft',workspace:s.sessions[0].workspace,messages:[]});
        s.waitSnapshot.sessionRuntimeStatuses={};s.waitSnapshot.sessionFronts={};s.waitSnapshot.sessionQueueCounts={};
        __emitState();
      });
      for(const outcome of ['accepted','rejected']){
        await desktop.evaluate(()=>{__calls=[];__sendMode='held';__releaseSend=null;});
        await desktop.$eval('.linger-ui-sidebar__item[data-session-id="chatgpt-original"]',node=>node.click());
        await desktop.waitForFunction(async()=>(await import('/assets/sessionStore-CmvC1bsE.js')).t().active_session_id==='chatgpt-original');
        await sendDesktopDraft(desktop,'Original delayed '+outcome);
        await desktop.waitForFunction(()=>typeof __releaseSend==='function');
        await desktop.$eval('.linger-ui-sidebar__item[data-session-id="chatgpt-other"]',node=>node.click());
        await desktop.waitForFunction(async()=>(await import('/assets/sessionStore-CmvC1bsE.js')).t().active_session_id==='chatgpt-other');
        await desktop.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));
        await desktop.$eval('.linger-ui-composer__editable',(node,text)=>{node.textContent=text;node.dispatchEvent(new InputEvent('input',{bubbles:true,inputType:'insertText',data:text}));},'New draft '+outcome);
        await desktop.evaluate(outcome=>__releaseSend(outcome),outcome);
        await desktop.waitForFunction(()=>!document.querySelector('.linger-ui-composer__send-inline').disabled);
        assert.equal(await desktop.$eval('.linger-ui-composer__editable',node=>node.textContent),'New draft '+outcome);
        if(outcome==='rejected')await desktop.evaluate(async()=>{
          const store=(await import('/assets/sessionStore-CmvC1bsE.js')).t();const item=store.outbox_by_session['chatgpt-original'][0];
          if(!item.sendError||item.draft!=='Original delayed rejected')throw Error('The original rejected intent was not retained in its own paused queue');
          store.removeOutboxItem('chatgpt-original',item._key);
        });
        const sent=await desktop.evaluate(()=>__calls.filter(([cmd])=>cmd==='submit_reply'));
        assert.equal(sent.length,1);assert.equal(sent[0][1].sessionId,'chatgpt-original');
      }
    });
    if(process.argv.includes('--desktop-only')){
      const report={passed:true,scope:'desktop',checks:results,modelTurnsStarted:0,productionConnections:0};
      fs.writeFileSync(path.join(output,'result.json'),JSON.stringify(report,null,2));
      console.log(JSON.stringify({passed:true,scope:'desktop',count:results.length,output}));return;
    }
    const phone=await browser.newPage();current=phone;phone.setDefaultTimeout(10000);await phone.setViewport({width:390,height:844,isMobile:true,hasTouch:true});
    const phoneErrors=[];phone.on('pageerror',e=>phoneErrors.push(e.message));await phone.evaluateOnNewDocument(()=>localStorage.setItem('linger.mobile.clientEngine.v1','chatgpt'));
    await phone.goto(origin+'/phone/#k=fixture',{waitUntil:'domcontentloaded'});await selectPhoneChatgpt(phone);await phone.waitForSelector('[data-session-id="chatgpt-existing"]');
    await checked('phone project-group creation shares transport choices and preserves selected project',async()=>{
      const context=await browser.createBrowserContext(),page=await context.newPage();
      try {
        await page.evaluateOnNewDocument(()=>localStorage.setItem('linger.mobile.clientEngine.v1','chatgpt'));
        await page.goto(origin+'/phone/#k=fixture',{waitUntil:'domcontentloaded'});
        await selectPhoneChatgpt(page);
        const openGroup=async()=>{
          if(!await page.$eval('#chat-screen',n=>n.hidden))await tap(page,'#back-btn');
          await page.waitForFunction(()=>Array.from(document.querySelectorAll('.group-add')).some(n=>!n.disabled));
          await page.$$eval('.group-head',heads=>{
            const group=heads.find(n=>n.dataset.groupKey.toLowerCase().includes('dual-transport'));
            if(!group)throw Error('Missing project group: '+heads.map(n=>n.dataset.groupKey).join(', '));
            group.querySelector('.group-add').click();
          });
          await page.waitForSelector('#compose-sheet:not([hidden])');
          await page.waitForFunction(()=>!document.querySelector('#compose-send').disabled);
        };
        const start=requests.filter(r=>r.route==='/api/chatgpt/create').length;
        await openGroup();
        assert.equal(await page.$eval('#compose-chatgpt-transport [data-chatgpt-transport="desktop"]',n=>n.getAttribute('aria-pressed')),'true');
        await tap(page,'#compose-chatgpt-transport [data-chatgpt-transport="silent"]');
        await tap(page,'#compose-close');
        assert.equal(requests.filter(r=>r.route==='/api/chatgpt/create').length,start);
        await openGroup();
        assert.equal(await page.$eval('#compose-chatgpt-transport [data-chatgpt-transport="silent"]',n=>n.getAttribute('aria-pressed')),'true');
        await tap(page,'#compose-send');
        await page.waitForSelector('#compose-sheet',{hidden:true});
        let creates=requests.filter(r=>r.route==='/api/chatgpt/create').slice(start);
        assert.equal(creates.length,1);assert.equal(creates[0].body.cwd,project);assert.equal(creates[0].body.transport,'silent');
        assert.equal(Object.hasOwn(creates[0].body,'prepareFirstReply'),false);
        await openGroup();await tap(page,'#compose-chatgpt-transport [data-chatgpt-transport="desktop"]');
        await tap(page,'#compose-send');await page.waitForSelector('#compose-sheet',{hidden:true});
        creates=requests.filter(r=>r.route==='/api/chatgpt/create').slice(start);
        assert.equal(creates.length,2);assert.equal(creates[1].body.cwd,project);assert.equal(creates[1].body.transport,'desktop');
      } finally {await context.close();}
    });
    await checked('phone defaults desktop and remembers silent after reopening',async()=>{
      await openMobile(phone);assert.equal(await phone.$eval('#compose-chatgpt-transport [data-chatgpt-transport="desktop"]',n=>n.getAttribute('aria-pressed')),'true');
      await phone.focus('#compose-chatgpt-transport [data-chatgpt-transport="silent"]');await phone.keyboard.press('Enter');assert.equal(await phone.evaluate(()=>document.activeElement.dataset.chatgptTransport),'silent');
      await tap(phone,'#compose-close');await openMobile(phone);assert.equal(await phone.$eval('#compose-chatgpt-transport [data-chatgpt-transport="silent"]',n=>n.getAttribute('aria-pressed')),'true');
    });
    await checked('phone unconfirmed silent creation preserves prompt/image and never replies',async()=>{
      mobileConfirmation='missing';requests.length=0;await phone.type('#compose-grok-text','Keep exact phone prompt');await(await phone.$('#compose-attach-input')).uploadFile(tinyImage);
      await phone.waitForFunction(()=>!document.querySelector('#compose-send').disabled);await tap(phone,'#compose-send');await phone.waitForFunction(()=>document.querySelector('#compose-sheet').textContent.includes('未确认静默通道'));
      assert.equal(await phone.$eval('#compose-grok-text',n=>n.value),'Keep exact phone prompt');assert.equal(requests.filter(r=>r.route==='/api/reply').length,0);
      assert.equal(requests.find(r=>r.route==='/api/chatgpt/create').body.transport,'silent');
      assert.ok(await phone.$eval('#compose-sheet',n=>[...n.querySelectorAll('img')].some(img=>img.src.startsWith('blob:')||img.src.startsWith('data:'))));
    });
    await checked('phone confirmed silent sends one exact first message/image and displays immutable badge',async()=>{
      mobileConfirmation='match';requests.length=0;
      const firstReply=phone.waitForResponse(r=>new URL(r.url()).pathname==='/api/reply'&&r.request().method()==='POST');
      await tap(phone,'#compose-send');await firstReply;
      await phone.waitForSelector('#chat-screen:not([hidden])');await phone.waitForFunction(()=>!document.getElementById('chat-transport').hidden);
      assert.equal(requests.find(r=>r.route==='/api/chatgpt/create').body.prepareFirstReply,true);
      const replies=requests.filter(r=>r.route==='/api/reply');assert.equal(replies.length,1);assert.equal(replies[0].body.text,'Keep exact phone prompt');assert.equal(replies[0].body.images.length,1);
      assert.equal(await phone.$eval('#chat-transport',n=>n.textContent),'静默后台');assert.equal(await phone.$$('#chat-transport button').then(a=>a.length),0);assert.equal(await phone.$eval('#bridge-chip',n=>n.hidden),true);
    });
    await checked('phone legacy session defaults desktop without treating optional CDP as phone sync failure',async()=>{
      await tap(phone,'#back-btn');
      await tap(phone,'#status-filter [data-status="all"]');
      await phone.waitForSelector('.session-item[data-session-id="chatgpt-existing"]');
      await tap(phone,'.session-item[data-session-id="chatgpt-existing"]');await phone.waitForFunction(()=>document.getElementById('chat-transport').textContent==='桌面兼容');
      assert.equal(await phone.$eval('#bridge-chip',n=>n.hidden),true);assert.equal(await phone.$eval('#bridge-help',n=>n.hidden),true);await tap(phone,'#back-btn');
    });
    await checked('phone waiting, replying and offline conversations all submit exact text/image requests',async()=>{
      await tap(phone,'.session-item[data-session-id="chatgpt-existing"]');
      await phone.waitForSelector('#chat-screen:not([hidden])');
      for(const status of ['waitingUser','replying','']){
        mobileRuntimeStatus=status;push();requests.length=0;
        await phone.type('#input','Phone state '+(status||'offline'));
        await(await phone.$('#attach-input')).uploadFile(tinyImage);
        await phone.waitForSelector('#attach-strip:not([hidden])');
        await phone.waitForFunction(()=>!document.getElementById('send-btn').disabled);
        await tap(phone,'#send-btn');
        await phone.waitForFunction(()=>!document.getElementById('send-btn').classList.contains('is-busy'));
        const sent=requests.filter(r=>r.route==='/api/reply');
        assert.equal(sent.length,1);assert.equal(sent[0].body.sessionId,'chatgpt-existing');
        assert.equal(sent[0].body.text,'Phone state '+(status||'offline'));
        assert.equal(sent[0].body.images.length,1);assert.ok(sent[0].body.images[0].data);assert.ok(sent[0].body.requestId);
      }
      mobileRuntimeStatus='';push();await tap(phone,'#back-btn');
    });
    await checked('phone narrow compose transport controls remain inside viewport',async()=>{
      await phone.setViewport({width:320,height:568,isMobile:true,hasTouch:true});await openMobile(phone);
      const box=await phone.$eval('#compose-chatgpt-transport',n=>{const r=n.getBoundingClientRect();return{left:r.left,right:r.right,width:innerWidth};});assert.ok(box.left>=0&&box.right<=box.width,JSON.stringify(box));await phone.screenshot({path:path.join(output,'phone-320.png')});await tap(phone,'#compose-close');
    });
    await checked('phone Claude creation selects advertised model/agent mode, omits transport and preserves ChatGPT preference',async()=>{
      await tap(phone,'#engine-more');await tap(phone,'#engine-more-menu [data-engine="claude"]');await phone.waitForFunction(()=>document.querySelector('#engine-filter .on')?.dataset.engine==='claude');
      await openMobile(phone);assert.equal(await phone.$eval('#compose-chatgpt-transport-block',n=>n.hidden),true);requests.length=0;
      assert.equal(await phone.$eval('#compose-grok-tools',n=>n.hidden),false);
      await tap(phone,'#compose-grok-model-peek');await phone.waitForSelector('#compose-model-sheet:not([hidden])');
      assert.equal(await phone.$eval('[data-acp-param="fast"][data-value="off"]',n=>n.getAttribute('aria-pressed')),'true');
      await tap(phone,'[data-acp-param="fast"][data-value="on"]');
      await tap(phone,'#compose-model-list [data-model="claude-b"]');assert.equal(await phone.$eval('#compose-chatgpt-speed-block',n=>n.hidden),true);
      await tap(phone,'#compose-model-list [data-model="claude-c"]');assert.equal(await phone.$eval('#compose-grok-effort-block',n=>n.hidden),true);
      await tap(phone,'#compose-model-list [data-model="claude-a"]');
      assert.equal(await phone.$eval('[data-acp-param="fast"][data-value="off"]',n=>n.getAttribute('aria-pressed')),'true');
      await tap(phone,'[data-acp-param="fast"][data-value="on"]');await tap(phone,'#compose-model-close');
      await tap(phone,'#compose-grok-mode-peek');await phone.waitForSelector('#compose-grok-mode-row:not([hidden])');
      await tap(phone,'#compose-grok-mode-row [data-mode="agent-custom"]');
      await tap(phone,'#compose-send');await phone.waitForSelector('#chat-screen:not([hidden])');
      const created=requests.find(r=>r.route==='/api/claude/create');assert.ok(created);assert.equal(Object.hasOwn(created.body,'transport'),false);
      assert.equal(created.body.model,'claude-a');assert.equal(created.body.effort,'low');assert.equal(created.body.mode,'agent-custom');
      assert.deepEqual(created.body.modelParams,[{id:'fast',value:'on'}]);
      await tap(phone,'#back-btn');await tap(phone,'#engine-more');await tap(phone,'#engine-more-menu [data-engine="chatgpt"]');await phone.waitForFunction(()=>document.querySelector('#engine-filter .on')?.dataset.engine==='chatgpt');
      await openMobile(phone);assert.equal(await phone.$eval('#compose-chatgpt-transport [data-chatgpt-transport="silent"]',n=>n.getAttribute('aria-pressed')),'true');await tap(phone,'#compose-close');
    });
    let retainedPhoneReceipt;
    await checked('phone receipt retains an unresolved image across refresh',async()=>{
      if (!await phone.$eval('#chat-screen', n => n.hidden)) await tap(phone,'#back-btn');
      await tap(phone,'#status-filter [data-status="all"]');
      await phone.waitForSelector('.session-item[data-session-id="chatgpt-silent-existing"]');
      await tap(phone,'.session-item[data-session-id="chatgpt-silent-existing"]');await phone.waitForSelector('#chat-screen:not([hidden])');
      mobileReplyMode='unknown';mobileReceiptMode='unknown';requests.length=0;
      await phone.type('#input','Unknown phone image intent');await(await phone.$('#attach-input')).uploadFile(tinyImage);
      await phone.waitForSelector('#attach-strip:not([hidden]) img');
      await phone.waitForFunction(()=>!document.getElementById('send-btn').disabled);await tap(phone,'#send-btn');
      await phone.waitForSelector('.msg-delivery[data-state="sending"]');
      await phone.waitForFunction(()=>document.querySelector('#send-btn').getAttribute('aria-busy') === 'true');
      const stop=Date.now()+6000;
      while(!requests.some(r=>r.route==='/api/reply')&&Date.now()<stop) await new Promise(resolve=>setTimeout(resolve,25));
      const posts=requests.filter(r=>r.route==='/api/reply');assert.equal(posts.length,1);assert.equal(posts[0].body.images.length,1);
      retainedPhoneReceipt=posts[0].body.requestId;
      const saved=await phoneReceipt(phone,retainedPhoneReceipt);assert.equal(saved.attachmentIds.length,1);assert.equal(saved.text,'Unknown phone image intent');
      await phone.reload({waitUntil:'domcontentloaded'});await phone.waitForSelector('.session-item[data-session-id="chatgpt-silent-existing"]');
      if(await phone.$eval('#chat-screen',n=>n.hidden))await tap(phone,'.session-item[data-session-id="chatgpt-silent-existing"]');
      await phone.waitForSelector('[data-reply-id="'+retainedPhoneReceipt+'"] .msg-delivery[data-state="sending"]');
      assert.equal(requests.filter(r=>r.route==='/api/reply').length,1);
    });
    await checked('phone receipt automatically checks the original without retransmitting its image',async()=>{
      mobileReceiptMode='accepted';
      await phone.waitForSelector('[data-reply-id="'+retainedPhoneReceipt+'"] .msg-delivery[data-state="accepted"]');
      const checks=requests.filter(r=>r.route==='/api/reply-status'&&r.query.requestId===retainedPhoneReceipt);
      assert.ok(checks.length);assert.ok(checks.every(r=>r.method==='GET'&&Object.keys(r.body).length===0));
      assert.equal(requests.filter(r=>r.route==='/api/reply').length,1);
      assert.equal((await phoneReceipt(phone,retainedPhoneReceipt)).state,'accepted');
      mobileReplyMode='ok';
    });
    assert.deepEqual(phoneErrors,[]);
    const workflow=await browser.newPage();current=workflow;workflow.setDefaultTimeout(10000);await workflow.setViewport({width:1280,height:900});
    await workflow.goto(origin+'/workflow',{waitUntil:'networkidle2'});await workflow.click('#workflow-launch');await workflow.waitForSelector('.wf-step');
    await checked('workflow new ChatGPT target selects and saves silent transport',async()=>{
      assert.equal(await workflow.$eval('.wf-step[data-step-id="plan"] .wf-transport [data-transport="desktop"]',n=>n.getAttribute('aria-pressed')),'true');
      await tap(workflow,'.wf-step[data-step-id="plan"] .wf-transport [data-transport="silent"]');
      await workflow.$$eval('button',buttons=>buttons.find(n=>n.textContent==='保存模板').click());await workflow.waitForFunction(()=>__calls.some(([c])=>c==='workflow_save'));
      assert.equal(await workflow.evaluate(()=>__calls.find(([c])=>c==='workflow_save')[1].definition.steps[0].target.transport),'silent');
    });
    await checked('workflow old backend blocks silent new-target start before submitting',async()=>{
      await workflow.evaluate(()=>{__legacyCatalog=true;__calls=[];});
      await workflow.$$eval('.wf-field',fields=>{const input=fields.find(n=>n.querySelector('.wf-label')?.textContent==='这次要完成的任务').querySelector('textarea');input.value='Old backend guard task';input.dispatchEvent(new Event('input',{bubbles:true}));});
      await workflow.$$eval('button',buttons=>buttons.find(n=>n.textContent==='开始运行').click());
      await workflow.waitForFunction(()=>lingerWorkflows.state.error.includes('尚未确认支持工作流静默后台'));
      assert.equal(await workflow.evaluate(()=>__calls.filter(([c])=>c==='workflow_start').length),0);
      assert.equal(await workflow.evaluate(()=>lingerWorkflows.state.definition.steps[0].target.transport),'silent');
      assert.equal(await workflow.evaluate(()=>lingerWorkflows.state.requirement),'Old backend guard task');
      await workflow.evaluate(()=>__legacyCatalog=false);
    });
    await checked('workflow save response losing silent transport cannot overwrite local draft',async()=>{
      await workflow.evaluate(()=>{__dropTransport=true;__calls=[];});
      await workflow.$$eval('button',buttons=>buttons.find(n=>n.textContent==='保存模板').click());
      await workflow.waitForFunction(()=>lingerWorkflows.state.error.includes('没有保留静默通道选择'));
      assert.equal(await workflow.evaluate(()=>lingerWorkflows.state.definition.steps[0].target.transport),'silent');
      await workflow.evaluate(()=>__dropTransport=false);
    });
    await checked('workflow existing target persists its immutable actual session transport',async()=>{
      await workflow.$$eval('.wf-step',cards=>[...cards[0].querySelectorAll('button')].find(n=>n.getAttribute('aria-label')?.startsWith('会话：')).click());
      await workflow.waitForFunction(()=>[...document.querySelectorAll('.wf-menu button')].some(n=>n.textContent==='Silent existing'));
      await workflow.$$eval('.wf-menu button',buttons=>buttons.find(n=>n.textContent==='Silent existing').click());
      assert.equal(await workflow.evaluate(()=>lingerWorkflows.state.definition.steps[0].target.transport),'silent');
      assert.equal(await workflow.$$('.wf-step[data-step-id="plan"] .wf-transport').then(a=>a.length),0);assert.match(await workflow.$eval('.wf-step[data-step-id="plan"]',n=>n.textContent),/运行通道静默后台/);
    });
    await checked('workflow old backend blocks existing silent-session start even without target transport',async()=>{
      await workflow.evaluate(()=>{__legacyCatalog=true;__calls=[];lingerWorkflows.state.definition.steps[0].target.transport=null;});
      assert.equal(await workflow.evaluate(()=>lingerWorkflows.state.definition.steps[0].target.transport),null);
      await workflow.$$eval('button',buttons=>buttons.find(n=>n.textContent==='开始运行').click());
      await workflow.waitForFunction(()=>lingerWorkflows.state.error.includes('尚未确认支持工作流静默后台'));
      assert.equal(await workflow.evaluate(()=>__calls.filter(([c])=>c==='workflow_start').length),0);
      assert.equal(await workflow.evaluate(()=>lingerWorkflows.state.definition.steps[0].target.sessionId),'chatgpt-silent-existing');
      await workflow.evaluate(()=>__legacyCatalog=false);
    });
    await checked('workflow on a legacy host explains unsupported ChatGPT execution',async()=>{
      await workflow.$$eval('.wf-step',cards=>[...cards[1].querySelectorAll('button')].find(n=>n.getAttribute('aria-label')?.startsWith('客户端：')).click());
      await workflow.waitForSelector('.wf-client-picker');assert.equal(await workflow.$('.wf-client-option[data-engine="chatgpt"]'),null);assert.match(await workflow.$eval('.wf-other-clients',n=>n.textContent),/ChatGPT.*计划/);await workflow.keyboard.press('Escape');
    });
    await checked('workflow retarget submits explicit silent transport',async()=>{
      workflow.once('dialog',dialog=>dialog.accept());
      await workflow.$$eval('.wf-nav button',buttons=>buttons.find(n=>n.textContent.includes('run-fixture')||n.textContent.includes('暂停')).click());
      await workflow.waitForSelector('.wf-timeline');await workflow.$$eval('.wf-timeline button',buttons=>buttons.find(n=>n.textContent==='修改待执行步骤').click());
      await workflow.waitForSelector('[aria-label="修改待执行步骤"]');await tap(workflow,'[aria-label="修改待执行步骤"] [data-transport="silent"]');
      await workflow.$$eval('[aria-label="修改待执行步骤"] button',buttons=>buttons.find(n=>n.textContent==='保存修改').click());await workflow.waitForFunction(()=>__calls.some(([c])=>c==='workflow_retarget'));
      assert.equal(await workflow.evaluate(()=>__calls.find(([c])=>c==='workflow_retarget')[1].target.transport),'silent');
    });
    await checked('workflow old backend blocks silent retarget before submitting',async()=>{
      await workflow.evaluate(()=>{__legacyCatalog=true;__calls=[];});
      await workflow.$$eval('.wf-timeline button',buttons=>buttons.find(n=>n.textContent==='修改待执行步骤').click());
      await workflow.waitForSelector('[aria-label="修改待执行步骤"]');
      await workflow.$$eval('[aria-label="修改待执行步骤"] button',buttons=>buttons.find(n=>n.textContent==='保存修改').click());
      await workflow.waitForFunction(()=>lingerWorkflows.state.error.includes('尚未确认支持工作流静默后台'));
      assert.equal(await workflow.evaluate(()=>__calls.filter(([c])=>c==='workflow_retarget').length),0);
      assert.ok(await workflow.$('[aria-label="修改待执行步骤"]'),'retarget draft must remain open');
      await workflow.$$eval('[aria-label="修改待执行步骤"] button',buttons=>buttons.find(n=>n.textContent==='取消').click());
      await workflow.evaluate(()=>__legacyCatalog=false);
    });
    await checked('workflow retarget response losing silent transport preserves local run and open draft',async()=>{
      await workflow.evaluate(()=>{__dropTransport=true;__calls=[];});
      await workflow.$$eval('.wf-timeline button',buttons=>buttons.find(n=>n.textContent==='修改待执行步骤').click());
      await workflow.waitForSelector('[aria-label="修改待执行步骤"]');
      await workflow.$$eval('[aria-label="修改待执行步骤"] button',buttons=>buttons.find(n=>n.textContent==='保存修改').click());
      await workflow.waitForFunction(()=>lingerWorkflows.state.error.includes('没有保留静默通道选择'));
      assert.equal(await workflow.evaluate(()=>lingerWorkflows.state.run.definition.steps[0].target.transport),'silent');
      assert.ok(await workflow.$('[aria-label="修改待执行步骤"]'));
      await workflow.$$eval('[aria-label="修改待执行步骤"] button',buttons=>buttons.find(n=>n.textContent==='取消').click());
      await workflow.evaluate(()=>__dropTransport=false);
    });
    await workflow.screenshot({path:path.join(output,'workflow.png')});
    const report={passed:true,checks:results,modelTurnsStarted:0,productionConnections:0};fs.writeFileSync(path.join(output,'result.json'),JSON.stringify(report,null,2));console.log(JSON.stringify({passed:true,count:results.length,output}));
  }catch(error){
    fs.writeFileSync(path.join(output,'failure-requests.json'),JSON.stringify(requests.slice(-30),null,2));
    if(current){try{await current.screenshot({path:path.join(output,'failure.png')});fs.writeFileSync(path.join(output,'failure-dom.txt'),await current.$eval('body',n=>n.innerText));}catch{}}
    fs.writeFileSync(path.join(output,'result.json'),JSON.stringify({passed:false,checks:results,error:String(error.stack||error),modelTurnsStarted:0,productionConnections:0},null,2));throw error;
  }finally{await browser.close();for(const entry of streams.values())entry.res.end();server.close();}
}
main().catch(error=>{console.error(error);process.exitCode=1;server.close();});
