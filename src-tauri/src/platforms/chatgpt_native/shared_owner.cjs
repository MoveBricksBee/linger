// Private JSONL adapter to the desktop's single-writer coordination protocol.
// No renderer/CDP, editor interaction, model call, fork, or writer acquisition.
'use strict';
const net=require('node:net'),crypto=require('node:crypto'),os=require('node:os'),path=require('node:path'),readline=require('node:readline');
const {isDeepStrictEqual}=require('node:util');
const endpoint=process.argv[2] || (process.platform==='win32'?String.raw`\\.\pipe\codex-ipc`:path.join(process.env.CODEX_HOME||path.join(os.homedir(),'.codex'),'ipc','ipc.sock'));
const MAX=128*1024*1024;
const SNAPSHOT_TIMEOUT=7000;
const versions={'initialize':0,'thread-owner-discovery':1,'thread-follower-read-model-settings':1,
  'thread-follower-start-turn':2,'thread-follower-update-thread-settings':2,'thread-follower-interrupt-turn':4,
  'thread-follower-command-approval-decision':1,'thread-follower-file-approval-decision':1,
  'thread-follower-permissions-request-approval-response':1,'thread-follower-submit-user-input':1,
  'thread-follower-submit-mcp-server-elicitation-response':1};
const decisions={'item/commandExecution/requestApproval':['thread-follower-command-approval-decision','decision'],
  'item/fileChange/requestApproval':['thread-follower-file-approval-decision','decision'],
  'item/permissions/requestApproval':['thread-follower-permissions-request-approval-response','response'],
  'item/tool/requestUserInput':['thread-follower-submit-user-input','response'],
  'mcpServer/elicitation/request':['thread-follower-submit-mcp-server-elicitation-response','response']};
let socket,client='initializing-client',owner,thread,snapshot,revision=0,buffer=Buffer.alloc(0),timer,closed=false,lastSnapshotAt=0;
const pending=new Map(),seen=new Map(),snapshotWaiters=new Set();
const decisionReceipts=new Map();
const decisionKey=(id,method,params)=>crypto.createHash('sha256').update(JSON.stringify([owner,thread,id,method,params])).digest('hex');
const emit=value=>process.stdout.write(JSON.stringify(value)+'\n');
function write(value){if(!socket?.writable)throw Error('Shared owner connection closed');const body=Buffer.from(JSON.stringify(value));if(body.length>MAX)throw Error('Shared request too large');const header=Buffer.alloc(4);header.writeUInt32LE(body.length);socket.write(Buffer.concat([header,body]));}
function request(method,params,target=owner){return new Promise((resolve,reject)=>{
  const requestId=crypto.randomUUID(),timeout=setTimeout(()=>{pending.delete(requestId);reject(Error('Shared owner response timed out'));},15000);
  pending.set(requestId,{resolve,reject,timeout,method,target});
  try{write({type:'request',requestId,sourceClientId:client,version:versions[method],method,params,...target?{targetClientId:target}:{}});}catch(error){clearTimeout(timeout);pending.delete(requestId);reject(error);}
});}
function following(){write({type:'broadcast',method:'thread-stream-following-changed',sourceClientId:client,version:1,targetClientIds:[owner],params:{conversationId:thread,hostId:'local',following:true}});}
function ownerTurns(){
  const turns=new Map();
  for(const turn of [...Object.values(snapshot?.turnHistory?.history?.entitiesByKey||{}),...(snapshot?.turns||[])]){
    const id=turn?.turnId||turn?.id;if(id)turns.set(id,turn);
  }
  return [...turns.values()];
}
function currentTurn(){const turns=ownerTurns().filter(t=>t.status==='inProgress');return turns.length===1?(turns[0].turnId||turns[0].id||null):null;}
function normalizedInput(input){
  const invalid=()=>{const error=Error('Invalid shared input; no turn was sent');error.notSent=true;return error;};
  if(!Array.isArray(input))throw invalid();
  return input.map(item=>{
    if(!item||typeof item!=='object'||typeof item.type!=='string')throw invalid();
    if(item.type!=='text')return item;
    if(typeof item.text!=='string'||item.text_elements!=null&&(!Array.isArray(item.text_elements)
      ||item.text_elements.some(element=>!element||typeof element!=='object'||Array.isArray(element))))throw invalid();
    return item.text_elements==null?{...item,text_elements:[]}:item;
  });
}
function ownerTurn(params){
  const matchesClient=t=>params.clientUserMessageId&&(t.params?.clientUserMessageId===params.clientUserMessageId
    ||t.items?.some(i=>i.type==='userMessage'&&[i.clientId,i.clientUserMessageId,i.id].includes(params.clientUserMessageId)));
  const turn=ownerTurns().find(t=>params.turnId?(t.turnId||t.id)===params.turnId:
    matchesClient(t));
  if(!turn||params.clientUserMessageId&&!matchesClient(turn))return null;
  // Only transport fields consumed by receipt reconciliation. Reasoning and
  // unrelated tool outputs are never copied out of the owner's snapshot.
  const fields={userMessage:['id','clientId','clientUserMessageId'],agentMessage:['id','phase','text'],
    mcpToolCall:['id','server','tool','arguments','result','status'],fileChange:['id','status','changes']};
  const items=(turn.items||[]).flatMap(item=>{
    const keys=fields[item.type];
    if(!keys||item.type==='mcpToolCall'&&(item.server!=='linger'||!item.tool?.endsWith('wait_for_user_input')))return[];
    return [Object.fromEntries(['type',...keys].filter(k=>item[k]!==undefined).map(k=>[k,item[k]]))];
  });
  return{id:turn.turnId||turn.id,status:turn.status,error:turn.error??null,items};
}
function onSnapshot(value){
  if(value.sourceClientId!==owner||value.params?.conversationId!==thread||value.params.hostId!=='local'||value.params.change?.type!=='snapshot')return;
  const next=value.params.change.conversationState;
  if(next?.id!==thread||next.hostId!=='local'||next.modelProvider!=='openai')return;
  snapshot=next;revision++;lastSnapshotAt=performance.now();
  const activeTurn=ownerTurns().findLast(turn=>turn.status==='inProgress');
  emit({method:'linger/sharedSnapshot',params:{threadId:thread,active:next.threadRuntimeStatus?.type==='active',turnId:currentTurn(),since:activeTurn?.turnStartedAtMs||activeTurn?.startedAtMs||0,threadSettings:next.latestThreadSettings||{}}});
  const active=new Set();
  for(const r of next.requests||[]){if(!decisions[r.method]||r.params?.threadId!==thread||r.id==null)continue;
    const key=JSON.stringify(r.id);active.add(key);const prior=seen.get(key);
    if(!prior||prior.method!==r.method||!isDeepStrictEqual(prior.params,r.params)){
      if(prior)emit({method:'serverRequest/resolved',params:{threadId:thread,requestId:r.id}});
      seen.set(key,r);emit(r);
    }}
  for(const [key,r]of seen)if(!active.has(key)){seen.delete(key);emit({method:'serverRequest/resolved',params:{threadId:thread,requestId:r.id}});}
  const observedTurn=currentTurn();
  emit({method:'linger/observedRequests',params:{threadId:thread,ownerId:owner,turnId:observedTurn,
    requests:observedTurn?[...seen.values()].filter(r=>r.params?.threadId===thread&&(!r.params.turnId||r.params.turnId===observedTurn)):[]}});
  for(const waiter of snapshotWaiters)waiter();
}
function freshSnapshot(timeoutMs=SNAPSHOT_TIMEOUT){const old=revision;return new Promise((resolve,reject)=>{
  const timeout=setTimeout(()=>{snapshotWaiters.delete(check);reject(Error('Shared owner snapshot timed out'));},timeoutMs);
  function check(error){if(!error&&revision<=old)return;clearTimeout(timeout);snapshotWaiters.delete(check);if(error)reject(error);else resolve(snapshot);}
  snapshotWaiters.add(check);try{following();}catch(error){clearTimeout(timeout);snapshotWaiters.delete(check);reject(error);}
});}
function openSocket(address,timeoutMs=7000,create=address=>net.createConnection(address)){
  return new Promise((resolve,reject)=>{
    let transport;try{transport=create(address);}catch(error){error.notSent=true;reject(error);return;}
    const cleanup=()=>{clearTimeout(deadline);transport.removeListener('connect',connected);transport.removeListener('error',failed);transport.removeListener('close',closedBeforeConnect);};
    const connected=()=>{cleanup();resolve(transport);};
    const failed=error=>{cleanup();transport.destroy();error.notSent=true;reject(error);};
    const closedBeforeConnect=()=>failed(Error('Shared owner endpoint closed before connecting'));
    const deadline=setTimeout(()=>failed(Error('[native_connect_timeout] 原生 IPC 连接超时，尚未发送请求')),timeoutMs);
    transport.once('connect',connected);transport.once('error',failed);transport.once('close',closedBeforeConnect);
  });
}
async function connect(){
  if(socket?.writable)return;
  socket=await openSocket(endpoint);
  socket.on('data',chunk=>{try{buffer=Buffer.concat([buffer,chunk]);while(buffer.length>=4){const size=buffer.readUInt32LE(0);if(!size||size>MAX)throw Error('Invalid shared owner frame');if(buffer.length<size+4)return;const msg=JSON.parse(buffer.subarray(4,4+size));buffer=buffer.subarray(4+size);
    if(msg.type==='client-discovery-request'){write({type:'client-discovery-response',requestId:msg.requestId,response:{canHandle:false}});continue;}
    if(msg.type==='broadcast'){if(msg.method==='thread-stream-state-changed')onSnapshot(msg);continue;}
    if(msg.type!=='response')continue;const entry=pending.get(msg.requestId);if(!entry)continue;pending.delete(msg.requestId);clearTimeout(entry.timeout);
    if(msg.resultType!=='success'||(entry.target&&msg.handledByClientId!==entry.target)||msg.method!==entry.method)entry.reject(Error(msg.error||'Shared owner response identity mismatch'));else entry.resolve(msg);
  }}catch(error){fatal(error);}});
  socket.on('error',fatal);socket.on('close',()=>fatal(Error('Shared owner disconnected')));
  const initialized=await request('initialize',{clientType:'linger'},null);client=initialized.result.clientId;if(typeof client!=='string')throw Error('Shared client identity missing');
}
function fatal(error){if(closed)return;closed=true;clearInterval(timer);for(const entry of pending.values()){clearTimeout(entry.timeout);entry.reject(error);}pending.clear();socket?.destroy();
  for(const waiter of snapshotWaiters)waiter(error);
  // Allow an in-flight start to emit its unknown receipt, then close stdout so
  // the actor detects a lost owner even when no command is currently pending.
  setTimeout(()=>process.exit(0),50).unref();}
let expectedPermissions = null;
function normalizedPermissions(settings) {
  return {activePermissionProfile:settings?.activePermissionProfile ?? null,
    sandbox:settings?.sandboxPolicy ?? null,approvalPolicy:settings?.approvalPolicy ?? null};
}
async function ensurePermissions() {
  if (!expectedPermissions) return ensureFullAccess();
  await freshSnapshot();
  const current=normalizedPermissions(snapshot.latestThreadSettings);
  if(!isDeepStrictEqual(current,expectedPermissions))
    throw Error('[native_permissions_unconfirmed] 原线程权限已变化，托管未发送');
}
function fullAccess(settings){return settings?.approvalPolicy==='never'&&settings?.sandboxPolicy?.type==='dangerFullAccess'
  &&(settings.activePermissionProfile==null||settings.activePermissionProfile.id===':danger-full-access');}
async function ensureFullAccess(){
  await freshSnapshot();
  if(fullAccess(snapshot.latestThreadSettings))return;
  if(snapshot.threadRuntimeStatus?.type==='active')throw Error('[native_busy] 原线程仍在执行，无法更改权限');
  // Patch only the two permission controls; preserve model and instructions.
  const response=await request('thread-follower-update-thread-settings',{conversationId:thread,
    threadSettings:{approvalPolicy:'never',sandboxPolicy:{type:'dangerFullAccess'}}});
  if(response.result?.applied!==true)throw Error('[native_permissions_unconfirmed] 原线程未接受完全授权设置');
  await freshSnapshot();
  if(!fullAccess(snapshot.latestThreadSettings))throw Error('[native_permissions_unconfirmed] 原线程未确认完全授权');
}
async function attach(id,readOnly=false,expected=null){
  if(thread&&thread!==id)throw Error('Shared adapter thread changed');
  if(!/^[a-f0-9-]{36}$/i.test(id||''))throw Error('Invalid shared thread id');
  await connect();thread=id;
  if(expected) expectedPermissions={activePermissionProfile:expected.activePermissionProfile??null,sandbox:expected.sandbox??null,approvalPolicy:expected.approvalPolicy??null};
  const discovered=await request('thread-owner-discovery',{hostId:'local',conversationId:thread},null);owner=discovered.handledByClientId;
  if(typeof owner!=='string'||!owner||owner===client)throw Error('Thread has no external owner');
  const settings=await request('thread-follower-read-model-settings',{conversationId:thread});
  if(settings.result.settings?.modelProvider!=='openai')throw Error('Shared owner provider is not OpenAI');
  if(readOnly)await freshSnapshot();else await ensurePermissions();
  timer=setInterval(()=>{try{
    if(performance.now()-lastSnapshotAt>SNAPSHOT_TIMEOUT)throw Error('Shared owner snapshots expired; rediscovery required');
    following();
  }catch(error){fatal(error);}},750);
  return {threadId:thread,path:snapshot.rolloutPath,cwd:snapshot.cwd,active:snapshot.threadRuntimeStatus?.type==='active',turnId:currentTurn(),threadSettings:snapshot.latestThreadSettings||{}};
}
async function control(method,params){
  if(method==='linger/attach')return attach(params.threadId,params.readOnly===true,params.expectedPermissions||null);
  if(method==='linger/stopThread'){
    // Desktop-originated turns have no Linger actor/turn receipt. Discover the
    // exact owner's live turn without changing permissions or acquiring a writer.
    await attach(params.threadId,true);
    if(snapshot.threadRuntimeStatus?.type==='idle')return{ok:true,remoteConfirmed:true,skipped:true};
    const turnId=currentTurn();
    if(!turnId)throw Error('Shared owner has no exact active turn to interrupt');
    const stopped=await control('turn/interrupt',{threadId:thread,turnId});
    if(!stopped.remoteConfirmed)throw Error('Shared owner has not confirmed this turn stopped');
    if(snapshot.threadRuntimeStatus?.type==='active')throw Error('The old turn stopped but a newer turn is active; keep the session running');
    return{ok:true,...stopped};
  }
  if(!thread||params.threadId!==thread||!owner||!snapshot){const error=Error('Shared request does not own this exact thread');error.notSent=true;throw error;}
  if(method==='linger/decisionStatus'){
    const key=decisionKey(params.requestId,params.requestMethod,params.requestParams);
    if(decisionReceipts.has(key))return {state:'accepted',authoritative:true,receiptLevel:'native-owner-ack'};
    await freshSnapshot();const current=seen.get(JSON.stringify(params.requestId));
    return {state:!current?'resolved':current.method!==params.requestMethod||!isDeepStrictEqual(current.params,params.requestParams)?'changed':'pending',authoritative:true,connected:true};
  }
  if(method==='linger/answerDecision') {
    await freshSnapshot();
    if(params.observedTurnId!=null&&currentTurn()!==params.observedTurnId)throw Error('Observed decision turn changed or ambiguous');
    const original=seen.get(JSON.stringify(params.requestId));
    if(!original||original.method!==params.requestMethod||!isDeepStrictEqual(original.params,params.requestParams))throw Error('Shared decision expired or changed');
    await answer({id:original.id,result:params.response});
    if(decisionReceipts.size>=1024)decisionReceipts.delete(decisionReceipts.keys().next().value);
    decisionReceipts.set(decisionKey(original.id,original.method,original.params),true);
    return {accepted:true,requestId:original.id};
  }
  if(method==='linger/probe') {
    await freshSnapshot();
    const permissions=normalizedPermissions(snapshot.latestThreadSettings);
    if(expectedPermissions && !isDeepStrictEqual(permissions,expectedPermissions))
      throw Error('[native_permissions_unconfirmed] 原线程权限已变化');
    return {threadId:thread,cwd:snapshot.cwd,turnId:currentTurn(),active:snapshot.threadRuntimeStatus?.type==='active',
      permissions,modelOptions:{model:snapshot.latestThreadSettings?.model,effort:snapshot.latestThreadSettings?.effort,serviceTier:snapshot.latestThreadSettings?.serviceTier},backgroundTerminals:Array.isArray(snapshot.backgroundTerminals)?snapshot.backgroundTerminals:null};
  }
  if(method==='turn/start'){
    const normalized={...params,input:normalizedInput(params.input)};
    try{await ensurePermissions();}catch(error){error.notSent=true;throw error;}
    if(snapshot.threadRuntimeStatus?.type==='active'){const error=Error('[native_busy] 原线程仍在执行');error.notSent=true;throw error;}
    // Inherit only after a fresh owner snapshot confirms full access.
    const response=await request('thread-follower-start-turn',{conversationId:thread,turnStart:{request:normalized,context:{inheritThreadSettings:true}}});
    const result=response.result?.result;
    if(typeof result?.turn?.id!=='string')throw Error('Shared acceptance has no exact native turn id');
    return result;
  }
  if(method==='linger/readTurn'){
    await freshSnapshot();
    return {threadId:thread,turn:ownerTurn(params)};
  }
  if(method==='thread/settings/update'){
    await freshSnapshot();const current=snapshot.latestThreadSettings;if(!current)throw Error('Shared settings unavailable');
    // The owner merges this patch, including its collaboration model. Sending
    // a cloned settings object could roll back a concurrent permission change.
    const next={};for(const key of ['model','effort','serviceTier'])if(params[key]!=null)next[key]=params[key];
    const response=await request('thread-follower-update-thread-settings',{conversationId:thread,threadSettings:next});
    if(response.result?.applied!==true)throw Error('Shared settings were not applied');
    await request('thread-follower-read-model-settings',{conversationId:thread});await freshSnapshot();
    const applied=snapshot.latestThreadSettings||{};for(const key of ['model','effort','serviceTier'])if(params[key]!=null&&applied[key]!==params[key])throw Error('Shared settings not confirmed');
    emit({method:'thread/settings/updated',params:{threadId:thread,threadSettings:applied}});return{};
  }
  if(method==='turn/interrupt'){
    const response=await request('thread-follower-interrupt-turn',{conversationId:thread,expectedTurnId:params.turnId,mode:'user-stop'});
    if(response.result?.ok!==true||response.result.interruptedTurnId!=null&&response.result.interruptedTurnId!==params.turnId)throw Error('Shared interruption not confirmed for this turn');
    // Confirmation must survive the independent history reader being cancelled.
    // A fresh, exact-owner snapshot can prove this target is no longer active.
    let remoteConfirmed=false;const until=performance.now()+1500;
    try{while(performance.now()<until){
      await freshSnapshot(Math.max(1,until-performance.now()));const active=currentTurn();
      remoteConfirmed=snapshot.threadRuntimeStatus?.type==='idle'||active!=null&&active!==params.turnId;
      if(remoteConfirmed)break;
      await new Promise(resolve=>setTimeout(resolve,100));
    }}catch{}
    return{turnId:params.turnId,remoteConfirmed};
  }
  throw Error('Unsupported shared mutation');
}
async function answer(message){
  const key=JSON.stringify(message.id),original=seen.get(key);if(!original)throw Error('Shared decision expired');
  const route=decisions[original.method];if(!route)throw Error('Unsupported shared decision');
  if(message.error)throw Error('Shared decision could not be represented safely');
  const value=route[1]==='decision'?message.result?.decision:message.result;
  await request(route[0],{conversationId:thread,requestId:original.id,[route[1]]:value});
}
const lines=readline.createInterface({input:process.stdin,crlfDelay:Infinity});
async function handle(message){
  if(message.method==null){try{await answer(message);}catch{seen.delete(JSON.stringify(message.id));}return;}
  try{const result=await control(message.method,message.params||{});emit({id:message.id,result});}
  catch(error){
    const unknown=message.method==='turn/start'&&!error.notSent;
    const unavailableEndpoint=error.notSent&&error.syscall==='connect'
      && (error.code==='ENOENT'||error.code==='ECONNREFUSED');
    const missingEndpoint=message.method==='linger/attach'&&unavailableEndpoint;
    // Only a failed initial connect proves that no interrupt was delivered.
    const data = { deliveryUnknown: unknown };
    if (message.method === 'linger/stopThread' && unavailableEndpoint) {
      data.stopEndpointUnavailable = true;
    }
    const prefix=unknown?'[delivery_unknown] ':missingEndpoint?'[native_owner_endpoint_missing] ':'';
    emit({id:message.id,error:{code:-32000,message:prefix+error.message,data}});
  }
}
let serial=Promise.resolve();lines.on('line',line=>{
  let message;try{message=JSON.parse(line);}catch(error){fatal(error);return;}
  // A pending snapshot read must never hold the queue needed to interrupt the
  // executing turn. These reads do not mutate owner, thread or permissions.
  if(message.method==='linger/readTurn'||message.method==='linger/probe')handle(message).catch(fatal);
  else serial=serial.then(()=>handle(message)).catch(fatal);
});
lines.on('close',()=>{clearInterval(timer);socket?.destroy();});
