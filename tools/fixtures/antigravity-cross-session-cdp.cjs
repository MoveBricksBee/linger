// Private CDP fixture: execute the shipped UI helper, never connect to a client.
'use strict';
const fs=require('node:fs'),http=require('node:http'),vm=require('node:vm'),path=require('node:path');
const {webcrypto}=require('node:crypto');
const {pathToFileURL}=require('node:url');
const {WebSocketServer}=require(process.argv[2]);
const root=process.argv[3],source=fs.readFileSync(process.argv[4],'utf8');
const config=()=>JSON.parse(fs.readFileSync(root+'/mock.json','utf8'));
const log=value=>fs.appendFileSync(root+'/cdp.jsonl',JSON.stringify(value)+'\n');
const transcript=(home,thread)=>path.join(home,'.gemini','antigravity','brain',thread,'.system_generated','logs','transcript.jsonl');
const nativeSteps=new Map(), tabStorage=new Map(), pausedStops=new Map(), cachedPages=new Map();
const stepKey=(thread,{stepIndex,createdAtSeconds})=>JSON.stringify([thread,stepIndex,createdAtSeconds]);
function newNativeInput(thread,users) {
 const now=Date.now();
 const position={stepIndex:(users.at(-1)?.nativeInput?.position.stepIndex??-1)+1,createdAtSeconds:Math.floor(now/1000)};
 const input={position,trajectoryId:'trajectory-'+thread,nanos:now%1000*1e6};
 nativeSteps.set(stepKey(thread,position),input);
 return input;
}
function appendInput(home,thread,text,nativeInput,identityFirst=false) {
 const file=transcript(home,thread);
 const {stepIndex,createdAtSeconds}=nativeInput.position;
 fs.mkdirSync(path.dirname(file),{recursive:true});
 const position={type:'USER_INPUT',step_index:stepIndex};
 const identity={
  created_at:new Date(createdAtSeconds*1000).toISOString().replace('.000Z',`.${String(nativeInput.nanos).padStart(9,'0')}Z`),
  source_trajectory_step_info:{cascade_id:thread,trajectory_id:nativeInput.trajectoryId,step_index:stepIndex}};
 fs.appendFileSync(file,JSON.stringify(identityFirst?{...position,...identity,content:text}:{...position,content:text,...identity})+'\n');
}
function bubble(text,thread,nativeInput) {
 if (!nativeInput)return {innerText:text};
 const {stepIndex,createdAtSeconds}=nativeInput.position;
 const container={getAttribute:name=>name==='data-step-index'?String(stepIndex):null};
 const userStep={step:{case:'userInput'},metadata:{createdAt:{seconds:BigInt(createdAtSeconds),nanos:nativeInput.nanos},
  sourceTrajectoryStepInfo:{cascadeId:thread,trajectoryId:nativeInput.trajectoryId,stepIndex}}};
 return {innerText:text,nativeInput,closest:selector=>selector==='[data-testid="user-message"][data-step-index]'?container:null,
  __reactFiberFixture:{return:{memoizedProps:{userStep},return:{stateNode:container}}}};
}
let revision='',pages=[],navigated=false;
const visible=()=>({width:400,height:80});
function refresh(){
 const c=config();if(c.revision===revision)return c;
 revision=c.revision;navigated=false;
 pages=['source','target'].map((id,index)=>{
  const initialThread=index?c.target:c.source;
  const previous=pages.find(page=>page.id===id);
  if(c.cachePage===id&&previous){
   previous.lifecycle.get('pagehide')?.({isTrusted:true,persisted:true});
   cachedPages.set(id,previous);
  }
  if(c.restoreCachedPage===id&&cachedPages.has(id)){
   previous?.lifecycle.get('pagehide')?.({isTrusted:true,persisted:false});
   const restored=cachedPages.get(id);
   cachedPages.delete(id);
   restored.lifecycle.get('pageshow')?.({isTrusted:true,persisted:true});
   restored.restoredFromCache=true;
   log({kind:'document-restored-from-cache',page:id});
   return restored;
  }
  const prior=c.tracked&&c.reloadPage!==id&&c.cachePage!==id&&previous&&previous.account===c.account&&
   previous.location.pathname==='/c/'+initialThread&&previous;
  let href='https://127.0.0.1:49152/c/'+initialThread+'?section=project';
  const location={get href(){return href},set href(value){href=new URL(value,href).href;navigated=true;},get pathname(){return new URL(href).pathname}};
  const page={id,location,account:c.account,input:null,body:'',stopped:false,sent:0,users:[],busy:()=>{
   const thread=/^\/c\/(.*)$/.exec(location.pathname)?.[1];
   return !page.stopped&&(thread===c.source&&!c.sourceIdle || !!c.targetBusy&&thread===c.target ||
      !!c.createdBusy&&thread===c.created || !!c.busyAfterNavigate&&navigated || !!c.deferRunStatus&&page.sent);
  }};
  const file=c.tracked&&transcript(c.home,initialThread);
  if(file&&fs.existsSync(file)){
   const complete=fs.readFileSync(file,'utf8').split('\n');
   complete.pop();
   for(const line of complete.filter(Boolean)){
    const record=JSON.parse(line);
    if(record.type==='USER_INPUT'){
     const position={stepIndex:record.step_index,createdAtSeconds:Math.floor(Date.parse(record.created_at)/1000)};
     const source=record.source_trajectory_step_info;
     const nativeInput=Number.isInteger(position.stepIndex)&&Number.isInteger(position.createdAtSeconds)?
      source?{position,trajectoryId:source.trajectory_id,nanos:Number(record.created_at.slice(20,29))}:
      nativeSteps.get(stepKey(initialThread,position))??{position,trajectoryId:'trajectory-'+initialThread,nanos:0}:null;
     page.users.push(bubble(record.content,initialThread,nativeInput));
    }
   }
  }else if(file&&prior){
   // Temporarily losing access to the exported log leaves the native page intact.
   page.users=prior.users.slice();
  }
  const historical=index?c.targetHistory:c.sourceHistory;
  if(historical&&page.users.length)page.users.at(-1).innerText=historical;
  else if(!page.users.length&&(historical||c.history))page.users.push(bubble(historical||c.history));
  if(prior){
   page.users=page.users.map((row,i)=>prior.users[i]?.innerText===row.innerText&&
    JSON.stringify(prior.users[i]?.nativeInput)===JSON.stringify(row.nativeInput)?prior.users[i]:row);
  }
  if(c.reloadPage===id)log({kind:'document-reloaded',page:id});
  if(c.coldReplacement===id){
   page.users[page.users.length-1]=bubble(page.users.at(-1).innerText,initialThread,c.replacementInput);
   log({kind:'cold-replacement',page:id,nativeInput:c.replacementInput});
  }
  const input=page.input={innerText:index?c.targetDraft||'':c.draft||'',getBoundingClientRect:visible,focus(){document.activeElement=input;}};
  const sidebar={__reactFiberFixture:{dependencies:{firstContext:{memoizedValue:{store:{getState:()=>({sidebarProjects:{enabled:true,projects:[{id:'project',folderUris:[c.workspace]}]}})}}}}}};
  const stop={getBoundingClientRect:visible,closest:()=>null,matches:()=>false,click(){
   if(!c.tracked)throw Error('must never stop another thread');
   const thread=location.pathname.slice(3);
   log({kind:'stop',page:id,thread,nativeInput:page.users.at(-1)?.nativeInput});
   page.stopped=true;
   const mode=id==='source'?c.sourceStopMode||c.stopMode:c.stopMode;
   if(mode==='no-ack')return;
   if(mode==='no-ack-running'){page.stopped=false;return;}
   if(mode==='advance'){
    const nativeInput=newNativeInput(thread,page.users);
    appendInput(c.home,thread,'new native turn',nativeInput);
    page.users.push(bubble('new native turn',thread,nativeInput));
    page.stopped=false;
    return;
   }
   const {DatabaseSync}=require('node:sqlite');
   const db=new DatabaseSync(c.summariesDb);
   db.prepare('UPDATE conversation_summaries SET status = ?, last_modified_time = ?, not_fully_idle = 0 WHERE conversation_id = ?')
    .run('CASCADE_RUN_STATUS_IDLE','after-stop',thread);
   db.close();
  }};
  // Keep another running chat's Stop visible even on an idle project home.
  const sidebarStop={getBoundingClientRect:visible,closest:()=>sidebar,click(){throw Error('must never stop a sidebar conversation');}};
  const link=route=>({getAttribute:()=>route,click(){location.href=route;if(location.pathname==='/')page.users=[];}});
  const send={disabled:false,getBoundingClientRect:visible,click(){
   if(c.requireOrdinaryStopFence){
    const rows=JSON.parse(fs.readFileSync(path.join(root,'profile','sessions.json'),'utf8')).sessions;
    const thread=location.pathname.slice(3);
    const proof=rows.find(row=>row.antigravityConversationId===thread)?.antigravityPendingStopRun;
    if(proof?.thread!==thread||!proof.account||!proof.before||proof.input!=null)
     throw Error('ordinary stop scope not saved before native click');
   }
   if(c.requireDraftReceipt){
    const rows=JSON.parse(fs.readFileSync(path.join(root,'profile','sessions.json'),'utf8')).sessions;
    const draft=rows.find(row=>row.id==='antigravity-draft-fixture');
    const dispatch=/^Dispatch: (.+)$/m.exec(input.innerText)?.[1];
    const receipt=Object.values(draft?.antigravityDeliveries||{}).find(row=>row.workflow_dispatch===dispatch);
    if(!draft?.antigravityDraft || draft.antigravityConversationId || receipt?.status!=='sending' ||
       receipt.attempt.thread!==null || !receipt.attempt.token || !receipt.attempt.account ||
       receipt.attempt.project!=='project' || receipt.attempt.page?.id!==id ||
       !receipt.attempt.page?.origin || !receipt.attempt.page.known_threads.includes(c.source))
      throw Error('draft delivery scope not saved before native click');
   }
   if(c.requireWorkflowFence){
    const rows=JSON.parse(fs.readFileSync(path.join(root,'profile','sessions.json'),'utf8')).sessions;
    const thread=location.pathname.slice(3);
    const turn=rows.find(row=>row.antigravityConversationId===thread)?.antigravityWorkflowTurn;
    const dispatch=/^Dispatch: (.+)$/m.exec(input.innerText)?.[1];
    if(!turn?.account || turn.dispatch!==dispatch || turn.thread!==thread || !turn.origin?.Desktop?.before ||
        !turn.stop_token || turn.origin.Desktop.input!=null)throw Error('original bound workflow turn not saved before native click');
    log({kind:'workflow-fence-before-click',page:id,dispatch});
   }
   const thread=location.pathname.slice(3)||c.created;
   const nativeInput=c.replacementOnSend||newNativeInput(thread,page.users);
   log({kind:'send',page:id,text:input.innerText,href,nativeInput});
   if(c.rejectQuota){page.quota=true;return;}
   page.body=input.innerText;input.innerText='';page.sent++;
   if(location.pathname==='/'){
    location.href='/c/'+c.created+(c.sectionless?'':'?section=project');
    if(c.summariesDb){
     const {DatabaseSync}=require('node:sqlite');
     const db=new DatabaseSync(c.summariesDb);
     db.prepare('INSERT INTO conversation_summaries VALUES (?, ?, ?, ?, ?, ?, ?)')
      .run(c.created,'Fixture',JSON.stringify([pathToFileURL(c.recordWorkspace||c.workspace).href]),
       c.deferRunStatus?'CASCADE_RUN_STATUS_IDLE':'RUNNING','now',c.deferRunStatus?0:1,c.recordProject||'project');
     db.close();
    }
   }
   if(c.tracked){
    const row=bubble(page.body,thread,c.omitSendInputIdentity?undefined:nativeInput);
    if(c.replaceDeliveryTail&&page.users.length){
     if(c.reuseDeliveryTail){
      Object.assign(page.users.at(-1),row);
     }else page.users[page.users.length-1]=row;
     log({kind:'send-replaced-tail',page:id,nativeInput,reused:!!c.reuseDeliveryTail});
    }else page.users.push(row);
    if(!c.deferLog)appendInput(c.home,thread,c.recordText||page.body,nativeInput,c.logIdentityFirst);
    if(c.concurrentSend){
     const concurrent=newNativeInput(thread,page.users);
     appendInput(c.home,thread,page.body,concurrent);
     page.users.push(bubble(page.body,thread,concurrent));
    }
    if(!c.deferRunStatus){
     const {DatabaseSync}=require('node:sqlite');
     const db=new DatabaseSync(c.summariesDb);
     db.prepare('UPDATE conversation_summaries SET status = ?, last_modified_time = ?, not_fully_idle = 1 WHERE conversation_id = ?')
      .run('CASCADE_RUN_STATUS_RUNNING','after-send',thread);
     db.close();
    }
   }
  }};
  const resetTime={seconds:Math.floor(Date.now()/1000)+86400};
  const fraction=c.remaining??1;
  const modelRow={label:'Fixture',value:'fixture',modelId:'gemini-fixture',quotaInfo:{remainingFraction:fraction,resetTime}};
  const cloudCodeService={async retrieveUserQuotaSummary(){return {response:{groups:[{displayName:'Gemini',buckets:[
   {bucketId:'gemini-weekly',window:'weekly',remaining:{case:'remainingFraction',value:fraction},resetTime},
  ]}]}};}};
  const model={__reactFiberFixture:{memoizedProps:{modelOptions:[modelRow],selectedModel:modelRow,
   userStatus:c.account ? {userId:c.account,email:c.account+'@example.invalid'} : undefined,setSelectedModel(){}},
   dependencies:{firstContext:{memoizedValue:{core:{cloudCodeService}}}}}};
  const composerStopSelector=c.modernStop?'button[data-testid="input-cancel-button"]':'button[aria-label="Stop execution"]';
  const view=page.view=Object.assign(prior?.view||{},{getBoundingClientRect:visible,querySelectorAll:s=>s==='[data-testid="user-message-content"]'?page.users:
   s===composerStopSelector&&page.busy()&&!c.sidebarOnly?[stop]:[]});
  const document=page.document=Object.assign(prior?.document||{},{activeElement:null,body:{get innerText(){return page.body;}},
   querySelector:s=>(c.workflow||c.account)&&s==='button[aria-label^="Select model"]'?model:s==='[data-testid="input-box-notification-card"]'&&page.quota?{innerText:'Insufficient AI Credits',getBoundingClientRect:visible}:s==='[data-testid="conversation-list-sidebar"]'?sidebar:s==='button[aria-label="Send message"]'?send:s===composerStopSelector&&page.busy()&&!c.sidebarOnly?stop:null,
   querySelectorAll:s=>s==='[contenteditable="true"]'?[input]:s==='[data-testid="conversation-view"]'&&location.pathname!=='/'?[view]:
    s==='button[aria-label="Stop execution"]'||s===composerStopSelector?[...(s==='button[aria-label="Stop execution"]'?[sidebarStop]:[]),...(s===composerStopSelector&&page.busy()&&!c.sidebarOnly?[stop]:[])]:s==='a[href]'?[link('/c/'+c.target),link('/?section=project')]:s==='[data-testid="conversation-view"] [data-testid="user-message-content"]'&&page.body?[{innerText:page.body}]:[]});
  const storage=tabStorage.get(id)??new Map();
  tabStorage.set(id,storage);
  page.lifecycle=prior?.lifecycle??new Map();
  page.context=prior?.context||vm.createContext({document,location,URL,crypto:webcrypto,
   window:{addEventListener:(type,listener)=>page.lifecycle.set(type,listener)},
   sessionStorage:{getItem:key=>storage.get(key)??null,setItem:(key,value)=>storage.set(key,value)}});
  page.context.location=location;
  return page;
 });return c;
}
const server=http.createServer((req,res)=>{
 const c=refresh();res.setHeader('Content-Type','application/json');
 // Change discovery order after navigation to catch callers that switch pages.
 const listed=pages.filter(p=>!(p.id==='target'&&c.targetHidden || p.id==='source'&&c.sourceHidden));
 const order=navigated?[...listed].reverse():listed;
 res.end(JSON.stringify(order.map(p=>({type:'page',id:p.id,url:p.location.href,webSocketDebuggerUrl:'ws://127.0.0.1:'+server.address().port+'/'+p.id}))));
});
const wss=new WebSocketServer({server});
wss.on('connection',(socket,request)=>socket.on('message',async bytes=>{
 refresh();const page=pages.find(p=>'/'+p.id===request.url),r=JSON.parse(bytes);let result={};
 try{
  if(r.method==='Runtime.evaluate'){
   const expression=r.params.expression;
   const method=/value:(?:await )?ui\.(\w+)\(/.exec(expression)?.[1];
   if(method && !expression.includes(source))throw Error('host embeds a different native UI helper');
   if(method==='observeDelivery'&&config().pauseBeforeWitness&&(!config().pauseOnlyFirst||page.sent===1)&&!fs.existsSync(root+'/resume-witness')){
    log({kind:'witness-paused',page:page.id});
    socket.send(JSON.stringify({id:r.id,result:{result:{type:'object',value:{ok:true,value:null}}}}));
    return;
   }
   if(method==='stopArmed'&&config().pauseBeforeStopClick&&!fs.existsSync(root+'/resume-stop')){
    pausedStops.set(page.id,{expression,context:page.context});
    log({kind:'stop-click-paused',page:page.id});
    return;
   }
   if(method==='sendTracked'&&config().pauseBeforeSendClick&&!page.pausedSend&&!fs.existsSync(root+'/resume-send')){
    page.pausedSend=expression;
    log({kind:'send-click-paused',page:page.id});
    return;
   }
   if(method==='status'&&page.id==='target'&&!page.clearedCrashedDraft&&fs.existsSync(root+'/clear-preclick-draft')){
    page.input.innerText='';
    page.clearedCrashedDraft=true;
   }
   if(method==='armStop'&&page.id==='source'&&!page.addedStopBubble&&fs.existsSync(root+'/new-stop-bubble')){
    const thread=page.location.pathname.slice(3);
    const nativeInput=newNativeInput(thread,page.users);
    page.users.push(bubble(page.users.at(-1).innerText,thread,nativeInput));
    page.addedStopBubble=true;
    log({kind:'new-stop-bubble',page:page.id,nativeInput});
   }
   if(method==='armStop'&&!page.addedStopBubble&&fs.existsSync(root+(page.id==='target'?'/replace-stop-bubble':'/replace-workflow-bubble'))){
    const thread=page.location.pathname.slice(3);
    const original=page.users.at(-1).nativeInput;
    const nativeInput=config().reloadReplacementKeepsPosition?
     {...original,trajectoryId:original.trajectoryId+'-replaced'}:newNativeInput(thread,page.users);
    page.users[page.users.length-1]=bubble(page.users.at(-1).innerText,thread,nativeInput);
    page.addedStopBubble=true;
    log({kind:'replacement-bubble',page:page.id,nativeInput});
   }
   if(method==='sendFailure'&&config().failureContextOnce&&!page.failureContextSeen){
    page.failureContextSeen=true;log({kind:'transient-failure-context',page:page.id});throw Error('context destroyed during native navigation');
   }
   log({kind:'evaluate',page:page.id,method:method||'editor',href:page.location.href});
   if(method==='captureStopTarget'&&page.id===config().slowStopPage){
    await new Promise(resolve=>setTimeout(resolve,650));
   }
   result={result:{type:'object',value:await vm.runInContext(expression,page.context)}};
   const retired=pausedStops.get(page.id);
   if(method==='armStop'&&retired&&(retired.context!==page.context||page.restoredFromCache)){
    const late=await vm.runInContext(retired.expression,retired.context);
    if(!late.ok||late.value!==false)throw Error('navigation did not revoke the earlier stop');
    if(config().cachePage!==page.id)pausedStops.delete(page.id);
    log({kind:page.restoredFromCache?'cached-stop-blocked':'late-stop-blocked',page:page.id});
   }
   if(method==='captureStopTarget'&&page.id===config().coldReplacement){
    const value=result.result.value.value;
    log({kind:'cold-projection-result',page:page.id,issued:typeof value==='string'||typeof value?.token==='string'});
   }
   if(method==='invalidateUnclickedDelivery'&&result.result.value.value===true&&page.pausedSend){
    const late=await vm.runInContext(page.pausedSend,page.context);
    if(!late.ok||late.value?.clicked!==false)throw Error('invalidated token still allowed its original click');
    delete page.pausedSend;
    log({kind:'late-send-blocked',page:page.id});
   }
  }else if(r.method==='Input.insertText'){
   log({kind:'insert',page:page.id,text:r.params.text});page.input.innerText+=r.params.text;
  }
  socket.send(JSON.stringify({id:r.id,result}));
 }catch(error){socket.send(JSON.stringify({id:r.id,result:{exceptionDetails:{text:error.message}}}));}
}));
server.listen(0,'127.0.0.1',()=>fs.writeFileSync(root+'/cdp-ready.json',JSON.stringify({port:server.address().port})));
