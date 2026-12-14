// Actual PC and phone bundles against local fixtures, without live approvals.
const assert = require('node:assert/strict'), fs = require('node:fs'), path = require('node:path'), http = require('node:http');
const runtime = require('./decision-test-runtime.cjs');
const source = fs.readFileSync(path.join(__dirname, 'settings-smoke.cjs'), 'utf8');
const responses = new Function('retentionOnly', 'agentRulesOnly', source.slice(source.indexOf('const settingsJson ='), source.indexOf('const stubJs =')) + '\nreturn responses;')(false, false);
const engine = process.env.LINGER_DECISION_ENGINE || 'chatgpt';
const sid = engine === 'cursor' ? 'cursor:aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee' : engine.replace('grok-bot','grokbot')+'-decisions-fixture';
const liveKey = engine === 'cursor' ? sid.split(':').at(-1) : sid;
const session = {id:sid,platform:engine,title:'Decision fixture',workspace:'C:/fixture',messages:[],messageCount:0,lastTs:Date.now(),botAgentId:'fixture-agent'};
const question = id => ({source:engine,bubbleId:id,kind:'ask_question',title:'Choose a direction',allowReject:true,
  questions:[{id:'q',prompt:'Which route?',allowCustomText:true,options:[{id:'A',label:'Route A',description:'First route'},{id:'B',label:'Route B'}]}]});
const permissions = id => ({source:'chatgpt',bubbleId:id,kind:'permissions',title:'需要联网读取项目文档',command:JSON.stringify({network:{enabled:true}}),allowAccept:true,allowReject:true});
const networkAccess = id => ({source:'chatgpt',bubbleId:id,kind:'network_access',title:'读取项目文档',command:'https://docs.example.test',allowAccept:true,allowReject:true});
Object.assign(responses.get_state,{sessions:[session],activeSessionId:sid,bridgeConnected:true,composerLive:{[liveKey]:{pendingDecision:question('pc-initial'),generating:true}}});
const stub = `localStorage.clear();localStorage.setItem('linger:client-engine',${JSON.stringify(engine)});
window.__responses=${JSON.stringify(responses)};window.__calls=[];window.__fail=false;const listeners=new Map();let counter=1;
window.__emitState=()=>{for(const [id,row] of listeners)if(row.event==='linger:state')window['_cb'+row.handler]({event:row.event,id,payload:structuredClone(window.__responses.get_state)})};
window.__TAURI_INTERNALS__={invoke:async(cmd,payload)=>{
if(cmd==='plugin:event|listen'){const id=counter++;listeners.set(id,payload);return id}
if(cmd==='plugin:event|unlisten'){listeners.delete(payload.eventId);return null}
if(cmd==='set_active_session'){__responses.get_state.activeSessionId=payload.id;__responses.get_state.activeRevision=(__responses.get_state.activeRevision||0)+1;return {activeRevision:__responses.get_state.activeRevision};}
if(cmd==='linger_resolve_composer_decision'){window.__calls.push(payload);if(window.__hold)await new Promise(resolve=>window.__releaseDecision=resolve);if(window.__fail)throw Error('fixture decision rejected');if(payload.action==='reconcile')return {ok:true,state:'delivery_unknown',requiresOriginal:true,message:'fixture original required'};return {ok:true}}
return structuredClone(window.__responses[cmd]??null)},transformCallback:cb=>{const id=counter++;window['_cb'+id]=cb;return id},
metadata:{currentWindow:{label:'linger-authorized-main'},currentWebview:{label:'linger-authorized-main'}},plugins:{path:{sep:'\\\\',delimiter:';'}}};`;
let decision = null, failPhone = false, phoneDecisions=null, backgroundDecision=null, holdState=false, stateReads=0, oldBridge=false, phonePhase='waitingUser',resumeAfterDecision=false;
const stateWaiters=[];
const backgroundSession={...session,id:sid+'-background',title:'Background fixture',workspace:'C:/other-project'};
const phoneCalls = [], streams = new Map();
const connection = {ok:true,protocolVersion:1,workspaceId:'decision-fixture-workspace',generation:1,
  capabilities:['account-switch-v1','workspace-guard-v1']};
const phoneFrame = view => ({sessions:[session,...(backgroundDecision?[backgroundSession]:[])],viewSessionId:view,activeSession:view?(view===backgroundSession.id?backgroundSession:session):null,
  waitSnapshot:{queueLength:0,sessionQueueCounts:{},sessionFronts:{},sessionRuntimeStatuses:{[sid]:{status:phonePhase}},decisionUpgradeSessionIds:oldBridge?[sid]:[]},
  composerLive:{[liveKey]:{pendingDecision:phoneDecisions?phoneDecisions[0]||null:decision,...(phoneDecisions?{decisions:phoneDecisions}: {})},...(backgroundDecision?{[backgroundSession.id]:{pendingDecision:backgroundDecision}}:{})},bridgeConnected:true,chatgptPortUp:true,busyAuto:{sessions:{},sent:{},pending:[],draftSessionIds:[]},ts:Date.now()});
const push = () => {for(const entry of streams.values())entry.res.write('event: state\ndata: '+JSON.stringify(phoneFrame(entry.view))+'\n\n')};
const server = http.createServer(async(req,res)=>{
  const url=new URL(req.url,'http://localhost'), route=url.pathname;
  const json=value=>{res.setHeader('content-type','application/json');res.end(JSON.stringify(value))};
  let raw='';for await(const part of req)raw+=part;const body=raw?JSON.parse(raw):{};
  if(process.env.LINGER_DECISION_FIXTURE_ONLY==='1'&&route==='/fixture-control'){
    if('decision'in body)decision=body.decision;if('decisions'in body)phoneDecisions=body.decisions;if('fail'in body)failPhone=body.fail;
    if('phonePhase'in body)phonePhase=body.phonePhase;if('resumeAfterDecision'in body)resumeAfterDecision=body.resumeAfterDecision;
    if('holdState'in body){holdState=body.holdState;if(!holdState)for(const release of stateWaiters.splice(0))release();}
    push();return json({calls:phoneCalls,stateReads});
  }
  if(route==='/fixture.js'){res.setHeader('content-type','text/javascript');return res.end(stub)}
  if(route.startsWith('/api/')) {
    if(url.searchParams.get('k')!=='fixture'){res.statusCode=401;return json({ok:false,error:'unauthorized'})}
    if(route==='/api/connection')return json(connection);
    if(url.searchParams.get('workspaceId')!==connection.workspaceId||url.searchParams.get('generation')!==String(connection.generation)){
      res.statusCode=409;return json({ok:false,error:'workspace_mismatch'});
    }
  }
  if(route==='/api/events'){res.writeHead(200,{'content-type':'text/event-stream'});const client=url.searchParams.get('client'),entry={res,view:url.searchParams.get('view')||null};streams.set(client,entry);res.write('event: state\ndata: '+JSON.stringify(phoneFrame(entry.view))+'\n\n');res.on('close',()=>{if(streams.get(client)===entry)streams.delete(client);});return}
  if(route==='/api/state'){stateReads++;if(holdState)await new Promise(resolve=>stateWaiters.push(resolve));return json(phoneFrame(url.searchParams.get('view')));}
  if(route==='/api/view'){const entry=streams.get(url.searchParams.get('client'));if(entry)entry.view=body.sessionId;return json({ok:true,frame:phoneFrame(body.sessionId)})}
  if(route==='/api/decision'){phoneCalls.push(body);if(failPhone)return json({ok:false,error:'fixture rejection'});if(body.action==='reconcile')return json({ok:true,state:'delivery_unknown',requiresOriginal:true,message:'fixture original required'});if(phoneDecisions)phoneDecisions=phoneDecisions.filter(c=>c.bubbleId!==body.bubbleId);if(body.sessionId===backgroundSession.id)backgroundDecision=null;decision=null;if(resumeAfterDecision)phonePhase='replying';push();return json({ok:true})}
  if(route.startsWith('/api/'))return json({ok:true,commands:[],models:[],steps:[],order:[],totalSteps:0});
  const mobile=route==='/phone'||!route.startsWith('/assets/')&&route!=='/';
  const root=path.join(__dirname,mobile?'../src-tauri/src/mobile/web':'../frontend');
  const file=path.join(root,route==='/'||route==='/phone'?'index.html':route.slice(1));
  if(!file.startsWith(root+path.sep)||!fs.existsSync(file)){res.statusCode=404;return res.end()}
  res.setHeader('content-type',file.endsWith('.js')?'text/javascript; charset=utf-8':file.endsWith('.css')?'text/css':file.endsWith('.html')?'text/html; charset=utf-8':'application/octet-stream');
  let content=fs.readFileSync(file);if(route==='/')content=content.toString().replace('<head>','<head><script src="/fixture.js"></script>');res.end(content);
});
if(process.env.LINGER_DECISION_FIXTURE_ONLY==='1')server.listen(0,'127.0.0.1',()=>console.log(JSON.stringify({origin:'http://127.0.0.1:'+server.address().port,sid})));
else (async()=>{
  let browser;const errors=[];
  try{
    const puppeteer=runtime.puppeteer();
    await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
    const fixtureBase='http://127.0.0.1:'+server.address().port;
    assert.equal((await fetch(fixtureBase+'/api/connection')).status,401);
    assert.equal((await fetch(fixtureBase+'/api/state?k=fixture')).status,409);
    assert.equal((await fetch(fixtureBase+'/api/state?k=fixture&workspaceId=other&generation=1')).status,409);
    browser=await puppeteer.launch({executablePath:runtime.browserPath(),headless:true,args:['--no-first-run','--disable-gpu']});
    console.log(JSON.stringify(runtime.evidence(await browser.version())));
    const pc=await browser.newPage();pc.on('pageerror',e=>errors.push('pc: '+e.message));pc.setDefaultTimeout(7000);await pc.setViewport({width:1280,height:820});
    await pc.goto('http://127.0.0.1:'+server.address().port,{waitUntil:'networkidle2'});
    const setPC=card=>pc.evaluate((key,card)=>{window.__responses.get_state.composerLive={[key]:{pendingDecision:card}};window.__emitState()},liveKey,card);
    await pc.waitForSelector('.linger-ui-decision-overlay');
    assert.equal(await pc.$eval('.linger-ui-decision-overlay__title',e=>e.textContent),'Choose a direction','Initial pending decision is visible without another state event');
    assert.equal(await pc.evaluate(()=>__responses.get_state.composerLive[Object.keys(__responses.get_state.composerLive)[0]].generating),true,'Decision appears before execution finishes');
    await setPC(question('pc-1'));await pc.waitForSelector('.linger-ui-decision-overlay');
    await pc.click('.linger-ui-decision-overlay__btn--ok');
    await pc.waitForSelector('.linger-ui-decision-overlay__error');
    assert.equal(await pc.evaluate(()=>__calls.length),0,'Unanswered questions never submit');
    if(process.argv[2])await pc.screenshot({path:path.resolve(process.argv[2]+'-pc.png')});
    await pc.click('.linger-ui-decision-overlay__opt');await pc.type('.linger-ui-decision-overlay__text','Custom route');
    assert.equal(await pc.$eval('.linger-ui-decision-overlay__opt',e=>e.getAttribute('aria-pressed')),'true','Selected option is exposed');
    await setPC(question('pc-1'));
    assert.equal(await pc.$eval('.linger-ui-decision-overlay__text',e=>e.value),'Custom route','State pushes retain the PC draft');
    await pc.evaluate(()=>window.__fail=true);await pc.click('.linger-ui-decision-overlay__btn--ok');
    await pc.waitForFunction(()=>window.__calls.length===1&&!document.querySelector('.linger-ui-decision-overlay__btn--ok').disabled);
    assert.ok(await pc.$('.linger-ui-decision-overlay'),'Failed submit keeps the card');
    assert.ok(await pc.$eval('.linger-ui-decision-overlay__error',e=>e.textContent.includes('fixture decision rejected')),'Failure appears beside retry');
    await pc.evaluate(()=>{window.__fail=false;window.__hold=true});await pc.click('.linger-ui-decision-overlay__btn--ok');
    await pc.waitForFunction(()=>__calls.length===2&&document.querySelector('.linger-ui-decision-overlay').getAttribute('aria-busy')==='true');
    assert.equal(await pc.$eval('.linger-ui-decision-overlay__opt',e=>e.disabled),true,'Options lock during submission');
    assert.equal(await pc.$eval('.linger-ui-decision-overlay__text',e=>e.disabled),true,'Answers lock during submission');
    await pc.$eval('.linger-ui-decision-overlay__btn--ok',e=>e.click());
    assert.equal(await pc.evaluate(()=>__calls.length),2,'Duplicate submission is suppressed');
    await pc.evaluate(()=>{__hold=false;__releaseDecision()});
    await pc.waitForFunction(()=>!document.querySelector('.linger-ui-decision-overlay'));
    const saved=await pc.evaluate(()=>window.__calls.at(-1));assert.equal(saved.sessionId,sid);assert.equal(saved.answers[0].text,'Custom route');
    await setPC(question('pc-2'));await pc.waitForSelector('.linger-ui-decision-overlay');assert.equal(await pc.$eval('.linger-ui-decision-overlay__text',e=>e.value),'','New request has no old answer');
    await pc.click('.linger-ui-decision-overlay__btn');await pc.waitForFunction(()=>!document.querySelector('.linger-ui-decision-overlay'));
    assert.equal(await pc.evaluate(()=>window.__calls.at(-1).action),'reject');
    const many={...question('pc-many'),title:'确认实施细节',allowReject:false,questions:Array.from({length:5},(_,i)=>({
      id:'q'+i,prompt:'选择第 '+(i+1)+' 项实施方案，完整阅读后再确认',allowCustomText:true,secret:i===4,
      options:i===4?[]:[{id:'A',label:'优先改善桌面的阅读与操作体验',description:'包含完整说明、多问题、主题切换和小窗口下的确认操作。'.repeat(4)},{id:'B',label:'保持当前实现'}]}))};
    const checkPCLayout=async label=>{
      const layout=await pc.evaluate(()=>{const card=document.querySelector('.linger-ui-decision-overlay__card').getBoundingClientRect(),actions=document.querySelector('.linger-ui-decision-overlay__actions').getBoundingClientRect(),body=document.querySelector('.linger-ui-decision-overlay__questions');return {width:innerWidth,height:innerHeight,pageWidth:document.documentElement.scrollWidth,top:card.top,bottom:card.bottom,left:card.left,right:card.right,actionsTop:actions.top,actionsBottom:actions.bottom,scrollable:body&&body.scrollHeight>body.clientHeight}});
      assert.ok(layout.top>=0&&layout.bottom<=layout.height+1,label+': card fits height');assert.ok(layout.left>=0&&layout.right<=layout.width+1&&layout.pageWidth<=layout.width,label+': no horizontal overflow');assert.ok(layout.actionsTop>=layout.top&&layout.actionsBottom<=layout.bottom,label+': actions remain visible');return layout;
    };
    await setPC(many);await pc.waitForSelector('.linger-ui-decision-overlay input[type=password]');
    assert.equal(await pc.$$('.linger-ui-decision-overlay__btn:not(.linger-ui-decision-overlay__btn--ok)').then(x=>x.length),0);
    await pc.$eval('.linger-ui-decision-overlay__btn--ok',e=>e.focus());await pc.keyboard.press('Tab');
    assert.equal(await pc.evaluate(()=>document.activeElement===document.querySelector('.linger-ui-decision-overlay__opt')),true,'Tab wraps within the decision');
    await pc.keyboard.down('Shift');await pc.keyboard.press('Tab');await pc.keyboard.up('Shift');
    assert.equal(await pc.evaluate(()=>document.activeElement===document.querySelector('.linger-ui-decision-overlay__btn--ok')),true,'Shift+Tab wraps backward');
    for(const [width,height,theme]of [[1280,820,'dark'],[800,600,'light'],[640,420,'dark']]){
      await pc.setViewport({width,height});await pc.evaluate(theme=>document.documentElement.dataset.theme=theme,theme);
      assert.equal((await checkPCLayout(width+' '+theme)).scrollable,true);
      if(process.argv[2])await pc.screenshot({path:path.resolve(process.argv[2]+'-pc-'+width+'.png')});
    }
    await setPC({...question('pc-command'),kind:'run_terminal',command:'npm run verify '+ 'long-argument/'.repeat(100),questions:[],allowAccept:false});
    await pc.waitForSelector('.linger-ui-decision-overlay pre');await checkPCLayout('Long command');
    assert.equal(await pc.$eval('.linger-ui-decision-overlay__btn--ok',e=>e.disabled),true,'Unavailable approval cannot submit');
    if (engine === 'chatgpt') {
      for (const [card,detail,label] of [
        [permissions('decision:pc-turn-permissions'),'申请的权限','仅本回合允许'],
        [networkAccess('decision:pc-network-access'),'网络访问详情','允许此次访问'],
      ]) {
        await setPC(card);
        const selector = 'pre[aria-label="' + detail + '"]';
        await pc.waitForSelector(selector);
        assert.equal(await pc.$eval(selector,el=>el.textContent),card.command);
        assert.equal(await pc.$eval('.linger-ui-decision-overlay__btn--ok',el=>el.textContent),label);
        await pc.click('.linger-ui-decision-overlay__btn--ok');
        await pc.waitForFunction(()=>!document.querySelector('.linger-ui-decision-overlay'));
        const reply = await pc.evaluate(()=>__calls.at(-1));
        assert.deepEqual([reply.sessionId,reply.bubbleId,reply.kind,reply.action],[sid,card.bubbleId,card.kind,'accept']);
      }
    }
    await setPC(null);await pc.waitForFunction(()=>!document.querySelector('.linger-ui-decision-overlay')&&!document.documentElement.classList.contains('linger-decision-lock'));
    await pc.evaluate((sid,card)=>{__responses.get_state.composerLive={[sid]:{pendingDecision:card}};__emitState()},sid,question('pc-exact-key'));
    await pc.waitForSelector('.linger-ui-decision-overlay');
    await pc.click('.linger-ui-decision-overlay__btn');
    await pc.waitForFunction(()=>!document.querySelector('.linger-ui-decision-overlay'));
    assert.equal(await pc.evaluate(()=>__calls.at(-1).bubbleId),'pc-exact-key','Exact full session IDs display and resolve too');
    const multi={...question('pc-multiple'),questions:[{id:'q',prompt:'Choose several',selectionMode:'multiple',allowCustomText:false,options:[{id:'A',label:'Alpha'},{id:'B',label:'Beta'}]},{id:'optional',prompt:'Optional note',required:false,allowCustomText:true,options:[]}]};
    await setPC(multi);await pc.waitForSelector('.linger-ui-decision-overlay');
    // Reset deterministically before selecting both; toggles must preserve the other choice.
    await setPC({...multi,bubbleId:'pc-multiple-reset'});await pc.waitForFunction(()=>document.querySelector('.linger-ui-decision-overlay__title')?.textContent==='Choose a direction');
    const multiOptions=await pc.$$('.linger-ui-decision-overlay__opt');await multiOptions[0].click();await multiOptions[1].click();
    await pc.click('.linger-ui-decision-overlay__btn--ok');await pc.waitForFunction(()=>!document.querySelector('.linger-ui-decision-overlay'));
    assert.deepEqual(await pc.evaluate(()=>JSON.parse(JSON.stringify(__calls.at(-1).answers[0].selectedOptionIds))),['A','B']);
    const cards=[question('pc-head'),question('pc-later')];
    await pc.evaluate((key,cards)=>{__responses.get_state.composerLive={[key]:{pendingDecision:cards[0],decisions:cards}};__emitState()},liveKey,cards);
    await pc.waitForSelector('.decision-queue-select');await pc.select('.decision-queue-select','pc-later');
    await pc.click('.linger-ui-decision-overlay__opt');await pc.click('.linger-ui-decision-overlay__btn--ok');
    await pc.waitForFunction(()=>__calls.at(-1).bubbleId==='pc-later');
    assert.ok(await pc.$('.linger-ui-decision-overlay'),'Unanswered head remains after later request resolved');
    await setPC({...question('pc-unknown'),deliveryState:'delivery_unknown',allowAccept:false,allowReject:false,recoveryHint:'请重新核对'});
    await pc.waitForFunction(()=>[...document.querySelectorAll('.linger-ui-decision-overlay button')].some(b=>b.textContent==='重新核对'));
    await pc.$$eval('.linger-ui-decision-overlay button',buttons=>buttons.find(b=>b.textContent==='重新核对').click());
    await pc.waitForFunction(()=>__calls.at(-1).action==='reconcile');
    assert.ok(await pc.$('.linger-ui-decision-overlay'),'Unknown result is retained after non-authoritative reconciliation');
    await setPC({...question('pc-offline-window'),connected:false,deliveryState:'delivery_unknown'});
    await pc.waitForFunction(()=>document.querySelector('.linger-ui-decision-overlay__btn--ok')?.disabled);
    const offlineCalls=await pc.evaluate(()=>__calls.length);await pc.$eval('.linger-ui-decision-overlay__btn--ok',button=>button.click());assert.equal(await pc.evaluate(()=>__calls.length),offlineCalls,'Disconnected original window cannot submit');
    await setPC(null);
    await pc.evaluate((background,card)=>{__responses.get_state.sessions.push(background);__responses.get_state.composerLive={[background.id]:{pendingDecision:card}};__emitState()},backgroundSession,question('pc-background'));
    await pc.waitForFunction(()=>document.querySelector('.linger-global-decisions')?.textContent.includes('Background fixture'));
    await pc.click('.linger-global-decisions summary');
    await pc.waitForFunction(()=>{
      const button = document.querySelector('.linger-global-decisions[open] button');
      if (!button) return false;
      const rect = button.getBoundingClientRect();
      return button.contains(document.elementFromPoint(rect.x + rect.width / 2, rect.y + rect.height / 2));
    });
    await pc.click('.linger-global-decisions button');
    await pc.waitForSelector('.linger-ui-decision-overlay');await pc.click('.linger-ui-decision-overlay__opt');await pc.click('.linger-ui-decision-overlay__btn--ok');
    await pc.waitForFunction(()=>__calls.at(-1).bubbleId==='pc-background');
    assert.equal(await pc.evaluate(()=>__calls.at(-1).sessionId),backgroundSession.id,'PC global entry routes to the captured background session');
    await setPC(null);
    await pc.evaluate(sid=>{__responses.get_state.waitSnapshot={...__responses.get_state.waitSnapshot,decisionUpgradeSessionIds:[sid]};__emitState()},sid);
    await pc.waitForFunction(()=>document.querySelector('.linger-global-decisions')?.textContent.includes('连接需升级'));
    await pc.evaluate(()=>{__responses.get_state.waitSnapshot.decisionUpgradeSessionIds=[];__emitState()});
    await pc.evaluate(sid=>{__responses.get_state.waitSnapshot.sessionFronts={[sid]:{requestId:'ordinary-completed-wait',sessionId:sid,message:'回复已完成，请选择下一步',followups:['查看报告','执行下一项']}};__emitState()},sid);
    assert.equal(await pc.$('.linger-ui-decision-overlay'),null,'Ordinary completed reply and followup buttons are not a decision');
    await pc.evaluate(()=>{__responses.get_state.waitSnapshot.sessionFronts={};__emitState()});
    const phone=await browser.newPage();phone.setDefaultTimeout(7000);phone.on('pageerror',e=>errors.push('phone: '+e.message));await phone.setViewport({width:390,height:844,isMobile:true});
    await phone.evaluateOnNewDocument(engine=>localStorage.setItem('linger.mobile.clientEngine.v1',engine),engine);
    await phone.goto('http://127.0.0.1:'+server.address().port+'/phone#k=fixture',{waitUntil:'domcontentloaded'});
    await phone.waitForSelector('.session-item[data-session-id="'+sid+'"]');
    phonePhase='replying';push();
    await phone.waitForSelector('.session-item.is-replying[data-session-id="'+sid+'"]');
    await phone.click('#status-filter [data-status="replying"]');
    await phone.click('.session-item[data-session-id="'+sid+'"]');
    await phone.waitForFunction(()=>!document.getElementById('chat-screen').hidden);
    assert.equal(await phone.$eval('#decision-card',e=>e.hidden),true,'A running turn without an interaction has no decision card');
    decision=question('phone-mid-execution');phonePhase='waitingUser';resumeAfterDecision=false;push();
    await phone.waitForSelector('#decision-card:not([hidden])');
    assert.equal(await phone.$eval('#chat-screen',e=>e.hidden),false,'In-execution prompt must keep the exact chat detail open');
    assert.equal(await phone.evaluate(()=>lingerMobileTurnedSessions({s:{status:'replying'}},{s:{status:'waitingUser',interactionKind:'decision'}}).length),0,'Native decision is not a reply-completion event');
    await phone.click('#decision-card .decision-option-copy');await phone.click('#decision-card .decision-button--accept');
    await phone.waitForFunction(()=>document.getElementById('decision-card').hidden);
    assert.equal(phoneCalls.at(-1).bubbleId,'phone-mid-execution');
    assert.equal(await phone.$eval('#chat-screen',e=>e.hidden),false,'Answering resumes the model in the same detail');
    assert.equal(await phone.evaluate(()=>lingerMobileTurnedSessions({s:{status:'waitingUser',interactionKind:'decision'}},{s:{status:'waitingUser'}}).length),0,'Prompt disappearing before model resumes is not a completion');
    phonePhase='replying';push();await phone.waitForFunction(()=>!document.getElementById('chat-screen').hidden);
    session.messages=[{id:'actual-final',role:'assistant',body:'工作已完成，请选择下一步',ts:Date.now()}];phonePhase='waitingUser';resumeAfterDecision=false;push();
    await phone.waitForFunction(()=>!document.getElementById('list-screen').hidden);
    assert.equal(await phone.$eval('#decision-card',e=>e.hidden),true,'Actual completed assistant reply does not generate a decision');
    await phone.click('#status-filter [data-status="all"]');
    session.messages=[];
    decision=question('phone-project-inbox');backgroundDecision=question('phone-other-project');push();
    await phone.waitForFunction(()=>document.querySelectorAll('#session-list .linger-project-decisions').length===2);
    const inboxes=await phone.$$eval('#session-list .linger-project-decisions',boxes=>boxes.map(box=>({
      key:box.dataset.decisionGroupKey,nextKey:box.nextElementSibling?.dataset.groupKey,
      nextHead:box.nextElementSibling?.classList.contains('group-head'),text:box.textContent,
      safe:box.getBoundingClientRect().top>=document.getElementById('list-topbar').getBoundingClientRect().bottom,
    })));
    assert.ok(inboxes.every(box=>box.nextHead&&box.key===box.nextKey&&box.safe),'Decision inboxes sit directly above their own project header, below the phone topbar');
    assert.ok(inboxes.find(box=>box.key==='c:/fixture').text.includes('Decision fixture'));
    assert.ok(!inboxes.find(box=>box.key==='c:/fixture').text.includes('Background fixture'),'Other projects never leak into a project inbox');
    assert.ok(inboxes.find(box=>box.key==='c:/other-project').text.includes('Background fixture'));
    assert.equal(await phone.$('#list-screen > .linger-global-decisions'),null,'No global list banner remains above the projects');
    await phone.$eval('.group-head[data-group-key="c:/fixture"]',e=>e.click());
    await phone.waitForSelector('.group-head[data-group-key="c:/fixture"].collapsed');
    assert.equal(await phone.$$eval('#session-list .linger-project-decisions',boxes=>boxes.length),2,'Collapsed projects keep their decision entry');
    await phone.$eval('.linger-project-decisions[data-decision-group-key="c:/fixture"]',e=>e.open=true);push();
    await phone.waitForFunction(()=>document.querySelector('.linger-project-decisions[data-decision-group-key="c:/fixture"]')?.open);
    for(const width of [390,320]){
      await phone.setViewport({width,height:844,isMobile:true});
      assert.equal(await phone.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),true,'Project decisions fit '+width+'px');
      assert.ok(await phone.$$eval('.linger-project-decisions summary,.linger-project-decisions[open] button',nodes=>nodes.every(n=>n.getBoundingClientRect().height>=44)),'Project decision touch targets remain at least 44px');
      if(process.argv[2])await phone.screenshot({path:path.resolve(process.argv[2]+'-project-'+width+'.png')});
    }
    await phone.setViewport({width:390,height:844,isMobile:true});
    await phone.click('.linger-project-decisions[data-decision-group-key="c:/fixture"] button');
    await phone.waitForSelector('#decision-card:not([hidden])');
    await phone.click('#decision-card .decision-option-copy');await phone.click('#decision-card .decision-button--accept');
    await phone.waitForFunction(()=>document.getElementById('decision-card').hidden);
    assert.equal(phoneCalls.at(-1).sessionId,sid,'Project inbox opens and answers the exact session, even while its group is collapsed');
    backgroundDecision=null;push();
    await phone.waitForFunction(()=>!document.querySelector('#session-list .linger-project-decisions'));
    await phone.waitForSelector('#chat-screen:not([hidden])');
    decision={...question('phone-1'),title:'下一步，按哪个方向推进？',questions:[{id:'q',prompt:'选择本次改版的实施方案',allowCustomText:true,options:[
      {id:'A',label:'先优化核心体验',description:'聚焦页面布局与交互，保留现有功能，快速交付。'},
      {id:'B',label:'完整升级视觉风格',description:'统一卡片、间距与状态反馈，覆盖深色和浅色。'}]}]};
    push();await phone.waitForSelector('#decision-card:not([hidden])');
    if(process.argv[2])await phone.screenshot({path:path.resolve(process.argv[2]+'-phone.png')});
    await phone.click('#decision-card .decision-option-copy');await phone.type('#decision-card textarea','Phone answer');
    assert.equal(await phone.$eval('#decision-card input[type=radio]',e=>e.checked),true,'Full option label is tappable');
    assert.equal(await phone.$eval('#input',e=>getComputedStyle(e).display),'none','Decision takes the place of the idle composer');
    push();assert.equal(await phone.$eval('#decision-card textarea',e=>e.value),'Phone answer','SSE does not wipe a draft');
    failPhone=true;await phone.$eval('#decision-card .decision-actions button:last-child',e=>e.click());await phone.waitForFunction(()=>!document.querySelector('.decision-error').hidden);
    assert.equal(await phone.$eval('#decision-card',e=>e.hidden),false);
    assert.equal(await phone.$eval('.decision-error',e=>!e.hidden&&e.textContent.includes('fixture rejection')),true,'Failure stays visible beside the retry action');
    await phone.waitForFunction(()=>!document.querySelector('.decision-button--accept').disabled);
    if(process.argv[2])await phone.screenshot({path:path.resolve(process.argv[2]+'-phone-retry.png')});
    failPhone=false;await phone.$eval('#decision-card .decision-actions button:last-child',e=>e.click());await phone.waitForFunction(()=>document.getElementById('decision-card').hidden);
    assert.equal(phoneCalls.at(-1).answers[0].text,'Phone answer');assert.equal(phoneCalls.at(-1).sessionId,sid);
    assert.deepEqual(phoneCalls.at(-1).answers[0].selectedOptionIds,['A']);
    assert.notEqual(await phone.$eval('#input',e=>getComputedStyle(e).display),'none','Normal composer returns after resolution');
    const checkLayout=async label=>{
      const layout=await phone.evaluate(()=>{
        const card=document.getElementById('decision-card').getBoundingClientRect();
        const actions=document.querySelector('.decision-actions').getBoundingClientRect();
        const body=document.querySelector('.decision-body');
        return {width:innerWidth,pageWidth:document.documentElement.scrollWidth,top:card.top,bottom:card.bottom,
          actionsTop:actions.top,actionsBottom:actions.bottom,height:visualViewport.height,
          scrollable:body.scrollHeight>body.clientHeight,buttons:[...document.querySelectorAll('.decision-actions button')].map(e=>e.getBoundingClientRect().height)};
      });
      assert.ok(layout.pageWidth<=layout.width,label+': no horizontal overflow');
      assert.ok(layout.top>=0&&layout.bottom<=layout.height+1,label+': card fits viewport');
      assert.ok(layout.actionsTop>=layout.top&&layout.actionsBottom<=layout.bottom+1,label+': actions stay inside card');
      assert.ok(layout.buttons.every(h=>h>=44),label+': touch targets at least 44px');
      return layout;
    };
    decision={...question('phone-many'),title:'确认实施细节',allowReject:false,questions:Array.from({length:4},(_,i)=>({
      id:'q'+i,prompt:i===3?'输入私密备注':'选择第 '+(i+1)+' 项实施方案，较长内容也应完整阅读',secret:i===3,allowCustomText:true,
      options:i===3?[]:[{id:'a',label:'优先改善移动端的阅读与操作体验',description:'包含长文本、多问题、主题切换和小屏幕下的确认操作。'},{id:'b',label:'保持当前实现'}]}))};
    push();await phone.waitForSelector('#decision-card input[type=password]');
    assert.equal(await phone.$eval('#decision-card textarea',e=>e.value),'','A new decision clears the previous draft');
    assert.equal(await phone.$$('.decision-button--reject').then(x=>x.length),0,'Forbidden reject action stays absent');
    assert.equal((await checkLayout('390 dark')).scrollable,true);
    if(process.argv[2])await phone.screenshot({path:path.resolve(process.argv[2]+'-phone-multi.png')});
    await phone.evaluate(()=>document.documentElement.dataset.theme='light');
    await phone.setViewport({width:320,height:568,isMobile:true});
    await phone.waitForFunction(()=>innerWidth===320&&document.getElementById('app').clientHeight<=568);
    await phone.waitForFunction(()=>getComputedStyle(document.querySelector('.decision-option')).backgroundColor===getComputedStyle(document.body).backgroundColor);
    await checkLayout('320 light');
    if(process.argv[2])await phone.screenshot({path:path.resolve(process.argv[2]+'-phone-light-compact.png')});
    await phone.setViewport({width:390,height:420,isMobile:true});
    await phone.waitForFunction(()=>innerWidth===390&&document.getElementById('app').clientHeight<=420);
    await phone.$eval('.decision-body',e=>e.scrollTop=e.scrollHeight);
    assert.equal((await checkLayout('Short keyboard-sized viewport')).scrollable,true);
    if(process.argv[2])await phone.screenshot({path:path.resolve(process.argv[2]+'-phone-short.png')});
    decision={source:engine,bubbleId:'command',kind:'run_terminal',title:'允许执行这条命令？',command:'npm run verify -- --report=artifacts/mobile-decisions/verification-report.json',allowReject:true,allowAccept:false};push();
    await phone.waitForSelector('#decision-card pre');
    assert.equal(await phone.$$('.decision-button--accept').then(x=>x.length),0,'Forbidden accept action stays absent');
    await checkLayout('Long command');
    if(process.argv[2])await phone.screenshot({path:path.resolve(process.argv[2]+'-phone-command.png')});
    await phone.waitForSelector('#decision-card:not([hidden])');await phone.$eval('#decision-card .decision-actions button:first-child',e=>e.click());await phone.waitForFunction(()=>document.getElementById('decision-card').hidden);assert.equal(phoneCalls.at(-1).action,'reject');
    if (engine === 'chatgpt') {
      for (const [card,eyebrow,detail,label] of [
        [permissions('decision:phone-turn-permissions'),'权限审批','申请的权限','仅本回合允许'],
        [networkAccess('decision:phone-network-access'),'网络访问审批','网络访问详情','允许此次访问'],
      ]) {
        decision = card;
        push();
        await phone.waitForSelector('#decision-card .decision-button--accept');
        assert.equal(await phone.$eval('.decision-eyebrow',el=>el.textContent),eyebrow);
        assert.equal(await phone.$eval('.decision-command > div',el=>el.textContent),detail);
        assert.equal(await phone.$eval('.decision-command pre',el=>el.textContent),card.command);
        assert.equal(await phone.$eval('.decision-button--accept',el=>el.textContent),label);
        await phone.click('.decision-button--reject');
        await phone.waitForFunction(()=>document.getElementById('decision-card').hidden);
        const reply = phoneCalls.at(-1);
        assert.deepEqual([reply.sessionId,reply.bubbleId,reply.kind,reply.action],[sid,card.bubbleId,card.kind,'reject']);
      }
    }
    await phone.setViewport({width:390,height:844,isMobile:true});
    const head = {...question('phone-head'),blocking:false,chatIndependent:true};
    const later = {...multi,bubbleId:'phone-later',blocking:true,chatIndependent:false};
    phoneDecisions = [head]; push();
    await phone.waitForSelector('#decision-card textarea');
    await phone.type('#decision-card textarea','retained draft');
    phoneDecisions = [head,later]; push();
    await phone.waitForSelector('#decision-card .decision-queue-select');
    assert.equal(await phone.$eval('#decision-card textarea',el=>el===document.activeElement),true,'Adding a second request keeps the draft focused');
    phoneDecisions = [head]; push();
    await phone.waitForFunction(()=>!document.querySelector('#decision-card .decision-queue-select'));
    assert.equal(await phone.$eval('#decision-card textarea',el=>el.value),'retained draft','Removing the other request preserves the selected draft');
    phoneDecisions = [head,later]; push();
    await phone.waitForSelector('#decision-card .decision-queue-select');
    await phone.select('#decision-card .decision-queue-select','phone-later');
    await phone.waitForSelector('#decision-card input[type=checkbox]');const checks=await phone.$$('#decision-card input[type=checkbox]');await checks[0].click();await checks[1].click();
    await phone.select('#decision-card .decision-queue-select','phone-head');assert.equal(await phone.$eval('#decision-card textarea',e=>e.value),'retained draft','Each queue item keeps its own draft');
    await phone.select('#decision-card .decision-queue-select','phone-later');assert.equal(await phone.$$eval('#decision-card input[type=checkbox]:checked',nodes=>nodes.length),2);
    await phone.click('#decision-card .decision-button--accept');await phone.waitForFunction(()=>!document.querySelector('#decision-card .decision-queue-select'));
    assert.equal(phoneCalls.at(-1).bubbleId,'phone-later');assert.deepEqual(phoneCalls.at(-1).answers[0].selectedOptionIds,['A','B']);
    await phone.$eval('#decision-card .decision-actions button',e=>e.click());await phone.waitForFunction(()=>document.getElementById('decision-card').hidden);
    assert.notEqual(await phone.$eval('#input',e=>getComputedStyle(e).display),'none','Deferred nonblocking questions allow ordinary chat');
    await phone.$eval('#chat-screen .linger-global-decisions',e=>e.open=true);await phone.click('#chat-screen .linger-global-decisions button');await phone.waitForSelector('#decision-card:not([hidden])');
    assert.equal(await phone.$eval('#decision-card textarea',e=>e.value),'retained draft');
    phoneDecisions=null;decision=question('before-bfcache');push();await phone.waitForSelector('#decision-card:not([hidden])');
    holdState=true;const readsBefore=stateReads,callsBefore=phoneCalls.length;
    await phone.evaluate(()=>{const event=new Event('pageshow');Object.defineProperty(event,'persisted',{value:true});dispatchEvent(event);});
    await phone.waitForFunction(()=>document.querySelector('.decision-button--accept')?.disabled);
    await phone.$eval('.decision-button--accept',button=>button.click());assert.equal(phoneCalls.length,callsBefore,'Stale cards cannot submit while baseline is pending');
    const baselineDeadline=Date.now()+7000;while(stateReads<=readsBefore&&Date.now()<baselineDeadline)await new Promise(resolve=>setTimeout(resolve,10));
    assert.ok(stateReads>readsBefore,'BFCache recovery forces an HTTP baseline even with an OPEN stream');
    decision=null;push();holdState=false;for(const release of stateWaiters.splice(0))release();
    await phone.waitForFunction(()=>document.getElementById('decision-card').hidden);
    backgroundDecision=question('background-question');push();await phone.waitForSelector('#chat-screen .linger-global-decisions:not([hidden])');
    await phone.$eval('#chat-screen .linger-global-decisions',e=>e.open=true);await phone.click('#chat-screen .linger-global-decisions button');await phone.waitForSelector('#decision-card:not([hidden])');
    await phone.click('#decision-card .decision-option-copy');await phone.click('#decision-card .decision-button--accept');await phone.waitForFunction(()=>document.getElementById('decision-card').hidden);
    assert.equal(phoneCalls.at(-1).sessionId,backgroundSession.id,'Background entry opens and answers the exact session');
    backgroundDecision={...question('phone-unknown'),deliveryState:'delivery_unknown',allowAccept:false,allowReject:false,recoveryHint:'请重新核对'};push();
    await phone.waitForFunction(()=>[...document.querySelectorAll('#decision-card button')].some(b=>b.textContent==='重新核对'));
    await phone.$$eval('#decision-card button',buttons=>buttons.find(b=>b.textContent==='重新核对').click());
    await phone.waitForFunction(()=>document.getElementById('decision-card').getAttribute('aria-busy')!=='true');
    assert.equal(phoneCalls.at(-1).action,'reconcile');assert.equal(await phone.$eval('#decision-card',e=>e.hidden),false,'Unknown phone card remains available for original-client recovery');
    backgroundDecision={...question('phone-offline-window'),connected:false,deliveryState:'delivery_unknown'};push();await phone.waitForFunction(()=>document.querySelector('.decision-button--accept')?.disabled);
    await phone.type('#decision-card textarea','retained across native reconnect');backgroundDecision={...backgroundDecision,connected:true};push();await phone.waitForFunction(()=>!document.querySelector('.decision-button--accept').disabled);assert.equal(await phone.$eval('#decision-card textarea',e=>e.value),'retained across native reconnect');
    oldBridge=true;push();await phone.waitForFunction(()=>[...document.querySelectorAll('.linger-global-decisions')].some(box=>box.textContent.includes('连接需升级')));
    assert.deepEqual(errors,[]);console.log(engine+' PC + phone decisions passed: validation, multi-select/optional, exact sessions, selectable queues, per-card drafts, nonblocking defer, background inbox, inline retry, compact layout and private input.');
  }catch(error){console.error('UI diagnostics:',errors);throw error}
  finally{if(browser)await browser.close();for(const entry of streams.values())entry.res.end();server.close();server.closeAllConnections()}
})().catch(error=>{console.error(error);process.exitCode=1});
