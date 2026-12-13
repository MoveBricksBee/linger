// Exercise the real IPC adapter against isolated owners; no model or production socket.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),os=require('node:os'),path=require('node:path');
const net=require('node:net'),{spawn}=require('node:child_process');
const source=fs.readFileSync(path.join(__dirname,'../src-tauri/src/platforms/chatgpt_native/shared_owner.cjs'),'utf8');
const thread='11111111-1111-4111-8111-111111111111';
const binary=process.argv[2]&&path.resolve(process.argv[2]);
async function check(mode){
  const root=fs.mkdtempSync(path.join(os.tmpdir(),'linger-stop-'));
  fs.mkdirSync(path.join(root,'ipc'));
  const endpoint=process.platform==='win32'?String.raw`\\.\pipe\linger-stop-${process.pid}-${mode}`:path.join(root,'ipc/ipc.sock');
  const requests=[],sockets=new Set();let active=mode!=='idle',turn='exact-turn',interrupted=false;
  const server=net.createServer(socket=>{
    sockets.add(socket);socket.on('close',()=>sockets.delete(socket));socket.on('error',()=>{});
    const send=value=>{const body=Buffer.from(JSON.stringify(value)),header=Buffer.alloc(4);header.writeUInt32LE(body.length);socket.write(Buffer.concat([header,body]));};
    let buffer=Buffer.alloc(0);
    socket.on('data',chunk=>{
      buffer=Buffer.concat([buffer,chunk]);
      while(buffer.length>=4){const size=buffer.readUInt32LE();if(buffer.length<size+4)return;
        const r=JSON.parse(buffer.subarray(4,size+4));buffer=buffer.subarray(size+4);
        if(r.type==='broadcast'){
          assert.equal(r.params.conversationId,thread);
          send({type:'broadcast',method:'thread-stream-state-changed',sourceClientId:mode==='wrong-owner'?'other':'owner',params:{conversationId:thread,hostId:'local',change:{type:'snapshot',conversationState:{id:thread,hostId:'local',modelProvider:'openai',threadRuntimeStatus:{type:active?'active':'idle'},latestThreadSettings:{approvalPolicy:'on-request',sandboxPolicy:{type:'workspaceWrite'}},turns:mode==='missing-turn'?[]:[{turnId:turn,status:active?'inProgress':'interrupted'}],requests:mode==='waiting'&&active?[{id:'mcp-wait',method:'item/tool/requestUserInput',params:{threadId:thread}}]:[]}}}});
          continue;
        }
        requests.push(r);let result={};
        if(r.method==='initialize')result={clientId:'follower'};
        else if(r.method==='thread-owner-discovery'){assert.equal(r.params.conversationId,thread);}
        else if(r.method==='thread-follower-read-model-settings')result={settings:{modelProvider:'openai'}};
        else if(r.method==='thread-follower-interrupt-turn'){
          assert.equal(r.targetClientId,'owner');assert.equal(r.params.conversationId,thread);
          assert.equal(r.params.expectedTurnId,'exact-turn');assert.equal(r.params.mode,'user-stop');
          interrupted=true;
          if(!['rejected','wrong-turn','unconfirmed'].includes(mode)){active=mode==='newer-turn';if(active)turn='newer-turn';}
          result={ok:mode!=='rejected',interruptedTurnId:mode==='wrong-turn'?'other-turn':'exact-turn'};
        }else assert.fail('Unexpected mutation: '+r.method);
        send({type:'response',requestId:r.requestId,method:r.method,resultType:'success',handledByClientId:r.method==='initialize'?'router':'owner',result});
      }
    });
  });
  const fallback = mode.startsWith('renderer-');
  let renderer, child;
  // -e arguments differ from script-file arguments; pad argv[1] so argv[2]
  // is the explicitly isolated socket used by the production adapter.
  try{
    if (!fallback) {
      await new Promise((resolve,reject)=>server.once('error',reject).listen(endpoint,resolve));
    } else if (mode !== 'renderer-missing-phone' && process.platform !== 'win32') {
      // Leave a real, unserved Unix socket at the configured path (ECONNREFUSED).
      const original=path.join(root,'ipc','original.sock');
      await new Promise((resolve,reject)=>server.once('error',reject).listen(original,resolve));
      fs.linkSync(original,endpoint);
      await new Promise(resolve=>server.close(resolve));
    }
    if(binary){
      assert.equal(process.platform,'darwin','Native route fixture currently targets macOS');
      renderer=await require('./fixtures/chatgpt-stop-renderer.cjs')(mode,thread,root);
      const profile=path.join(root,'profile'),bundle=path.join(root,'Fixture.app/Contents');
      fs.mkdirSync(profile);fs.mkdirSync(path.join(bundle,'MacOS'),{recursive:true});fs.mkdirSync(path.join(bundle,'Resources/cua_node/bin'),{recursive:true});
      const desktop=path.join(bundle,'MacOS/ChatGPT');fs.writeFileSync(desktop,'fixture');fs.symlinkSync(process.execPath,path.join(bundle,'Resources/cua_node/bin/node'));
      const sid='chatgpt-'+thread,other='chatgpt-22222222-2222-4222-8222-222222222222',token=require('node:crypto').randomBytes(24).toString('hex');
      const write=(name,value)=>fs.writeFileSync(path.join(profile,name),JSON.stringify(value));
      write('control.json',{token});write('sessions.json',{sessions:[sid,other].map(id=>({id,title:'Stop regression',workspace:root,platform:'chatgpt',chatgptThreadId:id.slice(8),messages:[]})),activeSessionId:sid});
      write('waits.json',{waits:[sid,other].map(sessionId=>({sessionId,requestId:'wait-'+sessionId,message:'Fixture wait',latest:true,enqueuedAt:Date.now()}))});
      const env={...process.env,CODEX_HOME:root,LINGER_CHATGPT_EXE:desktop,LINGER_TEST_RESUME_TOKEN:token,LINGER_CHATGPT_NO_RELAUNCH:'1',
        LINGER_CHATGPT_CDP_PORT:String(renderer.port)};
      for(const key of Object.keys(env))if(key!=='CODEX_HOME'&&/^(CODEX_|_CODEX_|OPENAI_|CHATGPT_|MCP_)/.test(key))delete env[key];
      child=spawn(binary,['--workflow-host',profile],{env,windowsHide:true,stdio:['ignore','ignore','pipe']});let errors='';child.stderr.on('data',data=>errors+=data);
      let ready;const deadline=Date.now()+15000;
      while(Date.now()<deadline){try{ready=JSON.parse(fs.readFileSync(path.join(profile,'control.json')));if(ready.pid===child.pid)break;}catch{}await new Promise(resolve=>setTimeout(resolve,50));}
      assert.equal(ready?.pid,child.pid,'Private host did not start: '+errors);
      const origin='http://127.0.0.1:'+ready.port;
      const api=async(op,body)=>{const response=await fetch(origin+op,{method:body?'POST':'GET',headers:{Authorization:'Bearer '+ready.token,'Content-Type':'application/json'},body:body&&JSON.stringify(body),signal:AbortSignal.timeout(12000)});return{status:response.status,value:await response.json()};};
      const before=await api('/chatgpt/state');assert.equal(before.value.waitSnapshot.sessionRuntimeStatuses[sid]?.status,'waitingUser');
      let response;
      if(mode==='phone'||mode.endsWith('-phone')||mode.startsWith('renderer-unloaded-')){
        const r=await fetch('http://127.0.0.1:'+ready.mobilePort+'/api/stop?k='+encodeURIComponent(ready.token),{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({sessionId:sid}),signal:AbortSignal.timeout(12000)});response={status:r.status,value:await r.json()};
      }else response=await api('/chatgpt',{op:'stop',sessionId:sid});
      const after=await api('/chatgpt/state');
      if(['waiting','phone','renderer-refused','renderer-missing-phone','renderer-idle','renderer-unloaded-completed',
          'renderer-modern','renderer-modern-phone'].includes(mode)){
        assert.equal(response.status,200,JSON.stringify(response));assert.equal(response.value.remoteConfirmed,true);
        assert.equal(after.value.waitSnapshot.sessionRuntimeStatuses[sid]?.status||'offline','offline');assert.equal(interrupted,!fallback);
      }else{assert.ok(response.status>=400,JSON.stringify(response));assert.equal(after.value.waitSnapshot.sessionRuntimeStatuses[sid]?.status,'waitingUser');}
      if(mode==='renderer-unloaded-completed')assert.equal(response.value.stopOutcome,'ended');
      const interrupts=renderer.requests.filter(r=>r.method==='turn/interrupt');
      assert.deepEqual(interrupts.map(r=>r.params.turnId),
        ['renderer-refused','renderer-missing-phone','renderer-newer','renderer-unconfirmed','renderer-rejected',
          'renderer-modern','renderer-modern-phone','renderer-modern-rejected'].includes(mode)?['exact-turn']:[]);
      if(mode.startsWith('renderer-modern'))assert.equal(renderer.legacyRequests.length,0,'Do not resend through legacy IPC');
      if(!fallback)assert.equal(renderer.requests.length,0,'An owner rejection or uncertain ACK must not retry through another transport');
      if(mode==='renderer-newer')assert.match(response.value.error,/新的回合/);
      if(mode==='renderer-no-client'){
        assert.match(response.value.error,/ChatGPT 桌面客户端/);
        assert.doesNotMatch(response.value.error,/ECONNREFUSED|ipc\.sock/);
      }
      assert.equal(after.value.waitSnapshot.sessionRuntimeStatuses[other]?.status,'waitingUser','Other session must retain its wait');
      await api('/shutdown',{});console.log('PASS: native '+mode);return;
    }
    child=spawn(process.execPath,['-e',source,'fixture',endpoint],{windowsHide:true});
    const result=await new Promise((resolve,reject)=>{
      let buffer='';const timer=setTimeout(()=>reject(Error('Fixture timed out: '+mode)),11000);
      child.on('error',reject);child.stdout.on('data',data=>{
        buffer+=data;let at;
        while((at=buffer.indexOf('\n'))>=0){const value=JSON.parse(buffer.slice(0,at));buffer=buffer.slice(at+1);if(value.id===1){clearTimeout(timer);resolve(value);}}
      });
      child.stdin.write(JSON.stringify({id:1,method:'linger/stopThread',params:{threadId:thread}})+'\n');
    });
    if(fallback){
      assert.equal(result.error?.data?.stopEndpointUnavailable,true,JSON.stringify(result));
    }else if(['active','waiting','idle'].includes(mode)){
      assert.equal(result.result?.ok,true,JSON.stringify(result));assert.equal(result.result.remoteConfirmed,true);
      assert.equal(interrupted,mode!=='idle');
    }else{assert.ok(result.error,JSON.stringify(result));assert.notEqual(result.error.data?.stopEndpointUnavailable,true);
      if(['wrong-owner','missing-turn'].includes(mode))assert.equal(interrupted,false);}
    if(mode==='newer-turn'){assert.equal(turn,'newer-turn');assert.equal(active,true);assert.equal(requests.filter(r=>r.method==='thread-follower-interrupt-turn').length,1);}
    assert.ok(requests.every(r=>['initialize','thread-owner-discovery','thread-follower-read-model-settings','thread-follower-interrupt-turn'].includes(r.method)));
    console.log('PASS: '+mode);
  }finally{
    if(child){child.kill();await new Promise(resolve=>child.exitCode!==null||child.signalCode!==null?resolve():child.once('exit',resolve));}
    for(const socket of sockets)socket.destroy();if(server.listening)await new Promise(resolve=>server.close(resolve));
    if(renderer)await renderer.close();
    fs.rmSync(root,{recursive:true,force:true});
  }
}
(async()=>{
  const modes=binary
    ? ['waiting','phone','rejected','unconfirmed','renderer-refused','renderer-missing-phone','renderer-idle',
      'renderer-unloaded-completed','renderer-unloaded-in-progress','renderer-newer','renderer-unconfirmed',
      'renderer-rejected','renderer-wrong-thread','renderer-no-client',
      'renderer-modern','renderer-modern-phone','renderer-modern-rejected']
    : ['active','waiting','idle','missing-turn','rejected','wrong-turn','unconfirmed','newer-turn','wrong-owner',
      'renderer-refused','renderer-missing-phone'];
  for(const mode of modes)await check(mode);
})().catch(error=>{console.error(error);process.exitCode=1;});
