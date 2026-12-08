"""Real Tauri/native/stdio-MCP/process isolation/SQLite loop; deterministic SDK, zero model calls."""
import argparse,hashlib,importlib.util,json,os,shutil,sys,time,traceback,uuid
from pathlib import Path

def load(name,file):
 spec=importlib.util.spec_from_file_location(name,Path(__file__).with_name(file));m=importlib.util.module_from_spec(spec);spec.loader.exec_module(m);return m

def with_registration_scope(request, body):
 if body.get('action') != 'enroll' or 'accountScope' in body:
  return body
 status = request({'action':'status','sessionId':body['sessionId']})
 assert status['accountScope'], status
 return {**body, 'accountScope':status['accountScope']}

DETACHED_WRITER = r'''
function detachedWriter(kind){
 const fs=require('fs'),path=require('path'),{spawn}=require('child_process');
 const prefix=path.join(path.dirname(process.cwd()),kind+'-'+process.pid);
 const child=spawn(process.execPath,['-e','const fs=require("fs");setInterval(()=>fs.appendFileSync(process.argv[1],"."),30);setTimeout(()=>process.exit(0),30000)',prefix+'.pulse'],{detached:true,windowsHide:true,stdio:'ignore'});
 fs.writeFileSync(prefix+'.pid',String(child.pid));child.unref();return prefix+'.pulse';
}
'''

SDK_ADDITION=r'''
let reportNo=0,autoGoal=null;
let ownerOptions={model:"fixture-model",reasoningEffort:"max",serviceTier:"priority"};
function autoWait(turn,status,acceptancePlan){
 const options={};for(const arg of process.argv){const m=/^mcp_servers\.linger\.(command|args|env\.[^=]+)=(.*)$/.exec(arg);if(m)options[m[1]]=JSON.parse(m[2]);}
 const env={...process.env};for(const[k,v]of Object.entries(options))if(k.startsWith('env.'))env[k.slice(4)]=v;
 if(!mcp){
  mcp=require('child_process').spawn(options.command,options.args,{cwd,env,windowsHide:true,stdio:['pipe','pipe','ignore']});log({event:'private-mcp-start',pid:mcp.pid});
  readline.createInterface({input:mcp.stdout}).on('line',line=>{try{const r=JSON.parse(line);if(!Number.isInteger(r.id)||r.id<9100)return;const envelope=r.result?.structuredContent;const result=envelope?.controller;
   const item=turn.items.find(i=>i.rpcId===r.id);if(item){item.result=r.result;item.status='completed';save();event('item/completed',{turnId:turn.id,item});}
   log({event:'autonomy-control',directive:result?.directive,kind:result?.kind,text:result?.text});
   if(result?.kind!=='controller')throw Error('not typed controller response');
   if(result.directive==='continue')setTimeout(()=>autoWait(turn,'proposed_complete'),60);else if(result.directive==='finalize')finish(turn);
  }catch(e){log({event:'mcp-fixture-error',error:String(e.stack||e)});}});
  mcp.stdin.write(JSON.stringify({jsonrpc:'2.0',id:9001,method:'initialize',params:{protocolVersion:'2024-11-05',capabilities:{},clientInfo:{name:'autonomy-fixture',version:'1'}}})+'\n');
 }
 const report={protocolVersion:1,reportId:crypto.randomUUID(),goalId:autoGoal.id,requirementRevision:autoGoal.revision,generation:autoGoal.generation,stepId:'implementation',status,summary:status==='continue'?'实现完成，准备核对':'原需求已实现，申请主机检查',evidence:['value.txt']};
 if(acceptancePlan){Object.assign(report,{protocolVersion:2,stepId:'prepare',summary:'验收检查已准备，等待主机基线核对',acceptancePlan});}
 const args={message:report.summary,sessionId:binding,executionReport:report,followups:[]},rpcId=9100+(++reportNo);
 const item={type:'mcpToolCall',id:crypto.randomUUID(),server:'linger',tool:'wait_for_user_input',arguments:args,status:'inProgress',rpcId};turn.items.push(item);save();event('item/started',{turnId:turn.id,item});
 mcp.stdin.write(JSON.stringify({jsonrpc:'2.0',id:rpcId,method:'tools/call',params:{name:'wait_for_user_input',arguments:args}})+'\n');log({event:'autonomy-report',status,reportId:report.reportId});
}
'''

def sdk(base):
 changes=[('function mcpWait(turn){',SDK_ADDITION+'\nfunction mcpWait(turn){'),
 ('case "thread/start":case "thread/resume":reply(r,threadResult());break;',r'''case "thread/start":case "thread/resume":
 if(p.threadId&&p.threadId!==state.thread){
  const prior=fs.readdirSync(cwd).filter(name=>/^state-.*\.json$/.test(name)).map(name=>{try{return JSON.parse(fs.readFileSync(path.join(cwd,name),'utf8'));}catch{return null;}}).find(value=>value?.thread===p.threadId);
  if(!prior){emit({id:r.id,error:{code:-32000,message:'no rollout found for thread id '+p.threadId}});break;}state=prior;
 }
 if (p.threadId && p.developerInstructions && fs.existsSync(path.join(cwd,'value.txt'))) {
  ownerOptions={model:p.model||"fixture-default",reasoningEffort:p.config?.model_reasoning_effort||"low",serviceTier:p.serviceTier||"default"};
  log({event:'autonomy-owner-restore',...ownerOptions});
 }
 reply(r,{...threadResult(),...ownerOptions});break;'''),
 ('case "account/read":reply(r,{account:{type:"chatgpt"},requiresOpenaiAuth:true});break;','case "account/read":reply(r,{account:{type:"chatgpt"},requiresOpenaiAuth:true,userId:"fixture-user-a"});break;\ncase "account/rateLimits/read":reply(r,{accountId:"fixture-account",rateLimits:{primary:{usedPercent:0,resetsAt:0},secondary:{usedPercent:0,resetsAt:0}}});break;\ncase "thread/backgroundTerminals/list":reply(r,{data:[],nextCursor:null});break;'),
 ('case "thread/read":reply(r,threadResult());break;',r'''case "thread/read":{
 const target=!p.threadId||p.threadId===state.thread?state:
  fs.readdirSync(cwd).filter(name=>/^state-.*\.json$/.test(name)).map(name=>{try{return JSON.parse(fs.readFileSync(path.join(cwd,name),'utf8'));}catch{return null;}}).find(value=>value?.thread===p.threadId);
 if(!target){emit({id:r.id,error:{code:-32000,message:'no rollout found for thread id '+p.threadId}});break;}
 reply(r,{...threadResult(),thread:{...threadResult().thread,id:target.thread,turns:target.turns}});break;
}'''),
 ('if(config.mode==="hold"&&state.turns.length===1){',r'''if((config.mode==='autonomy'||config.mode==='goal-only')&&text.includes('[Linger 主机托管初始化 protocol v1]')){
 const m=/逻辑goalId=([^，]+)，requirementRevision=(\d+)，generation=(\d+)/.exec(text);if(!m)throw Error('missing controller identity');
 autoGoal={id:m[1],revision:Number(m[2]),generation:Number(m[3])};
 if(config.detachedWriters)detachedWriter('native');
 if(config.quotaInterrupt&&!fs.existsSync(path.join(cwd,'quota-failed.json'))){
  const error={message:'fixture quota exhausted mid-turn',codexErrorInfo:'usageLimitExceeded'};turn.status='failed';turn.error=error;save();fs.writeFileSync(path.join(cwd,'quota-failed.json'),'true');
  event('error',{turnId:turn.id,error,willRetry:false});event('turn/completed',{turn:{id:turn.id,status:'failed',error}});active=null;log({event:'quota-failed',turnId:turn.id});break;
 }
 if(config.mode==='goal-only'){
  if(text.includes('当前为验收准备阶段')){
   fs.writeFileSync(path.join(cwd,'generated-check.cjs'),`const test=require('node:test');const assert=require('node:assert/strict');const fs=require('node:fs');
test('deliverable exists',()=>assert.ok(fs.existsSync('value.txt')));
test('deliverable has the required value',()=>assert.equal(fs.readFileSync('value.txt','utf8'),'good'));`);
   const plan={id:'fixture-plan',outputs:['value.txt'],checks:[{name:'required value',argv:[process.execPath,'--test','generated-check.cjs'],protectedInputs:['generated-check.cjs'],timeoutMs:5000}],
    criteria:[{id:'value-is-good',description:'value.txt contains exactly good',checkNames:['required value']}],
    steps:[{id:'implementation',title:'更新并核对值',dependsOn:[],criterionIds:['value-is-good']}]};
   setTimeout(()=>autoWait(turn,'proposed_complete',plan),100);
  }else{
   if(!text.includes('按冻结的 steps 报告')) throw Error('implementation started without a frozen acceptance plan');
   fs.writeFileSync(path.join(cwd,'value.txt'),'good');
   setTimeout(()=>autoWait(turn,'proposed_complete'),100);
  }
  break;
 }
 const repairing=text.includes('上次主机验收失败');fs.writeFileSync(path.join(cwd,'value.txt'),repairing?'good':'bad');
 event('item/agentMessage/delta',{turnId:turn.id,itemId:'activity-'+turn.id,delta:'new activity'});setTimeout(()=>autoWait(turn,repairing?'proposed_complete':'continue'),100);
 }else if(config.mode==="hold"&&state.turns.length===1){''')]
 for old,new in changes:
  assert base.count(old)==1,'fixture anchor changed: '+old[:80];base=base.replace(old,new)
 return base

def run(args):
 h=load('autonomy_helpers','chatgpt-dual-transport-live-check.py');f=load('autonomy_faults','chatgpt-dual-transport-fault-smoke.py');h.stripped_environment()
 binary=Path(args.binary).resolve();assert binary.is_file();os.environ['LINGER_TEST_NATIVE_EXECUTABLE']=str(Path(shutil.which('node')).resolve())
 out=Path(args.output).resolve()/('run-'+uuid.uuid4().hex[:10]);out.mkdir(parents=True);cwd=out/'workspace';cwd.mkdir()
 os.environ['CODEX_HOME']=str(out/'codex-home')
 (cwd/'app-server').write_text(DETACHED_WRITER+sdk(f.FAKE_SDK),encoding='utf-8')
 (cwd/'case.json').write_text(json.dumps({'mode':'autonomy','quotaInterrupt':args.quota_interrupt,'detachedWriters':args.detached_writers}),encoding='utf-8')
 verify = "const fs=require('fs');const check=()=>process.exit(fs.readFileSync('value.txt','utf8')==='good'?0:3);"
 if args.detached_writers:
  verify = DETACHED_WRITER+verify+"const pulse=detachedWriter('check');const finish=()=>fs.existsSync(pulse)?check():setTimeout(finish,25);"
 else: verify += "const finish=check;"
 if args.first_check_timeout:
  verify += "if(fs.readFileSync('value.txt','utf8')==='good')finish();else setInterval(()=>{},1000);"
 else: verify += "finish();"
 (cwd/'verify.cjs').write_text(verify,encoding='utf-8')
 report={'ok':False,'modelCalls':0,'productionProfileUsed':False,'binarySha256':hashlib.sha256(binary.read_bytes()).hexdigest()};host=None
 try:
  host=h.Host(binary,out/'profile',out/'host.log')
  def request(body):
   body=with_registration_scope(request, body)
   status,v=h.api(host.origin,'/session-autonomy',body,host.control['token']);assert status==200,(status,v);return v
  def quota(used,reset):
   status,v=h.api(host.origin,'/session-autonomy/quota-fixture',{'accountId':'fixture-account','userId':'fixture-user-a','refreshAtRead':True,'error':None,'primary':{'usedPercent':used,'resetsAt':reset},'secondary':{'usedPercent':0,'resetsAt':0},'rawLimits':{},'limitReason':None},host.control['token']);assert status==200,v
  quota(100,int(time.time())+12)
  session=host.call('create',cwd=str(cwd),transport='silent')['sessionId'];host.call('send',sessionId=session,text='seed existing conversation',deliveryId='autonomy-seed')
  h.wait_until(lambda:len(f.logs(cwd,'terminal'))==1,timeout=20,label='existing thread ends');thread=h.row_of(host.state(session),session)['chatgptThreadId']
  check_node=Path(args.check_node or shutil.which('node')).resolve()
  result=request({'action':'enroll','operationId':'enroll-existing','sessionId':session,'requirement':'写入 value.txt 为 good，使用固定检查验证。','checks':[{'name':'value check','argv':[str(check_node),'verify.cjs'],'protectedInputs':['verify.cjs'],'timeoutMs':5000}]});goal=result['goals'][0]['goal']['id']
  def view():return next(v for v in request({'action':'status'})['goals'] if v['goal']['id']==goal)
  def phase(name):
   v=view();report['lastView']=h.redact(v)
   if v['goal']['phase']=='needs_input':raise AssertionError(v)
   return v if v['goal']['phase']==name else False
  waiting=h.wait_until(lambda:phase('waiting_quota'),timeout=25,label='runtime waits quota');assert len(f.logs(cwd,'turn/start'))==1;assert waiting['goal']['rounds_used']==0
  quota(0,0);allowed=time.monotonic()
  if args.quota_interrupt:
   h.wait_until(lambda:len(f.logs(cwd,'quota-failed'))==1,timeout=30,label='accepted original turn fails on quota')
   quota(100,int(time.time())+12)
   stopped=h.wait_until(lambda:phase('waiting_quota'),timeout=20,label='interrupted task waits without resetting budget')
   assert stopped['goal']['rounds_used']==1 and stopped['runtime']['missingReportPrompts']==0,stopped
   token=host.control['token'];profile=host.profile;host.close();host=None;host=h.Host(binary,profile,out/'quota-resumed.log',previous_token=token)
   assert len(f.logs(cwd,'turn/start'))==2
   quota(0,0)
  final=h.wait_until(lambda:phase('completed'),timeout=110,label='continue-finalize-fail-repair-pass-complete')
  expected_rounds=4 if args.quota_interrupt else 3;expected_turns=4 if args.quota_interrupt else 3
  assert final['goal']['rounds_used']==expected_rounds,final;assert final['goal']['rounds_reserved']==0;assert (cwd/'value.txt').read_text()=='good'
  controls=f.logs(cwd,'autonomy-control')
  assert [v['directive'] for v in controls]==['continue','finalize','finalize']
  assert controls[0]['text'].startswith('继续步骤 implementation。剩余 ') and len(controls[0]['text'])<70,controls[0]
  assert len(f.logs(cwd,'turn/start'))==expected_turns;assert h.row_of(host.state(session),session)['chatgptThreadId']==thread
  restored=f.logs(cwd,'autonomy-owner-restore')
  assert restored and all((row['model'],row['reasoningEffort'],row['serviceTier'])==('fixture-model','max','priority') for row in restored),restored
  report['boundModelRestored']=True
  if args.first_check_timeout:
   assert any('"timedOut":true' in v.get('text','') for v in f.logs(cwd,'turn/start')), 'the repair did not receive the check timeout'
   report['verificationTimeoutRecovered'] = True
  if args.detached_writers:
   pulses = list(out.glob('*.pulse'))
   assert sum(p.name.startswith('native-') for p in pulses) >= 2, pulses
   assert sum(p.name.startswith('check-') for p in pulses) == 2, pulses
   observed = {p:p.stat().st_size for p in pulses}
   assert min(observed.values()) > 0
   time.sleep(.4)
   assert all(p.stat().st_size==size for p,size in observed.items()), 'a detached writer survived completed verification'
   report['detachedWritersDrained'] = len(pulses)
  token=host.control['token'];profile=host.profile;host.close();host=None;host=h.Host(binary,profile,out/'resumed.log',previous_token=token)
  quota(0,0)
  status,v=h.api(host.origin,'/session-autonomy',{'action':'status'},host.control['token']);assert status==200;assert v['goals'][0]['goal']['phase']=='completed';time.sleep(3);assert len(f.logs(cwd,'turn/start'))==expected_turns
  report.update(ok=True,goalId=goal,threadId=thread,roundsUsed=expected_rounds,nativeTurns=expected_turns,typedControls=3,quotaInterruptionRecovered=args.quota_interrupt,elapsedAfterQuotaAllowedSeconds=round(time.monotonic()-allowed,2),terminalSurvivedRestart=True);print(json.dumps({'ok':True,'output':str(out),'modelCalls':0}),flush=True)
 except BaseException as e:report.update(error=type(e).__name__+':'+str(e),traceback=traceback.format_exc());raise
 finally:
  if host:host.close()
  (out/'result.json').write_text(json.dumps(report,ensure_ascii=False,indent=2),encoding='utf-8')

if __name__=='__main__':
 p=argparse.ArgumentParser(description=__doc__);p.add_argument('--binary',required=True);p.add_argument('--output',default='.linger-recon/session-autonomy-host');p.add_argument('--quota-interrupt',action='store_true');p.add_argument('--detached-writers',action='store_true');p.add_argument('--first-check-timeout',action='store_true');p.add_argument('--check-node',help='Use a pinned Node binary under the verifier hash size limit')
 try:run(p.parse_args())
 except Exception as e:print(type(e).__name__+': '+str(e),file=sys.stderr);sys.exit(1)
