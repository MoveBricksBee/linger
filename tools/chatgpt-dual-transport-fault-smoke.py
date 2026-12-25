"""Zero-model protocol faults through the real private debug host/native owner.

Every fake SDK is an owned Node JSONL process in a fresh fixture workspace.
The test never connects a production bridge, calls a model, or executes an
approval's command. Requires a newly built debug Linger with the test hook.
"""
import argparse
import base64
from contextlib import closing
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import plistlib
import shutil
import sqlite3
import struct
import subprocess
import sys
import threading
import queue
import time
import traceback
import uuid
import zlib


RESTART_CASE = 'client restart retains running turns, private MCP waits and approvals'


FAKE_SDK = r'''"use strict";
const fs=require("fs"),path=require("path"),readline=require("readline"),crypto=require("crypto");
const cwd=process.cwd(),config=JSON.parse(fs.readFileSync(path.join(cwd,"case.json"),"utf8"));
const quotaSwitch=config.mode==="quota-account-switch";
const quotaError={message:"fixture usage limit",codexErrorInfo:"usageLimitExceeded"};
const account=quotaSwitch?fs.readFileSync(path.join(cwd,"account.txt"),"utf8"):null;
const binding=process.env.LINGER_BIND_ID||"missing";
const statePath=path.join(cwd,"state-"+binding.replace(/[^a-z0-9_-]/gi,"_")+".json");
let state=fs.existsSync(statePath)?JSON.parse(fs.readFileSync(statePath,"utf8")):{thread:crypto.randomUUID(),starts:0,turns:[]};
state.starts++;const save=()=>fs.writeFileSync(statePath,JSON.stringify(state));save();
const log=v=>fs.appendFileSync(path.join(cwd,"sdk.jsonl"),JSON.stringify({pid:process.pid,binding,...v})+"\n");
const emit=v=>process.stdout.write(JSON.stringify(v)+"\n");
const event=(method,params)=>emit({method,params:{threadId:state.thread,...params}});
const reply=(request,result)=>emit({id:request.id,result});
let active=null,pending=null,releaseTimer=null,mcp=null;
const overrides=process.argv.filter(x=>x.startsWith("mcp_servers.linger.env.LINGER_BIND_ID="));
log({event:"startup",start:state.starts,bindingMatchesOverride:overrides.some(x=>x.endsWith(JSON.stringify(binding))),engine:process.env.LINGER_CLIENT_ENGINE,
 inheritedTaskEnvironmentNames:Object.keys(process.env).filter(k=>(/^(CODEX_|OPENAI_|CHATGPT_)/i.test(k)&&k!=="CODEX_HOME")||k==="INTERNAL_ORIGINATOR_OVERRIDE")});
function mcpWait(turn){
  const options={};for(const arg of process.argv){const match=/^mcp_servers\.linger\.(command|args|env\.[^=]+)=(.*)$/.exec(arg);if(match)options[match[1]]=JSON.parse(match[2]);}
  const env={...process.env};for(const [key,value]of Object.entries(options))if(key.startsWith("env."))env[key.slice(4)]=value;
  let callId=9002;
  const wait=()=>mcp.stdin.write(JSON.stringify({jsonrpc:"2.0",id:callId,method:"tools/call",params:{name:"wait_for_user_input",arguments:{message:"fixture-mcp-wait:"+turn.text,sessionId:binding,followups:[]}}})+"\n");
  if(!mcp){
    mcp=require("child_process").spawn(options.command,options.args,{cwd,env,windowsHide:true,stdio:["pipe","pipe","ignore"]});
    log({event:"private-mcp-start",pid:mcp.pid,bindingMatches:env.LINGER_BIND_ID===binding});
    const output=readline.createInterface({input:mcp.stdout});
    output.on("line",line=>{try{
      const r=JSON.parse(line);if(r.id!==callId)return;
      const text=r.result?.structuredContent?.text||r.result?.content?.[0]?.text;
      if(text?.startsWith("__TIMEOUT_RENEW__")){log({event:"private-mcp-renew"});callId++;wait();return;}
      log({event:"private-mcp-reply",text,isError:r.result?.isError});finish(turn);
    }catch(e){log({event:"mcp-fixture-error",error:String(e)});}});
    mcp.on("error",e=>log({event:"mcp-fixture-error",error:String(e)}));
    mcp.stdin.write(JSON.stringify({jsonrpc:"2.0",id:9001,method:"initialize",params:{protocolVersion:"2024-11-05",capabilities:{},clientInfo:{name:"linger-fault-fixture",version:"1"}}})+"\n");
  }
  wait();
}
function finish(turn,status="completed",error){
  if(releaseTimer){clearInterval(releaseTimer);releaseTimer=null;}
  turn.status=status;if(error)turn.error=error;save();
  if(status==="completed"){
    const text="fixture-answer:"+turn.text;
    turn.items.push({type:"agentMessage",id:"assistant-"+turn.id,phase:"final_answer",text});save();
    event("item/started",{turnId:turn.id,item:{type:"agentMessage",id:"assistant-"+turn.id,phase:"final_answer",text:""}});
    event("item/agentMessage/delta",{turnId:turn.id,itemId:"assistant-"+turn.id,delta:text});
    event("item/completed",{turnId:turn.id,item:{type:"agentMessage",id:"assistant-"+turn.id,phase:"final_answer",text}});
  }
  event("turn/completed",{turn:{id:turn.id,status,error}});active=null;pending=null;
  log({event:"terminal",turnId:turn.id,status});
}
function threadResult(){
  const rollout=path.join(cwd,state.forkedFrom?"continuation-rollout.jsonl":"fake-rollout.jsonl");
  return {thread:{id:state.thread,cwd,path:rollout,status:{type:active?"active":"idle"},modelProvider:"openai",
    ephemeral:false,forkedFromId:state.forkedFrom},modelProvider:"openai",model:"fixture-model",
    reasoningEffort:"low",serviceTier:null,approvalPolicy:"never",sandbox:{type:"dangerFullAccess"}};
}
const rl=readline.createInterface({input:process.stdin,crlfDelay:Infinity});
rl.on("line",line=>{
  try{
    const r=JSON.parse(line),p=r.params||{};
    if(!r.method){log({event:"decision-response",id:r.id,result:r.result,error:r.error});if(pending&&r.id===pending.id)finish(pending.turn);return;}
    log({event:"request",method:r.method,id:r.id,keys:Object.keys(p)});
    if(config.mode==="quota-resume"){
      const flag=name=>fs.existsSync(path.join(cwd,name+".flag"));
      if(r.method==="account/rateLimits/read"){
        reply(r,{accountId:"fixture",rateLimits:{primary:{usedPercent:flag("funded")?10:100}}});return;
      }
      if(r.method==="thread/turns/list"&&flag("newer")){
        reply(r,{data:[{id:"another-turn",status:"completed"}],nextCursor:null});return;
      }
      if(r.method==="turn/start"&&flag("reject")){
        emit({id:r.id,error:{code:-32000,message:"fixture rejected before start"}});return;
      }
    }
    if(quotaSwitch){
      if(r.method==="account/read"){
        reply(r,{account:{type:"chatgpt"},requiresOpenaiAuth:true,
          ...(config.legacy&&state.starts===1?{}:{userId:account})});return;
      }
      if(r.method==="thread/start"){
        fs.writeFileSync(threadResult().thread.path,JSON.stringify({type:"session_meta",payload:{id:state.thread,creator_user_id:account}})+"\n");
      }
      if(r.method==="thread/resume"&&fs.existsSync(path.join(cwd,"desktop-writer.flag"))&&!state.forkedFrom){
        emit({id:r.id,error:{code:-32000,message:"thread "+p.threadId+" already has an active writer"}});return;
      }
      if(r.method==="thread/goal/get"){reply(r,{goal:null});return;}
      if(r.method==="mcpServerStatus/list"&&config.failFirstForkMcp&&state.forkedFrom&&!state.forkMcpReadFailed){
        state.forkMcpReadFailed=true;save();
        emit({id:r.id,error:{code:-32000,message:"fixture_fork_mcp_unavailable"}});return;
      }
      if(r.method==="thread/fork"){
        if(p.threadId!==state.thread||p.lastTurnId!==state.turns.at(-1)?.id||p.deferGoalContinuation!==true)
          throw Error("fork did not use the confirmed quota failure boundary");
        state.forkedFrom=state.thread;state.thread=crypto.randomUUID();save();
        log({event:"quota-fork",source:state.forkedFrom,thread:state.thread,account});
        reply(r,threadResult());return;
      }
    }
    switch(r.method){
      case "initialize":reply(r,{userAgent:"dual-transport-fake-sdk"});break;
      case "initialized":break;
      case "account/read":reply(r,{account:{type:"chatgpt"},requiresOpenaiAuth:true});break;
      case "project/list":reply(r,{data:[],nextCursor:null});break;
      case "thread/start":case "thread/resume":reply(r,threadResult());break;
      case "thread/read":reply(r,threadResult());break;
      case "thread/turns/list":
        if(config.mode==="unknown-alive")emit({id:r.id,error:{code:-32000,message:"fixture_history_unavailable"}});
        else reply(r,{data:[...state.turns].reverse(),nextCursor:null});break;
      case "mcpServerStatus/list":
        if(config.mode==="half-ready"&&state.starts===1)emit({id:r.id,error:{code:-32000,message:"fixture_mcp_not_ready"}});
        else reply(r,{data:[{name:"linger",tools:{wait_for_user_input:{name:"wait_for_user_input"}}}],nextCursor:null});
        if(config.mode==="stalled-stdin"){rl.pause();process.stdin.pause();log({event:"stdin-paused"});setInterval(()=>{},1000);}break;
      case "turn/start":{
        const text=(p.input||[]).filter(x=>x.type==="text").map(x=>x.text).join("\n");
        const turn={id:crypto.randomUUID(),status:"inProgress",text,items:[{type:"userMessage",id:p.clientUserMessageId,clientUserMessageId:p.clientUserMessageId,content:(p.input||[]).filter(x=>x.type==="text")}]};
        state.turns.push(turn);save();active=turn;
        log({event:"turn/start",turnId:turn.id,clientUserMessageId:p.clientUserMessageId,text,imageCount:(p.input||[]).filter(x=>x.type==="image").length,inputChars:JSON.stringify(p.input).length});
        if(config.mode==="unknown-alive"){
          log({event:"lost-ack-alive"});process.stdout.write("{fixture_invalid_json}\n");break;
        }
        if(config.mode==="late-ack"||config.mode==="late-ack-mcp"){
          log({event:"lost-ack-alive"});process.stdout.write("{fixture_invalid_json}\n");
          setTimeout(()=>{reply(r,{turn:{id:turn.id,status:"inProgress"}});if(config.mode==="late-ack-mcp")mcpWait(turn);else finish(turn);},250);break;
        }
        if((config.mode==="lost-recover"||config.mode==="lost-unknown")&&state.turns.length===1){
          if(config.mode==="lost-unknown")state.turns=[];
          else{turn.status="completed";turn.items.push({type:"agentMessage",id:"assistant-"+turn.id,phase:"final_answer",text:"fixture-answer:"+text});}
          save();log({event:"lost-ack-exit"});process.exit(17);break;
        }
        if(config.mode==="early"||config.mode==="large-echo"){
          event("turn/started",{turn:{id:turn.id,status:"inProgress"}});
          if(config.mode==="large-echo"){
            const frame={method:"item/started",params:{threadId:state.thread,turnId:turn.id,item:{type:"userMessage",id:p.clientUserMessageId,content:p.input}}};
            log({event:"echo",frameBytes:Buffer.byteLength(JSON.stringify(frame))+1});emit(frame);
          }
          finish(turn);reply(r,{turn:{id:turn.id,status:"completed"}});break;
        }
        reply(r,{turn:{id:turn.id,status:"inProgress"}});event("turn/started",{turn:{id:turn.id,status:"inProgress"}});
        if((quotaSwitch||config.mode==="quota-resume")&&state.turns.length===1){
          setTimeout(()=>finish(turn,"failed",quotaError),20);
        }else if(config.mode==="quota-resume"&&state.turns.length===2){
          // The quota can run out again between the live read and acceptance.
          turn.error=quotaError;
          event("error",{turnId:turn.id,willRetry:false,error:quotaError});
          finish(turn,"failed");
        }else if(config.mode==="hold"&&state.turns.length===1){
          releaseTimer=setInterval(()=>{if(fs.existsSync(path.join(cwd,"release.flag")))finish(turn);},40);
        }else if(config.mode==="late-mcp"){
          releaseTimer=setInterval(()=>{if(fs.existsSync(path.join(cwd,"release.flag"))){
            clearInterval(releaseTimer);releaseTimer=null;mcpWait(turn);
          }},40);
        }else if(config.mode==="mcp"){
          mcpWait(turn);
        }else if(config.mode==="approval"){
          pending={id:701,turn};emit({id:701,method:"item/commandExecution/requestApproval",params:{threadId:state.thread,turnId:turn.id,itemId:"fixture-command",command:"fixture_command_is_never_executed",cwd,availableDecisions:["accept","decline"]}});
        }else setTimeout(()=>finish(turn),20);
        break;
      }
      case "turn/interrupt":{
        log({event:"interrupt",threadId:p.threadId,turnId:p.turnId});
        reply(r,{});
        if(active&&!fs.existsSync(path.join(cwd,"hold-interrupt.flag")))finish(active,"interrupted");
        break;
      }
      case "thread/settings/update":reply(r,{});event("thread/settings/updated",{threadSettings:{model:p.model||"fixture-model",effort:p.effort||"low",serviceTier:p.serviceTier||null}});break;
      default:emit({id:r.id,error:{code:-32601,message:"unsupported_fixture_method:"+r.method}});
    }
  }catch(e){log({event:"fixture-error",error:String(e.stack||e)});process.exit(19);}
});
'''


def load_helpers(filename='chatgpt-dual-transport-live-check.py'):
    source=Path(__file__).with_name(filename)
    spec=importlib.util.spec_from_file_location('dual_transport_host_helpers',source)
    module=importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def logs(cwd,event=None):
    source=cwd/'sdk.jsonl'
    rows=[json.loads(line) for line in source.read_text(encoding='utf-8').splitlines()] if source.exists() else []
    return [row for row in rows if event is None or row.get('event')==event]


def macos_processes():
    rows = subprocess.check_output(
        ['/bin/ps', '-axww', '-o', 'pid=,ppid=,comm='], text=True,
        creationflags=getattr(subprocess, 'CREATE_NO_WINDOW', 0))
    processes = {}
    for line in rows.splitlines():
        fields = line.split(None, 2)
        if len(fields) == 3:
            processes[int(fields[0])] = (int(fields[1]), Path(fields[2]))
    return processes


def stage_macos_fixture_app(binary, bundle):
    contents = bundle / 'Contents'
    exe = contents / 'MacOS' / 'linger'
    exe.parent.mkdir(parents=True)
    shutil.copy2(binary, exe)
    (contents / 'Info.plist').write_bytes(plistlib.dumps({
        'CFBundleExecutable': exe.name, 'CFBundleIdentifier': 'com.linger.restart-fixture',
        'CFBundlePackageType': 'APPL', 'CFBundleVersion': '1',
    }))
    subprocess.run(['/usr/bin/codesign', '--force', '--sign', '-', bundle], check=True,
                   creationflags=getattr(subprocess, 'CREATE_NO_WINDOW', 0))
    return exe


def process_alive(pid):
    # Inspect only a PID recorded by this run's owned SDK fixture.
    if os.name != 'nt':
        try:
            os.kill(pid, 0)
            return True
        except ProcessLookupError:
            return False
    import ctypes
    from ctypes import wintypes
    kernel=ctypes.WinDLL('kernel32',use_last_error=True)
    kernel.OpenProcess.argtypes=[wintypes.DWORD,wintypes.BOOL,wintypes.DWORD]
    kernel.OpenProcess.restype=wintypes.HANDLE
    kernel.WaitForSingleObject.argtypes=[wintypes.HANDLE,wintypes.DWORD]
    kernel.CloseHandle.argtypes=[wintypes.HANDLE]
    handle=kernel.OpenProcess(0x00100000,False,pid)
    if not handle:
        error=ctypes.get_last_error()
        assert error in (0,87,1168),'cannot inspect owned fixture PID: '+str(error)
        return False
    try:return kernel.WaitForSingleObject(handle,0)==258
    finally:kernel.CloseHandle(handle)


def png_image():
    # A valid losslessly compressed RGB PNG whose JSON echo exceeds the old
    # 8-MiB reader limit. It stays below the existing per-image base64 ceiling.
    width=height=1536
    raw=b''.join(b'\0'+os.urandom(width*3) for _ in range(height))
    def chunk(kind,value):
        return struct.pack('!I',len(value))+kind+value+struct.pack('!I',zlib.crc32(kind+value)&0xffffffff)
    png=b'\x89PNG\r\n\x1a\n'+chunk(b'IHDR',struct.pack('!IIBBBBB',width,height,8,2,0,0,0))+chunk(b'IDAT',zlib.compress(raw,1))+chunk(b'IEND',b'')
    return png,{'name':'large-valid-rgb.png','mimeType':'image/png','data':base64.b64encode(png).decode('ascii')}


def run(args):
    helper=load_helpers()
    removed=helper.stripped_environment()
    node=Path(args.node or shutil.which('node') or '').resolve()
    assert node.is_file(),'Node executable is required'
    binary=Path(args.binary).resolve()
    assert binary.is_file(),'fresh debug binary is required'
    output=Path(args.output).resolve()/('run-'+uuid.uuid4().hex[:10]);output.mkdir(parents=True)
    fixture_home=output/'codex-home'
    fixture_home.mkdir()
    os.environ.update(CODEX_HOME=str(fixture_home),LINGER_LICENSE_SKIP='1')
    os.environ['LINGER_TEST_NATIVE_EXECUTABLE']=str(node)
    os.environ['LINGER_TEST_SHARED_OWNER_PIPE']=load_helpers('chatgpt-shared-owner-smoke.py').owner_pipe()
    # Benign, process-local sentinels prove the native spawn scrubs caller task
    # identity/API replacement variables. No actual credential is copied/logged.
    os.environ.update(CODEX_THREAD_ID='fixture-parent-thread',OPENAI_API_KEY='fixture-not-a-key',
        INTERNAL_ORIGINATOR_OVERRIDE='fixture-parent-originator')
    report={'passed':False,'checks':[],'modelTurnsStarted':0,'productionConnections':0,
        'binarySha256':hashlib.sha256(binary.read_bytes()).hexdigest(),
        'removedCallerEnvironmentNames':removed,'output':str(output)}
    host=None
    def checked(name,fn):
        if args.case and args.case not in name:
            return
        started=time.monotonic()
        try:
            details=fn() or {}
            report['checks'].append({'name':name,'passed':True,'seconds':round(time.monotonic()-started,3),**details})
            print('PASS: '+name,flush=True)
        except Exception as error:
            report['checks'].append({'name':name,'passed':False,'seconds':round(time.monotonic()-started,3),
                'error':type(error).__name__+':'+str(error),'traceback':traceback.format_exc()})
            print('FAIL: '+name+': '+str(error),flush=True)
    def fixture_workspace(name,mode):
        cwd=output/name;cwd.mkdir()
        (cwd/'app-server').write_text(FAKE_SDK,encoding='utf-8')
        (cwd/'case.json').write_text(json.dumps({'mode':mode}),encoding='utf-8')
        return cwd
    def fixture(name,mode):
        cwd=fixture_workspace(name,mode)
        session=host.call('create',cwd=str(cwd),transport='silent')['sessionId']
        return cwd,session
    def row(session):
        value=host.state(session).get('activeSession')
        assert value and value['id']==session,'full production phone state must return the selected session'
        return value
    def control(op,**body):
        return helper.api(host.origin,'/chatgpt',{'op':op,**body},host.control['token'])
    def settled(session,status='completed'):
        return helper.wait_until(lambda:row(session).get('chatgptNativeState')==status,timeout=25,label='native terminal '+status)
    def message_count(session,role,text):
        return sum(m.get('role')==role and m.get('body')==text for m in row(session).get('messages',[]))
    first_binary = binary
    outgoing_bundle = output / 'outgoing.app'
    try:
        if sys.platform == 'darwin' and args.case in RESTART_CASE:
            first_binary = stage_macos_fixture_app(binary, outgoing_bundle)
        host=helper.Host(first_binary,output/'profile',output/'host.log')
        def stop_draft():
            cwd,session=fixture('stop-draft','normal')
            result=host.call('stop',sessionId=session)
            assert result.get('ok') is True,result
            assert not logs(cwd),'stopping a local draft must not start any native process'
            assert row(session).get('chatgptThreadId') in (None,''),'draft stop must not bind a native thread'
            return {'nativeProcessStarts':0}
        checked('draft stop succeeds without SDK spawn',stop_draft)
        def cancel_advances_queue():
            cwd,session=fixture('cancel-queued-reply','hold')
            assert host.call('send',sessionId=session,text='old turn',deliveryId='old-turn') is True
            old=next(m for m in row(session)['messages'] if m['role']=='user')
            turn=logs(cwd,'turn/start')[0]['turnId']
            queued={'sessionId':session,'text':'queued reply','deliveryId':'queued-reply',
                    'images':[{'name':'fixture.png','mimeType':'image/png','data':'aW1hZ2U='}]}
            queued_body='![fixture.png](data:image/png;base64,aW1hZ2U=)\n\n'+queued['text']
            assert host.call('send',**queued) is False
            assert host.call('send',**queued,afterUserMessageId='older-user-message') is False
            assert not logs(cwd,'interrupt'), 'a stale cancel cannot interrupt the current turn'

            hold=cwd/'hold-interrupt.flag'
            hold.touch()
            assert host.call('send',**queued,afterUserMessageId=old['id']) is False
            assert len(logs(cwd,'turn/start'))==1 and not logs(cwd,'terminal'), 'interrupt ACK does not prove the turn ended'
            assert not message_count(session,'user',queued_body)
            hold.unlink()

            assert host.call('send',**queued,afterUserMessageId=old['id']) is True
            assert host.call('send',**queued,afterUserMessageId=old['id']) is True
            settled(session)
            events=logs(cwd)
            assert [record['turnId'] for record in logs(cwd,'interrupt')]==[turn,turn]
            terminal=next(i for i,record in enumerate(events) if record['event']=='terminal' and record['turnId']==turn)
            queued_start=next(i for i,record in enumerate(events) if record['event']=='turn/start' and record['text']==queued['text'])
            assert terminal<queued_start and events[queued_start]['imageCount']==1
            assert len(logs(cwd,'turn/start'))==2 and message_count(session,'user',queued_body)==1
            return {'confirmedTurnOnly':True,'queueDeliveredOnce':True,'imageCount':1}
        checked('cancel waiting advances queue only after the original turn ends',cancel_advances_queue)

        def cancel_uses_reconnected_wait():
            cwd,session=fixture('cancel-reconnected-wait','mcp')
            text='reply through the reconnected wait'
            assert host.call('send',sessionId=session,text='old turn',deliveryId='old-turn') is True
            old=next(m for m in row(session)['messages'] if m['role']=='user')
            helper.wait_until(lambda:host.state(session).get('waitSnapshot',{}).get('sessionQueueCounts',{}).get(session),
                timeout=15,label='live wait reconnected')
            assert host.call('send',sessionId=session,text=text,deliveryId='queued-reconnect',afterUserMessageId=old['id']) is True
            settled(session)
            assert len(logs(cwd,'turn/start'))==1 and not logs(cwd,'interrupt')
            assert message_count(session,'user',text)==1
            return {'usedOriginalWait':True,'turnSubmissions':1}
        checked('cancel waiting advances queue through a reconnected MCP wait',cancel_uses_reconnected_wait)
        if sys.platform == 'darwin':
            def background_startup():
                import fcntl
                cwd, session = fixture('background-startup', 'normal')
                owner_dir = host.profile / 'chatgpt-native' / 'owners' / hashlib.sha256(session.encode()).hexdigest()
                owner_dir.mkdir(parents=True, exist_ok=True)
                with (owner_dir / 'owner.lock').open('a+b') as lease:
                    fcntl.flock(lease, fcntl.LOCK_EX)
                    status, error = control('prepare', sessionId=session)
                    assert status == 409 and '静默引擎未启动' in error['error'], (status, error)
                    assert not logs(cwd), 'a second worker must not start the SDK'
                assert host.call('send', sessionId=session, text='startup-retry') is True
                settled(session)
                assert len(logs(cwd, 'startup')) == 1
                assert message_count(session, 'assistant', 'fixture-answer:startup-retry') == 1
            checked('macOS background startup reports lease contention and retries the first send', background_startup)
        def mobile_draft(cwd,prepare=False):
            status,value=host.mobile('/api/chatgpt/create',{'cwd':str(cwd),'transport':'silent','prepareFirstReply':prepare})
            assert status==200 and value.get('draft') and value.get('threadId')=='',(status,value)
            return value['sessionId']
        def warm_fixture(name):
            (host.profile/'auth.json').write_text('{"fixture":true}',encoding='utf-8')
            cwd=fixture_workspace(name,'normal')
            session=mobile_draft(cwd,prepare=True)
            helper.wait_until(lambda:any(r.get('method')=='account/read' for r in logs(cwd)),
                timeout=12,label='account lookup begins before first submit')
            assert not any(r.get('method') in ('thread/start','turn/start') for r in logs(cwd))
            assert row(session).get('draft') is True
            return cwd,session
        def warm_reuse():
            cold=fixture_workspace('plain-mobile-draft','normal')
            draft=mobile_draft(cold)
            cwd,session=warm_fixture('warm-first-reply')
            assert not logs(cold),'a blank mobile draft must stay local'
            assert host.call('send',sessionId=session,text='warm-first-marker') is True
            settled(session)
            assert len(logs(cwd,'startup'))==1
            assert sum(r.get('method')=='account/read' for r in logs(cwd))==2
            assert len(logs(cwd,'turn/start'))==1
            assert not row(draft).get('chatgptThreadId')
            return {'nativeProcessStarts':1,'turnSubmissions':1,'blankDraftStartedEngine':False}
        checked('mobile first reply warm-up reuses the initialized engine',warm_reuse)
        def warm_account_changed():
            cwd,session=warm_fixture('warm-account-change')
            old=logs(cwd,'startup')[0]['pid']
            (host.profile/'auth.json').write_text('{"fixture":"an account change"}',encoding='utf-8')
            assert host.call('send',sessionId=session,text='warm-account-change-marker') is True
            settled(session)
            assert len(logs(cwd,'startup'))==2 and not process_alive(old)
            assert len(logs(cwd,'turn/start'))==1 and logs(cwd,'turn/start')[0]['pid']!=old
            return {'oldProcessExited':True,'turnSubmissions':1}
        checked('mobile first reply warm-up discards a stale account process',warm_account_changed)
        def quota_continuation(name, legacy=False, switch=True, fail_first_mcp=False):
            cwd,session=fixture(name,'quota-account-switch')
            config={'mode':'quota-account-switch','legacy':legacy,'failFirstForkMcp':fail_first_mcp}
            (cwd/'case.json').write_text(json.dumps(config),encoding='utf-8')
            (cwd/'account.txt').write_text('fixture-account-a',encoding='utf-8')
            auth=host.profile/'auth.json'
            auth.write_text('{"fixture":"old login"}',encoding='utf-8')
            first='request before quota failure'
            assert host.call('send',sessionId=session,text=first,deliveryId='quota-first') is True
            settled(session,'failed')
            original=row(session)['chatgptThreadId']
            rollout=cwd/'fake-rollout.jsonl'
            original_history=rollout.read_bytes()
            old_pid=logs(cwd,'startup')[0]['pid']
            (cwd/'desktop-writer.flag').touch()
            if switch:
                (cwd/'account.txt').write_text('fixture-account-b',encoding='utf-8')
            # Model the login file change while the old native actor is still warm.
            auth.write_text('{"fixture":"updated login revision"}',encoding='utf-8')
            message='continue after quota failure'
            if not switch:
                code,result=control('send',sessionId=session,text=message,deliveryId='quota-same')
                assert code!=200 and 'native_writer_conflict' in str(result),(code,result)
                assert not logs(cwd,'quota-fork') and len(logs(cwd,'turn/start'))==1
                assert row(session)['chatgptThreadId']==original
                return {'forks':0,'additionalSubmissions':0}
            if fail_first_mcp:
                code,result=control('send',sessionId=session,text=message,deliveryId='quota-preflight')
                assert code!=200 and 'fixture_fork_mcp_unavailable' in str(result),(code,result)
                assert len(logs(cwd,'quota-fork'))==len(logs(cwd,'turn/start'))==1
                assert row(session)['chatgptThreadId']!=original
            request_id=name+'-continue'
            payload={'sessionId':session,'text':message,'queue':False,'requestId':request_id}
            for _ in range(2):
                code,value=host.mobile('/api/reply',payload)
                assert code in (200,202), (code,value)
                if value.get('pending'):
                    def receipt():
                        status, result = host.mobile('/api/reply-status?sessionId='+session+'&requestId='+request_id)
                        assert status in (200,202),(status,result)
                        return result if not result.get('pending') else None
                    value=helper.wait_until(receipt,timeout=35,label='account switch phone receipt')
                assert value.get('accepted') is True or value.get('sent') is True,value
            settled(session)
            state=row(session)
            forks=logs(cwd,'quota-fork')
            assert len(forks)==1 and forks[0]['source']==original and forks[0]['account']=='fixture-account-b',forks
            assert state['id']==session and state['chatgptThreadId']==forks[0]['thread']!=original
            assert state['chatgptTransport']=='silent' and rollout.read_bytes()==original_history
            assert message_count(session,'user',first)==message_count(session,'user',message)==1
            assert len(logs(cwd,'turn/start'))==2 and len(logs(cwd,'startup'))==2 and not process_alive(old_pid)
            return {'sameLingerSession':True,'forks':1,'additionalSubmissions':1,'legacyReceipt':legacy}
        checked('quota continuation uses the new account and deduplicates phone delivery',lambda:quota_continuation('quota-switch'))
        checked('quota continuation also accepts pre-upgrade receipts',lambda:quota_continuation('quota-legacy',legacy=True))
        checked('quota continuation preserves the original thread if the account is unchanged',lambda:quota_continuation('quota-same-account',switch=False))
        checked('quota continuation reuses the linked thread after preflight fails',lambda:quota_continuation('quota-retry',fail_first_mcp=True))
        def warm_expires():
            cwd,session=warm_fixture('warm-expiry')
            old=logs(cwd,'startup')[0]['pid']
            helper.wait_until(lambda:not process_alive(old),timeout=14,label='unused warm engine exits')
            assert not any(r.get('method') in ('thread/start','turn/start') for r in logs(cwd))
            assert host.call('send',sessionId=session,text='warm-expiry-marker') is True
            settled(session)
            assert len(logs(cwd,'startup'))==2 and len(logs(cwd,'turn/start'))==1
            return {'unusedProcessExited':True,'turnSubmissions':1}
        checked('mobile first reply warm-up expires with no thread or turn',warm_expires)
        def early():
            cwd,session=fixture('early-terminal','early');text='early-terminal-marker'
            assert host.call('send',sessionId=session,text=text) is True
            settled(session)
            assert message_count(session,'user',text)==1
            assert message_count(session,'assistant','fixture-answer:'+text)==1
            assert len(logs(cwd,'turn/start'))==1
            start=logs(cwd,'startup')[0]
            assert start['bindingMatchesOverride'] and start['engine']=='chatgpt',start
            thread_keys=next(r['keys'] for r in logs(cwd) if r.get('method')=='thread/start')
            assert not {'model','serviceTier','config'}&set(thread_keys),'unspecified settings must preserve native defaults'
            assert not host.state(session).get('composerLive',{}).get(session,{}).get('generating'), 'early terminal cannot leave busy true'
            return {'turnSubmissions':1,'boundSession':True}
        checked('terminal and deltas before ACK are retained exactly once',early)
        def scrub_environment():
            cwd,session=fixture('spawn-environment','normal')
            assert host.call('send',sessionId=session,text='spawn-environment-marker') is True
            settled(session)
            inherited=logs(cwd,'startup')[0]['inheritedTaskEnvironmentNames']
            assert not inherited,'native process inherited caller task variables: '+str(inherited)
            return {'taskEnvironmentScrubbed':True,'credentialValuesLogged':False}
        checked('native spawn removes caller identity and API-key replacement variables',scrub_environment)
        def half_ready():
            cwd,session=fixture('half-ready','half-ready')
            status,value=control('send',sessionId=session,text='half-ready-first')
            assert status==409 and 'fixture_mcp_not_ready' in str(value),(status,value)
            assert not logs(cwd,'turn/start'),'MCP readiness failure must precede turn submission'
            assert host.call('send',sessionId=session,text='half-ready-second') is True
            settled(session)
            assert len(logs(cwd,'startup'))==2,'retry must initialize a fresh SDK, not reuse a half-ready RPC'
            assert [r['text'] for r in logs(cwd,'turn/start')]==['half-ready-second']
            assert message_count(session,'user','half-ready-first')==0
            return {'nativeProcessStarts':2,'turnSubmissions':1}
        checked('half-ready MCP failure reinitializes before retry',half_ready)
        def lost_unknown():
            cwd,session=fixture('lost-unknown','lost-unknown')
            status,value=control('send',sessionId=session,text='unknown-original')
            assert status==409 and '受理状态尚未确认' in str(value),(status,value)
            assert row(session)['chatgptNativeReceipt']['status']=='unknown'
            time.sleep(.25)
            for text in ['unknown-original','different-while-unknown']:
                status,value=control('send',sessionId=session,text=text)
                assert status==409 and '受理状态尚未确认' in str(value),(status,value)
            assert len(logs(cwd,'turn/start'))==1,'uncertain acceptance cannot replay either input'
            return {'turnSubmissions':1,'receiptStatus':'unknown'}
        checked('lost ACK with absent history blocks all replay',lost_unknown)
        def stop_unknown():
            cwd,session=fixture('stop-unknown-alive','unknown-alive')
            status,value=control('send',sessionId=session,text='unknown-stoppable-input')
            assert status==409,(status,value)
            pid=logs(cwd,'startup')[0]['pid']
            assert process_alive(pid),'fixture must retain a live owned SDK before stop'
            status,value=control('stop',sessionId=session)
            helper.wait_until(lambda:not process_alive(pid),timeout=10,label='unknown-send owned SDK shutdown')
            assert len(logs(cwd,'turn/start'))==1,'stop cannot replay an unknown submission'
            assert row(session)['chatgptNativeReceipt']['status']=='unknown','shutdown cannot claim known acceptance'
            return {'ownedSdkExited':True,'turnSubmissions':1,'stopHttpStatus':status}
        checked('unknown send with unavailable history still stops the owned SDK',stop_unknown)
        def lost_recover_same():
            cwd,session=fixture('lost-recover-same','lost-recover')
            status,value=control('send',sessionId=session,text='retained-outbox-input',deliveryId='fault-retained-input')
            assert status==409,(status,value)
            time.sleep(.25)
            assert host.call('send',sessionId=session,text='retained-outbox-input',deliveryId='fault-retained-input') is True
            settled(session)
            assert len(logs(cwd,'turn/start'))==1,'reconciled retained input must consume its receipt, not replay the accepted turn'
            assert message_count(session,'user','retained-outbox-input')==1
            return {'turnSubmissions':1,'userMessages':1}
        checked('lost ACK matching-history retry consumes receipt without resubmitting',lost_recover_same)
        def late_ack():
            cwd,session=fixture('late-ack','late-ack')
            status,value=control('send',sessionId=session,text='late-accepted-input',deliveryId='fault-late-input')
            assert status==409,(status,value)
            settled(session)
            assert host.call('send',sessionId=session,text='late-accepted-input',deliveryId='fault-late-input') is True
            assert len(logs(cwd,'turn/start'))==1,'late ACK before retry cannot duplicate the same delivery'
            assert message_count(session,'user','late-accepted-input')==1
            return {'turnSubmissions':1,'userMessages':1}
        checked('late ACK before same-delivery retry does not submit twice',late_ack)
        def same_text_new_delivery():
            cwd,session=fixture('same-text-new-delivery','normal')
            for delivery in ['fault-identical-first','fault-identical-second']:
                assert host.call('send',sessionId=session,text='legitimate-identical-input',deliveryId=delivery) is True
                settled(session)
            assert len(logs(cwd,'turn/start'))==2,'different deliveries with identical text are distinct user requests'
            assert message_count(session,'user','legitimate-identical-input')==2
            return {'turnSubmissions':2,'userMessages':2}
        checked('identical text with different delivery IDs remains two legitimate turns',same_text_new_delivery)
        def mcp_old_delivery():
            cwd,session=fixture('late-ack-mcp','late-ack-mcp')
            status,value=control('send',sessionId=session,text='mcp-original-input',deliveryId='fault-mcp-original')
            assert status==409,(status,value)
            helper.wait_until(lambda:host.call('wait_state',sessionId=session).get('pendingWaits'),timeout=15,label='private real MCP pending wait')
            assert host.call('send',sessionId=session,text='mcp-original-input',deliveryId='fault-mcp-original') is True
            time.sleep(.3)
            assert not logs(cwd,'private-mcp-reply'),'old delivery cannot be mistaken for a reply to the next MCP wait'
            assert host.call('wait_state',sessionId=session).get('pendingWaits'),'same delivery must leave MCP wait pending'
            assert host.call('send',sessionId=session,text='fresh-mcp-reply',deliveryId='fault-mcp-new') is True
            helper.wait_until(lambda:logs(cwd,'private-mcp-reply'),timeout=15,label='new delivery resolves private MCP')
            response=logs(cwd,'private-mcp-reply')[0]
            assert 'fresh-mcp-reply' in response.get('text',''),response
            assert len(logs(cwd,'turn/start'))==1
            assert logs(cwd,'private-mcp-start')[0]['bindingMatches']
            return {'turnSubmissions':1,'mcpReplies':1,'privateBridgeOnly':True}
        checked('retained delivery cannot resolve a later real private MCP wait',mcp_old_delivery)
        def lost_recover():
            cwd,session=fixture('lost-recover','lost-recover')
            status,value=control('send',sessionId=session,text='accepted-without-ack',deliveryId='fault-recover-original')
            assert status==409,(status,value)
            time.sleep(.25)
            # History contains the original clientUserMessageId. A distinct new
            # input must become a distinct turn rather than consuming that receipt.
            assert host.call('send',sessionId=session,text='different-after-recovery',deliveryId='fault-recover-different') is True
            settled(session)
            assert [r['text'] for r in logs(cwd,'turn/start')]==['accepted-without-ack','different-after-recovery']
            assert message_count(session,'user','accepted-without-ack')==1
            assert message_count(session,'user','different-after-recovery')==1,'accepted HTTP result cannot swallow a distinct new input'
            return {'turnSubmissions':2,'originalUserMessages':1,'newUserMessages':1}
        checked('lost ACK history recovery does not swallow different input',lost_recover)
        def phone_queue():
            cwd,session=fixture('phone-outbox','hold')
            assert host.call('send',sessionId=session,text='held-first-turn') is True
            assert row(session).get('chatgptNativeState')=='running'
            request_id='fault-queue-'+uuid.uuid4().hex
            status,value=host.mobile('/api/reply',{'sessionId':session,'text':'queued-phone-second','queue':True,'requestId':request_id})
            assert status in (200,202),(status,value)
            def receipt():
                status,value=host.mobile('/api/reply-status?sessionId='+session+'&requestId='+request_id)
                assert status in (200,202),(status,value)
                return value if not value.get('pending') else False
            value=helper.wait_until(receipt,timeout=15,label='phone queue receipt')
            assert value.get('queued') is True,value
            frame=host.state(session)
            assert frame.get('outboxCounts',{}).get(session)==1,frame.get('outboxCounts')
            assert any(item['text']=='queued-phone-second' for item in frame.get('outbox',[]))
            assert len(logs(cwd,'turn/start'))==1,'phone reply must really be queued during the held first turn'
            (cwd/'release.flag').touch()
            helper.wait_until(lambda:message_count(session,'assistant','fixture-answer:queued-phone-second')==1,timeout=25,label='automatic outbox dispatch')
            settled(session)
            assert [r['text'] for r in logs(cwd,'turn/start')]==['held-first-turn','queued-phone-second']
            assert message_count(session,'user','queued-phone-second')==1
            assert not host.state(session).get('outboxCounts',{}).get(session,0)
            return {'actuallyQueued':True,'turnSubmissions':2,'queueDrained':True}
        checked('actual mobile outbox wakes once after native terminal',phone_queue)
        def approval():
            cwd,session=fixture('native-approval','approval')
            assert host.call('send',sessionId=session,text='approval-marker') is True
            def card():
                return host.state(session).get('composerLive',{}).get(session,{}).get('pendingDecision')
            decision=helper.wait_until(card,timeout=15,label='native approval card')
            assert decision['kind']=='run_terminal'
            for bubble in ['stale-fixture-bubble',decision['bubbleId']+':other']:
                status,value=control('decision',sessionId=session,bubbleId=bubble,kind='run_terminal',action='accept')
                assert status==409,(status,value)
            assert not logs(cwd,'decision-response'),'stale IDs must never approve a native action'
            first=host.call('decision',sessionId=session,bubbleId=decision['bubbleId'],kind='run_terminal',action='reject')
            settled(session)
            answers=logs(cwd,'decision-response')
            assert len(answers)==1 and answers[0]['id']==701 and answers[0]['result']['decision']=='decline',answers
            status,value=control('decision',sessionId=session,bubbleId=decision['bubbleId'],kind='run_terminal',action='reject')
            assert status==200 and value==first,(status,value,first)
            status,value=control('decision',sessionId=session,bubbleId=decision['bubbleId'],kind='run_terminal',action='accept')
            assert status==409 and len(logs(cwd,'decision-response'))==1,(status,value)
            return {'nativeResponses':1,'staleDecisionsRejected':2,'conflictingReplyRejected':True,'receiptReplayed':True,'commandsExecuted':0}
        checked('native decision IDs expire and reject maps to exact numeric request',approval)
        def stop_running():
            cwd,session=fixture('stop-running','hold')
            assert host.call('send',sessionId=session,text='interrupt-marker') is True
            host.call('stop',sessionId=session)
            helper.wait_until(lambda:row(session).get('chatgptNativeReceipt',{}).get('status')=='interrupted',timeout=15,label='persisted interrupted receipt')
            assert sum(r.get('method')=='turn/interrupt' for r in logs(cwd))==1
            assert len(logs(cwd,'turn/start'))==1
            assert not host.state(session).get('composerLive',{}).get(session,{}).get('generating')
            wait=host.call('wait_state',sessionId=session)
            assert not wait.get('pendingWaits'),wait
            assert wait.get('sessionRuntimeStatuses',{}).get(session,{}).get('status')!='replying',wait
            return {'interruptRequests':1,'turnSubmissions':1}
        checked('running native turn stop uses native interrupt',stop_running)
        def large_echo():
            cwd,session=fixture('large-echo','large-echo')
            png,image=png_image();(cwd/'large-valid-rgb.png').write_bytes(png)
            assert len(image['data'])>8*1024*1024 and len(image['data'])<12*1024*1024
            status,value=control('send',sessionId=session,text='large-image-marker',images=[image])
            if status==409:
                assert not logs(cwd,'turn/start'),'oversize rejection must happen before submission'
                assert '过大' in str(value) or '图片' in str(value),(status,value)
                return {'policy':'rejected-before-submit','pngBytes':len(png),'base64Bytes':len(image['data'])}
            assert status==200 and value is True,(status,value)
            settled(session)
            assert len(logs(cwd,'turn/start'))==1
            echoed=logs(cwd,'echo')[0]['frameBytes'];assert echoed>8*1024*1024
            assert row(session)['chatgptNativeReceipt']['status']=='completed'
            assert message_count(session,'assistant','fixture-answer:large-image-marker')==1
            return {'policy':'accepted-with-complete-echo','pngBytes':len(png),'frameBytes':echoed}
        checked('valid image echo beyond old frame limit cannot leave uncertain send',large_echo)
        def stalled_stdin():
            cwd,session=fixture('stalled-stdin','stalled-stdin')
            _,image=png_image();responses=queue.Queue()
            def send():
                try:responses.put(helper.api(host.origin,'/chatgpt',{'op':'send','sessionId':session,'text':'stalled-input','images':[image],'deliveryId':'fault-stalled'},host.control['token'],timeout=35))
                except Exception as error:responses.put(error)
            sender=threading.Thread(target=send,daemon=True);sender.start()
            helper.wait_until(lambda:logs(cwd,'stdin-paused'),timeout=15,label='fake SDK stops reading stdin')
            pid=logs(cwd,'startup')[0]['pid'];assert process_alive(pid)
            time.sleep(.3);started=time.monotonic()
            status,value=helper.api(host.origin,'/chatgpt',{'op':'stop','sessionId':session},host.control['token'],timeout=15)
            elapsed=time.monotonic()-started
            helper.wait_until(lambda:not process_alive(pid),timeout=10,label='stalled writer owned SDK shutdown')
            assert elapsed<12,'stop must be bounded when the SDK refuses stdin'
            sender.join(timeout=5);assert not sender.is_alive(),'write must return after owned process shutdown'
            result=responses.get_nowait();assert isinstance(result,tuple) and result[0]==409,result
            assert not logs(cwd,'turn/start'),'SDK never read a complete submission'
            return {'ownedSdkExited':True,'stopSeconds':round(elapsed,3),'stopHttpStatus':status,'completeSubmissions':0}
        checked('unread large stdin cannot block stopping the owned SDK',stalled_stdin)
        def restart_sessions():
            nonlocal host
            cases={mode:fixture('restart-'+mode,mode) for mode in ['hold','mcp','late-mcp','approval']}
            cases['running']=fixture('restart-running','hold')
            offline=fixture('restart-offline','hold')
            cases['offline']=offline
            draft_cwd,draft=fixture('restart-unsent','normal')
            stopped_cwd,stopped=fixture('restart-stopped','hold')
            # Forbid direct breakaway, as a real coding host may. Closing this
            # Job also tests the Task Scheduler path and every descendant.
            old_job=load_helpers('chatgpt-silent-advanced-check.py').Job(host.process) if os.name=='nt' else None
            token=host.control['token']
            bundle_evidence = {}
            worker_exe = None
            try:
                assert host.call('send',sessionId=stopped,text='stopped-before-restart') is True
                host.call('stop',sessionId=stopped)
                for name,(_,sid) in cases.items():
                    assert host.call('send',sessionId=sid,text='restart-'+name,deliveryId='restart-'+name) is True
                def waits(name='mcp'):
                    return [w for w in host.call('wait_state',sessionId=cases[name][1]).get('pendingWaits', [])
                            if not w.get('parked')]
                def decision():
                    sid=cases['approval'][1]
                    return host.state(sid).get('composerLive',{}).get(sid,{}).get('pendingDecision')
                original_wait=helper.wait_until(waits,timeout=20,label='original MCP wait')[0]['requestId']
                original_decision=helper.wait_until(decision,timeout=15,label='original approval')['bubbleId']
                before={name:(logs(cwd,'startup')[0]['pid'],row(sid)['chatgptThreadId'],
                              logs(cwd,'turn/start')[0]['turnId']) for name,(cwd,sid) in cases.items()}
                mcp_pid=logs(cases['mcp'][0],'private-mcp-start')[0]['pid']
                # Outlive both handshake timeouts before the first GUI exits.
                # An idle SDK must keep its ordinary RPC reader indefinitely.
                time.sleep(4.5)
                lifecycle={name:{'pid':pid,'alive':process_alive(pid),'state':row(cases[name][1]).get('chatgptNativeState'),
                                 'error':row(cases[name][1]).get('chatgptNativeError')} for name,(pid,_,_) in before.items()}
                (output/'before-restart.json').write_text(json.dumps(lifecycle,ensure_ascii=False),encoding='utf-8')
                assert all(r['alive'] for r in lifecycle.values()) and process_alive(mcp_pid),lifecycle
                if old_job:
                    old_job.close()
                    host.process.wait(timeout=10)
                previous_pid=host.process.pid
                if sys.platform == 'darwin':
                    processes = macos_processes()
                    assert {pid for pid, (_, exe) in processes.items() if exe == first_binary} == {previous_pid}, 'a session still uses the outgoing GUI executable'
                    # SDK -> broker -> launchd worker. Verify the worker can
                    # keep using the original signed code after bundle cleanup.
                    broker_pid = processes[before['running'][0]][0]
                    worker_pid = processes[broker_pid][0]
                    worker_exe = processes[worker_pid][1]
                    subprocess.run(['/usr/bin/codesign', '--verify', '--strict', worker_exe], check=True,
                                   creationflags=getattr(subprocess, 'CREATE_NO_WINDOW', 0))
                host.close()
                host=None
                survived={name:process_alive(pid) for name,(pid,_,_) in before.items()}
                assert all(survived.values()) and process_alive(mcp_pid),(survived,mcp_pid)
                late_cwd,late_session=cases['late-mcp']
                (late_cwd/'release.flag').touch()
                helper.wait_until(lambda:logs(late_cwd,'private-mcp-start'),timeout=10,label='first MCP call while GUI is down')
                offline_at=time.monotonic()
                if args.restart_offline_seconds:
                    print(f'Client offline for {args.restart_offline_seconds}s with active turns and MCP waits',flush=True)
                    time.sleep(args.restart_offline_seconds)
                assert not logs(late_cwd,'private-mcp-reply')
                assert not logs(cases['mcp'][0],'private-mcp-reply')
                (offline[0]/'release.flag').touch()
                helper.wait_until(lambda:logs(offline[0],'terminal'),timeout=10,label='completion while GUI is down')
                offline_seconds=time.monotonic()-offline_at
                host=helper.Host(binary,output/'profile',output/'host.log',token)
                assert host.process.pid!=previous_pid
                if sys.platform == 'darwin':
                    processes = macos_processes()
                    assert all(exe != first_binary for _, exe in processes.values()), 'retiring the old build would target a live process'
                    shutil.rmtree(outgoing_bundle)
                    assert processes[worker_pid][1] == worker_exe and worker_exe.exists()
                    bundle_evidence = {'outgoingBundleRemoved': True, 'signedSessionWorkerPid': worker_pid}
                hold_session=cases['hold'][1]
                helper.wait_until(lambda:host.state()['waitSnapshot']['sessionRuntimeStatuses'].get(hold_session,{}).get('status')=='replying',
                                  timeout=18,label='running session synced in the phone list without opening it')
                helper.wait_until(lambda:any(w.get('requestId')==original_wait for w in (waits() or [])),timeout=18,label='original MCP request')
                helper.wait_until(lambda:waits('late-mcp'),timeout=18,label='new MCP request synchronized after restart')
                restored=helper.wait_until(decision,timeout=20,label='restored approval')
                time.sleep(4.5)
                assert row(cases['approval'][1]).get('chatgptNativeState')=='waitingUser','restored approval must show waiting status'
                status,_=control('decision',sessionId=cases['approval'][1],bubbleId=original_decision,kind='run_terminal',action='accept')
                assert status==409 and not logs(cases['approval'][0],'decision-response')
                host.call('decision',sessionId=cases['approval'][1],bubbleId=restored['bubbleId'],kind='run_terminal',action='reject')
                assert host.call('send',sessionId=cases['mcp'][1],text='reply-after-restart',deliveryId='restart-mcp-reply') is True
                assert host.call('send',sessionId=late_session,text='reply-to-offline-wait',deliveryId='late-mcp-reply') is True
                (cases['running'][0]/'release.flag').touch()
                for name,(cwd,sid) in cases.items():
                    if name=='hold':
                        host.call('stop',sessionId=sid)
                        helper.wait_until(lambda:row(sid).get('chatgptNativeReceipt',{}).get('status')=='interrupted',timeout=18,label='stop original turn')
                    else:
                        settled(sid)
                        assert message_count(sid,'assistant','fixture-answer:restart-'+name)==1,(name,row(sid).get('messages'))
                    pid,thread,turn=before[name]
                    after=row(sid)
                    assert not any(m.get('chatgptNativeOutcome')=='interrupted' for m in after['messages'])
                    assert not any('⚠️ 静默连接已中断' in m.get('body','') for m in after['messages'])
                    assert after['chatgptThreadId']==thread and after['chatgptNativeReceipt']['turnId']==turn
                    assert len(logs(cwd,'startup'))==len(logs(cwd,'turn/start'))==1
                    assert logs(cwd,'terminal')[0]['pid']==pid
                    assert sum(e.get('method') in ('thread/start','thread/resume') for e in logs(cwd,'request'))==1
                    assert sum(e.get('method')=='initialize' for e in logs(cwd,'request'))==1
                    assert message_count(sid,'user','restart-'+name)==1
                answer=logs(cases['mcp'][0],'private-mcp-reply')
                assert len(answer)==1 and answer[0]['text']=='reply-after-restart',answer
                late_answer=logs(late_cwd,'private-mcp-reply')
                assert len(late_answer)==1 and late_answer[0]['text']=='reply-to-offline-wait',late_answer
                assert len(logs(cases['mcp'][0],'private-mcp-start'))==1 and process_alive(mcp_pid)
                host_events=(output/'host.log').read_text(encoding='utf-8',errors='replace')
                assert ('drop parked wait session='+cases['mcp'][1]) not in host_events,'original parked wait was discarded during recovery'
                assert not logs(draft_cwd,'startup') and not row(draft).get('chatgptThreadId')
                assert len(logs(stopped_cwd,'startup'))==len(logs(stopped_cwd,'turn/start'))==1
                assert row(stopped)['chatgptNativeReceipt']['status']=='interrupted'
                assert not process_alive(logs(stopped_cwd,'startup')[0]['pid'])
                return {'clientPids':[previous_pid,host.process.pid],'offlineSeconds':round(offline_seconds,1),
                        'sameSdkPids':[v[0] for v in before.values()],'sameMcpPid':mcp_pid,
                        'sameWaitRequestId':original_wait,'mcpRenewals':len(logs(cases['mcp'][0],'private-mcp-renew')),
                        'sameTurns':len(cases),'turnSubmissions':len(cases),'mcpReplies':2,
                        'runningCompletedAfterRestart':True,'offlineCompletion':True,**bundle_evidence}
            finally:
                # Deleting these private fixture rows also drains their owned
                # jobs, including when an assertion fails after the relaunch.
                if not host:
                    host=helper.Host(binary,output/'profile',output/'host.log',token)
                if host:
                    for _,sid in cases.values():
                        host.call('delete',sessionId=sid)
                    children={entry['pid'] for cwd,_ in cases.values() for event in ['startup','private-mcp-start'] for entry in logs(cwd,event)}
                    helper.wait_until(lambda:all(not process_alive(pid) for pid in children),timeout=12,label='fixture process cleanup')
                    if worker_exe is not None:
                        helper.wait_until(lambda:not worker_exe.exists(),timeout=12,label='retired session worker cleanup')
                if old_job:
                    old_job.close()
        if os.name=='nt' or sys.platform=='darwin':
            checked(RESTART_CASE,restart_sessions)
        # Seed the single-thread fixture index only after the other protocol cases.
        def quota_resume_button():
            cwd,session=fixture('quota-resume','quota-resume')
            # The phone checks the native thread is still indexed and unarchived.
            thread=host.call('prepare',sessionId=session)['threadId']
            rollout=cwd/'fake-rollout.jsonl'
            rollout.write_text(json.dumps({'type':'session_meta','payload':{'id':thread,'cwd':str(cwd)}})+'\n',encoding='utf-8')
            with closing(sqlite3.connect(fixture_home/'state_5.sqlite')) as db:
                db.execute('CREATE TABLE threads(id TEXT PRIMARY KEY, cwd TEXT, archived INTEGER, rollout_path TEXT)')
                db.execute('INSERT INTO threads VALUES(?,?,0,?)',(thread,str(cwd),str(rollout)))
                db.commit()
            original='finish the original task'
            assert host.call('send',sessionId=session,text=original,deliveryId='quota-original') is True
            settled(session,'failed')
            state=row(session)
            marker=state['chatgptPausedTurn']
            assert marker['reason']=='usageLimitExceeded' and marker['phase']=='paused'
            assert marker['turnId']==state['chatgptNativeReceipt']['turnId']
            assert marker['warningId']==state['messages'][-1]['id']
            def resume(check=False):
                return host.mobile('/api/chatgpt/resume',{'sessionId':session,'pauseId':marker['id'],'checkOnly':check})
            code,result=resume(True)
            assert code==200 and result.get('ready') is True,(code,result)
            assert not any(r['method']=='account/rateLimits/read' for r in logs(cwd,'request'))
            code,result=resume()
            assert code==409 and result.get('deliveryRejected') and '额度尚未恢复' in result['error'],result
            (cwd/'funded.flag').touch()
            (cwd/'newer.flag').touch()
            code,result=resume()
            assert code==409 and '已变化' in result['error'],result
            (cwd/'newer.flag').unlink()
            assert sum(r['method']=='turn/start' for r in logs(cwd,'request'))==1
            (cwd/'reject.flag').touch()
            code,result=resume()
            assert code==409 and 'fixture rejected' in result['error'],result
            (cwd/'reject.flag').unlink()
            assert row(session)['chatgptNativeReceipt']==state['chatgptNativeReceipt']
            code,result=resume()
            assert code==200 and result.get('resumed') is True,result
            settled(session,'failed')
            again=row(session)
            assert again['messages'][-1]['body']==state['messages'][-1]['body']
            assert again['chatgptPausedTurn']['id']!=marker['id']
            assert again['chatgptPausedTurn']['phase']=='paused'
            assert resume()[0]==409,'previous pause must not submit the new turn'
            marker=again['chatgptPausedTurn']
            for _ in range(2):
                code,result=resume()
                assert code==200 and result.get('resumed') is True,result
            settled(session)
            starts=logs(cwd,'turn/start')
            assert len(starts)==3 and starts[0]['text']==original
            assert all('从中断处继续' in r['text'] and r['imageCount']==0 for r in starts[1:])
            assert message_count(session,'user',original)==1
            assert row(session)['chatgptThreadId']==state['chatgptThreadId']
            assert row(session)['chatgptPausedTurn']['phase']=='resumed'
            return {'sameThread':True,'resubmittedOriginal':False,'quotaPauses':2,'continuationsPerPause':1}
        checked('quota resume button rechecks limits and sends one continuation per pause',quota_resume_button)
        report['passed']=all(check['passed'] for check in report['checks'])
        if not report['passed']:
            raise AssertionError(str(sum(not check['passed'] for check in report['checks']))+' protocol fault checks failed')
    except BaseException as error:
        report['error']=type(error).__name__+':'+str(error)
        report['traceback']=traceback.format_exc()
        raise
    finally:
        try:
            if host and (os.name=='nt' or sys.platform=='darwin') and host.process.poll() is None:
                # A GUI exit now deliberately leaves the independent SDK alive
                # for reconnection. Retire only SDKs created by this fixture run.
                children=set()
                for log in output.glob('*/sdk.jsonl'):
                    entries=logs(log.parent)
                    owned=[r for r in entries if r['event'] in ('startup','private-mcp-start') and process_alive(r['pid'])]
                    for sid in {r['binding'] for r in owned}:
                        host.call('delete',sessionId=sid)
                    children.update(r['pid'] for r in owned)
                helper.wait_until(lambda:all(not process_alive(pid) for pid in children),timeout=18,label='all owned fixture processes exit')
        except Exception as error:
            report.update(passed=False,cleanupError=str(error))
            raise
        finally:
            if host:
                host.close();report['hostExited']=host.process.poll() is not None
            if outgoing_bundle.exists() and all(exe != first_binary for _, exe in macos_processes().values()):
                shutil.rmtree(outgoing_bundle)
            (output/'result.json').write_text(json.dumps(report,ensure_ascii=False,indent=2),encoding='utf-8')
            print(json.dumps({'passed':report['passed'],'checks':len(report['checks']),'output':str(output)},ensure_ascii=True),flush=True)
    return report


if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary',required=True)
    parser.add_argument('--node')
    parser.add_argument('--case', default='', help='Run only checks whose name contains this text')
    parser.add_argument('--restart-offline-seconds',type=int,default=0,help='Hold the fixture client offline before restarting it')
    parser.add_argument('--output',default='.linger-recon/dual-transport-implementation/fault-tests')
    parsed=parser.parse_args()
    try:run(parsed)
    except Exception as error:
        print(type(error).__name__+': '+str(error),file=sys.stderr)
        sys.exit(1)
