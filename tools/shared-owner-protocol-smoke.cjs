// Isolated single-writer IPC fixture. No CDP, model, or production pipe.
'use strict';
const assert=require('node:assert/strict'),net=require('node:net'),cp=require('node:child_process'),crypto=require('node:crypto'),path=require('node:path'),readline=require('node:readline');
const script=path.resolve(__dirname,'../src-tauri/src/platforms/chatgpt_native/shared_owner.cjs');
const pipe=process.platform==='win32'?String.raw`\\.\pipe\linger-shared-owner-test-${crypto.randomUUID()}`:path.join(require('node:os').tmpdir(),'linger-shared-owner-test-'+crypto.randomUUID());
const thread=crypto.randomUUID(),turn=crypto.randomUUID(),calls=[],sockets=new Set();
let permissionMode='accept';
let drop=false,settings={model:'fixture-model',effort:'high',serviceTier:'default',approvalPolicy:'on-request',sandboxPolicy:{type:'workspaceWrite',writableRoots:['fixture']},collaborationMode:{mode:'default',settings:{model:'fixture-model',reasoning_effort:'high',developer_instructions:'preserve'}}};
let state={id:thread,hostId:'local',modelProvider:'openai',cwd:'fixture',rolloutPath:'fixture.jsonl',threadRuntimeStatus:{type:'idle'},latestThreadSettings:settings,turns:[],requests:[]};
const send=(socket,value)=>{const b=Buffer.from(JSON.stringify(value)),h=Buffer.alloc(4);h.writeUInt32LE(b.length);socket.write(Buffer.concat([h,b]));};
const server=net.createServer(socket=>{sockets.add(socket);socket.on('close',()=>sockets.delete(socket));let buffer=Buffer.alloc(0);socket.on('data',chunk=>{buffer=Buffer.concat([buffer,chunk]);while(buffer.length>=4){const n=buffer.readUInt32LE();if(buffer.length<n+4)return;const r=JSON.parse(buffer.subarray(4,n+4));buffer=buffer.subarray(n+4);
 if(r.type==='broadcast'){if(r.method==='thread-stream-following-changed')send(socket,{type:'broadcast',method:'thread-stream-state-changed',sourceClientId:'owner',version:11,params:{conversationId:thread,hostId:'local',change:{type:'snapshot',revision:1,conversationState:state}}});continue;}
 calls.push(r);let result={},handled='owner';
 if(r.method==='initialize'){result={clientId:'follower'};handled='router';}
 else if(r.method==='thread-owner-discovery')result={supportsUntrustedAppInput:true};
 else if(r.method==='thread-follower-read-model-settings')result={settings:{model:settings.model,modelProvider:'openai',reasoningEffort:settings.effort}};
 else if(r.method==='thread-follower-update-thread-settings'){
  const patch=r.params.threadSettings;
  if('approvalPolicy'in patch){
   assert.deepEqual(patch,{approvalPolicy:'never',sandboxPolicy:{type:'dangerFullAccess'}});
   result={applied:permissionMode!=='deny'};
   if(permissionMode==='accept')settings={...settings,...patch};
   if(permissionMode==='policy-only')settings={...settings,approvalPolicy:'never'};
   if(permissionMode==='sandbox-only')settings={...settings,sandboxPolicy:{type:'dangerFullAccess'}};
   if(permissionMode==='profile-mismatch')settings={...settings,...patch,activePermissionProfile:{id:':workspace'}};
  }else{
   assert.deepEqual(Object.keys(patch).sort(),['effort','model','serviceTier']);settings={...settings,...patch};settings.collaborationMode.settings.model=settings.model;settings.collaborationMode.settings.reasoning_effort=settings.effort;result={applied:true};
  }
  state.latestThreadSettings=settings;
 }
 else if(r.method==='thread-follower-start-turn'){if(drop){socket.destroy();continue;}state.threadRuntimeStatus={type:'active'};state.turns=[{turnId:turn,status:'inProgress'}];result={result:{turn:{id:turn,status:'inProgress'}}};}
 else if(r.method==='thread-follower-interrupt-turn'){state.threadRuntimeStatus={type:'idle'};state.turns=[];result={ok:true,interruptedTurnId:turn};}
 else if(r.method.startsWith('thread-follower-')){state.requests=[];result={ok:true};}
 else throw Error('Unexpected IPC operation: '+r.method);
 send(socket,{type:'response',requestId:r.requestId,resultType:'success',method:r.method,handledByClientId:handled,result});
 }});});
function client(){const child=cp.spawn(process.execPath,[script,pipe],{stdio:['pipe','pipe','pipe'],windowsHide:true});const waiting=new Map(),events=[],listeners=new Set();let id=0;
 readline.createInterface({input:child.stdout}).on('line',line=>{const value=JSON.parse(line);if(value.method){events.push(value);for(const fn of listeners)fn(value);return;}const w=waiting.get(value.id);if(w){waiting.delete(value.id);clearTimeout(w.timeout);w.resolve(value);}});
 child.stderr.resume();
 return {child,events,call(method,params){return new Promise((resolve,reject)=>{const next=++id,timeout=setTimeout(()=>reject(Error(method+' timeout')),20000);waiting.set(next,{resolve,timeout});child.stdin.write(JSON.stringify({id:next,method,params})+'\n');});},event(method){const old=events.find(e=>e.method===method);if(old)return Promise.resolve(old);return new Promise((resolve,reject)=>{const timer=setTimeout(()=>reject(Error('event timeout: '+method)),5000);const fn=e=>{if(e.method===method){listeners.delete(fn);clearTimeout(timer);resolve(e);}};listeners.add(fn);});},answer(id,result){child.stdin.write(JSON.stringify({id,result})+'\n');}};
}
(async()=>{await new Promise(r=>server.listen(pipe,r));let c=client();try{
 permissionMode='deny';const deniedAttach=await c.call('linger/attach',{threadId:thread});assert.match(deniedAttach.error.message,/native_permissions_unconfirmed/);assert.equal(calls.filter(r=>r.method==='thread-follower-start-turn').length,0);
 permissionMode='accept';
 const attached=await c.call('linger/attach',{threadId:thread});assert.equal(attached.result.threadId,thread);
 const changed=await c.call('thread/settings/update',{threadId:thread,model:'fixture-next',effort:'low',serviceTier:'priority'});assert.deepEqual(changed.result,{});
 assert.equal(settings.model,'fixture-next');assert.equal(settings.effort,'low');assert.equal(settings.approvalPolicy,'never');assert.deepEqual(settings.sandboxPolicy,{type:'dangerFullAccess'});assert.equal(settings.collaborationMode.settings.developer_instructions,'preserve');
 const image={type:'image',url:'data:image/png;base64,cGl4ZWxz'},input=[{type:'text',text:'fixture'},image];
 const accepted=await c.call('turn/start',{threadId:thread,clientUserMessageId:'stable-client',input});assert.equal(accepted.result.turn.id,turn);
 const busy=await c.call('turn/start',{threadId:thread,clientUserMessageId:'must-not-dispatch',input});assert.equal(busy.error.data.deliveryUnknown,false);assert.match(busy.error.message,/native_busy/);
 const mismatch=await c.call('turn/start',{threadId:crypto.randomUUID(),input});assert.equal(mismatch.error.data.deliveryUnknown,false);assert.equal(calls.filter(r=>r.method==='thread-follower-start-turn').length,1);
 const start=calls.find(r=>r.method==='thread-follower-start-turn');assert.equal(start.version,2);assert.equal(start.targetClientId,'owner');assert.deepEqual(start.params.turnStart.request.input,[{type:'text',text:'fixture',text_elements:[]},image]);assert.equal(input[0].text_elements,undefined,'normalizing desktop text input must preserve the caller payload');assert.equal(start.params.turnStart.request.clientUserMessageId,'stable-client');assert.equal(start.params.turnStart.context.inheritThreadSettings,true);
 state.requests=[{id:77,method:'item/commandExecution/requestApproval',params:{threadId:thread,turnId:turn,command:'fixture only',availableDecisions:['accept','decline']}}];
 await c.event('item/commandExecution/requestApproval');assert.equal(calls.filter(r=>r.method==='thread-follower-command-approval-decision').length,0,'never approve automatically');c.answer(77,{decision:'decline'});
 await new Promise(r=>setTimeout(r,100));assert.equal(calls.find(r=>r.method==='thread-follower-command-approval-decision').params.decision,'decline');
 const stopped=await c.call('turn/interrupt',{threadId:thread,turnId:turn});assert.equal(stopped.result.remoteConfirmed,true);assert.equal(stopped.result.turnId,turn);assert.equal(calls.find(r=>r.method==='thread-follower-interrupt-turn').params.expectedTurnId,turn);
 settings={...settings,approvalPolicy:'on-request',sandboxPolicy:{type:'workspaceWrite'}};state.latestThreadSettings=settings;state.threadRuntimeStatus={type:'active'};
 const writes=calls.filter(r=>r.method==='thread-follower-update-thread-settings').length;
 const activeRestricted=await c.call('turn/start',{threadId:thread,input});assert.equal(activeRestricted.error.data.deliveryUnknown,false);assert.match(activeRestricted.error.message,/native_busy/);
 assert.equal(calls.filter(r=>r.method==='thread-follower-update-thread-settings').length,writes,'do not change permissions on a running foreign turn');state.threadRuntimeStatus={type:'idle'};
 for(const mode of ['deny','ignore','policy-only','sandbox-only','profile-mismatch']){
  permissionMode=mode;settings={...settings,approvalPolicy:'on-request',sandboxPolicy:{type:'workspaceWrite'}};delete settings.activePermissionProfile;state.latestThreadSettings=settings;
  const rejected=await c.call('turn/start',{threadId:thread,clientUserMessageId:'blocked-'+mode,input});
  assert.equal(rejected.error.data.deliveryUnknown,false,mode);assert.match(rejected.error.message,/native_permissions_unconfirmed/,mode);
  assert.equal(calls.filter(r=>r.method==='thread-follower-start-turn').length,1,'no dispatch when '+mode);
 }
 permissionMode='accept';settings={...settings,approvalPolicy:'never',sandboxPolicy:{type:'dangerFullAccess'}};delete settings.activePermissionProfile;state.latestThreadSettings=settings;
 c.child.stdin.end();await new Promise(r=>c.child.once('exit',r));
 c=client();
 settings={...settings,activePermissionProfile:{id:':danger-full-access',extends:null}};
 state.latestThreadSettings=settings;
 const saved={activePermissionProfile:{extends:null,id:':danger-full-access'},sandbox:{type:'dangerFullAccess'},approvalPolicy:'never'};
 const writesBeforeAttach=calls.filter(r=>r.method==='thread-follower-update-thread-settings').length;
 assert.equal((await c.call('linger/attach',{threadId:thread,expectedPermissions:saved})).result.threadId,thread);
 assert.deepEqual((await c.call('linger/probe',{threadId:thread})).result.permissions,saved);
 assert.equal(calls.filter(r=>r.method==='thread-follower-update-thread-settings').length,writesBeforeAttach);
 state.latestThreadSettings={...settings,activePermissionProfile:{id:':workspace',extends:null}};
 const changedProfile=await c.call('turn/start',{threadId:thread,input});
 assert.match(changedProfile.error.message,/native_permissions_unconfirmed/);
 assert.equal(changedProfile.error.data.deliveryUnknown,false);
 assert.equal(calls.filter(r=>r.method==='thread-follower-start-turn').length,1);
 state.latestThreadSettings=settings;
 c.child.stdin.end();await new Promise(r=>c.child.once('exit',r));
 c=client();await c.call('linger/attach',{threadId:thread});drop=true;
 const unknown=await c.call('turn/start',{threadId:thread,clientUserMessageId:'uncertain-client',input});assert.equal(unknown.error.data.deliveryUnknown,true);assert.match(unknown.error.message,/delivery_unknown/);
 assert.equal(calls.filter(r=>r.method==='thread-follower-start-turn').length,2,'one dispatch per separate test intent; no retry after disconnect');
 console.log(JSON.stringify({passed:true,checks:['exact owner','full access confirmed on attach','model and instruction preservation','permission rejection and downgrade block dispatch','text and image forwarding','manual approval routing','exact-turn stop','disconnect retains unknown'],cdpConnections:0,modelCalls:0}));
 }finally{c.child.kill();for(const s of sockets)s.destroy();await new Promise(r=>server.close(r));}})().catch(e=>{console.error(e);process.exitCode=1;});
