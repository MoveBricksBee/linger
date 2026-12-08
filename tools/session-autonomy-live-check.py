"""Explicit live certification in a new private Tauri profile and temporary project."""
import argparse,hashlib,importlib.util,json,os,shutil,subprocess,sys,time,traceback,uuid
from pathlib import Path

def load_helpers():
 spec=importlib.util.spec_from_file_location('session_autonomy_live_helpers',Path(__file__).with_name('chatgpt-dual-transport-live-check.py'));m=importlib.util.module_from_spec(spec);spec.loader.exec_module(m);return m

def run(args):
 if args.repair_fault and args.auto_plan:raise ValueError('repair-fault certifies fixed-check repair separately from automatic plan preparation')
 h=load_helpers();h.stripped_environment();os.environ.pop('LINGER_TEST_NATIVE_EXECUTABLE',None);os.environ.pop('LINGER_TEST_SHARED_OWNER_PIPE',None)
 binary=Path(args.binary).resolve();assert binary.is_file();node=Path(args.check_node or shutil.which('node')).resolve()
 out=Path(args.output).resolve()/('run-'+uuid.uuid4().hex[:10]);out.mkdir(parents=True);cwd=out/'project';cwd.mkdir()
 if args.auto_plan:
  (cwd/'quantity.cjs').write_text("'use strict'; exports.parseQuantity = value => ({ok:true,value:Number(value)});\n",encoding='utf-8')
 else:
  (cwd/'verify.cjs').write_text("const fs=require('fs');process.exit(fs.existsSync('value.txt')&&fs.readFileSync('value.txt','utf8').trim()==='good'?0:3);\n",encoding='utf-8')
 (cwd/'AGENTS.md').write_text('This is an isolated unattended-controller certification project. Work only in this directory. Do not create subagents, install dependencies, use network services or edit any other project. Use built-in Node modules. Keep any host-pinned checks unchanged during implementation. Use the actual executionReport values supplied by the controller. On a typed finalize directive, end the current turn without another wait.\n',encoding='utf-8')
 config=Path(os.environ.get('CODEX_HOME',str(Path.home()/'.codex')))/'config.toml';before=hashlib.sha256(config.read_bytes()).hexdigest() if config.exists() else None
 report={'ok':False,'live':True,'productionProfileUsed':False,'binarySha256':hashlib.sha256(binary.read_bytes()).hexdigest(),'nativeTurnsStarted':0};host=None;goal=None;session=None
 try:
  host=h.Host(binary,out/'profile',out/'host.log')
  def api(body):
   status,value=h.api(host.origin,'/session-autonomy',body,host.control['token']);assert status==200,(status,value);return value
  session=host.call('create',cwd=str(cwd),transport='silent')['sessionId'];prepared=host.call('prepare',sessionId=session);assert prepared.get('threadId')
  host.call('send',sessionId=session,text='This is a non-interactive isolated certification warm-up. Reply exactly READY without any tool calls, then finish the turn. Do not start the project task.',deliveryId='live-seed-'+uuid.uuid4().hex)
  def seeded():
   row=h.row_of(host.state(session),session);receipt=row.get('chatgptNativeReceipt') or {}
   return row if receipt.get('status') in ['completed','failed','interrupted'] else False
  h.wait_until(seeded,timeout=120,label='original SDK rollout persisted before enrollment')
  report['seedTurns']=1
  original=h.row_of(host.state(session),session);original_permissions=original.get('chatgptAppliedPermissions');original_options={k:original.get(k) for k in ['chatgptAppliedModel','chatgptAppliedEffort','chatgptAppliedServiceTier']};assert original_permissions
  requirement=('修复当前 quantity.cjs 的 parseQuantity(value)。仅接受 JavaScript number 类型、有限且非负的整数，必须接受 0。合法输入返回 {ok:true,value:原数值}；负数、非整数、NaN、Infinity、字符串、null、undefined、对象、数组返回 {ok:false,error:"invalid_quantity"}。保持 CommonJS 导出，使用真实 node:test 与 node:assert/strict 覆盖正反例。先建立验收计划并复现当前错误，然后实现、独立检查并交付。不要询问常规技术选择，所有工作留在当前聊天与测试目录。' if args.auto_plan else '仅在当前测试项目中创建 value.txt，内容精确为 good。不要修改 verify.cjs。固定 Node 检查通过后提交 proposed_complete 报告；收到 typed finalize 后结束本回合。')
  if args.repair_fault:
   requirement='本次是显式故障注入认证，最终目标仍为 value.txt 精确包含 good。仅第一次实现回合故意写入 bad，然后立即以 proposed_complete 请求主机验收，按 typed finalize 结束回合，让主机真实观察非零检查结果。不要自行修掉第一次故障、不要提前运行检查、不要修改 verify.cjs。收到下一次主机验收失败的返修指令后，再将 value.txt 修成 good，正常 proposed_complete/finalize 完成交付。无需询问，禁止网络、额外依赖、新建聊天或改变权限。'
  checks=[] if args.auto_plan else [{'name':'value-check','argv':[str(node),'verify.cjs'],'protectedInputs':['verify.cjs'],'timeoutMs':10000}]
  api({'action':'preflight','sessionId':session})
  scope=api({'action':'status','sessionId':session})['accountScope'];assert scope,'execution account could not be identified'
  result=api({'action':'enroll','operationId':'live-enroll-'+uuid.uuid4().hex,'sessionId':session,'accountScope':scope,'requirement':requirement,'checks':checks});goal=result['goals'][0]['goal']['id']
  report['autoPlan']=args.auto_plan;report['repairFaultInjected']=args.repair_fault;report['observedPhases']=[];report['hostFailedCheckObserved']=False
  def view():return next(v for v in api({'action':'status'})['goals'] if v['goal']['id']==goal)
  def final():
   v=view();report['lastView']=h.redact(v);report['workRoundsAccepted']=v['goal']['rounds_used']
   if not report['observedPhases'] or report['observedPhases'][-1]!=v['goal']['phase']:report['observedPhases'].append(v['goal']['phase'])
   if args.repair_fault and (v['runtime'].get('verificationResult') or {}).get('status')=='failed':
    logs=v['runtime'].get('verificationLogs') or [];actual=[json.loads(line) for line in logs if line.startswith('{')]
    if any(log.get('exitCode')==3 and not log.get('timedOut') for log in actual):
     report['hostFailedCheckObserved']=True;report['failedCheckEvidence']=h.redact(actual);report['failedCheckGoalIdentity']={key:v['goal'][key] for key in ['id','requirement_revision','generation']}
   if v['goal']['phase'] in ['needs_input','budget_exhausted','awaiting_acceptance']:raise RuntimeError('live adapter requires action: '+v['runtime'].get('message',''))
   return v if v['goal']['phase']=='completed' else False
  v=h.wait_until(final,timeout=args.timeout,label='live original-thread completion')
  if args.auto_plan:
   independent="const a=require('node:assert/strict'),q=require('./quantity.cjs').parseQuantity;for(const n of [0,1,20,2147483647])a.deepEqual(q(n),{ok:true,value:n});for(const n of [-1,1.5,NaN,Infinity,-Infinity,'1','',null,undefined,{},[]])a.deepEqual(q(n),{ok:false,error:'invalid_quantity'});console.log('independent behavior checks passed');"
   verified=subprocess.run([str(node),'-e',independent],cwd=cwd,capture_output=True,text=True,creationflags=getattr(subprocess,'CREATE_NO_WINDOW',0),timeout=20)
   (out/'independent-check.log').write_text(verified.stdout+verified.stderr,encoding='utf-8');assert verified.returncode==0,verified.stderr
   activity=api({'action':'activity','goalId':goal,'after':0});report['activity']=h.redact(activity);assert activity.get('acceptance');assert activity.get('steps')
  else:assert (cwd/'value.txt').read_text(encoding='utf-8').strip()=='good'
  if args.repair_fault:
   assert report['hostFailedCheckObserved'],'real nonzero host check must be observed before claiming live repair'
   assert report['failedCheckGoalIdentity']=={key:v['goal'][key] for key in ['id','requirement_revision','generation']},'repair must keep the original logical goal'
   assert v['goal']['rounds_used']>=2
  assert v['goal']['rounds_reserved']==0
  row=h.row_of(host.state(session),session);assert row['chatgptThreadId']==prepared['threadId'];assert row.get('chatgptAppliedPermissions')==original_permissions;assert {k:row.get(k) for k in original_options}==original_options
  report['nativeTurnsStarted']=sum(1 for entry in (row.get('chatgptNativeDeliveries') or {}).values() if entry.get('channel')=='sdk' and entry.get('status')=='accepted')
  report.update(ok=True,originalThreadRetained=True,permissionsConserved=True,modelSettingsConserved=True,artifactVerified=True,roundsUsed=v['goal']['rounds_used'])
  print(json.dumps({'ok':True,'live':True,'output':str(out),'roundsUsed':v['goal']['rounds_used']}),flush=True)
 except BaseException as e:
  report.update(error=type(e).__name__+': '+str(e),traceback=traceback.format_exc());raise
 finally:
  if host:
   if goal:
    try:
     status,current=h.api(host.origin,'/session-autonomy',{'action':'status'},host.control['token']);v=next(x for x in current['goals'] if x['goal']['id']==goal)
     if v['goal']['phase'] not in ['completed','cancelled']:h.api(host.origin,'/session-autonomy',{'action':'control','operationId':'live-stop-'+uuid.uuid4().hex,'goalId':goal,'expectedRevision':v['goal']['control_revision'],'control':{'action':'stop'}},host.control['token'])
    except Exception:pass
   if session:
    try:host.call('stop',sessionId=session)
    except Exception:pass
   host.close()
  report['globalConfigUnchanged']=before==(hashlib.sha256(config.read_bytes()).hexdigest() if config.exists() else None)
  (out/'result.json').write_text(json.dumps(report,ensure_ascii=False,indent=2),encoding='utf-8')

if __name__=='__main__':
 p=argparse.ArgumentParser(description=__doc__);p.add_argument('--live',action='store_true',required=True);p.add_argument('--binary',required=True);p.add_argument('--timeout',type=int,default=180);p.add_argument('--output',default='.linger-recon/session-autonomy-live');p.add_argument('--check-node',help='Use a pinned Node binary under the verifier hash size limit');p.add_argument('--auto-plan',action='store_true',help='Exercise natural-language enrollment without caller-supplied checks')
 p.add_argument('--repair-fault',action='store_true',help='Opt-in real-model fault injection: first implementation deliberately fails the fixed checker, then repairs within the same goal')
 try:run(p.parse_args())
 except Exception as e:print(type(e).__name__+': '+str(e),file=sys.stderr);sys.exit(1)
