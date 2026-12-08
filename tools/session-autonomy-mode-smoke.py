"""Actual isolated host: fixed replies and goal execution share a send gate; zero real model calls."""
import argparse,importlib.util,json,os,shutil,time,uuid
from pathlib import Path
parser=argparse.ArgumentParser(description=__doc__);parser.add_argument('--binary',required=True);parser.add_argument('--output');args=parser.parse_args()
root=Path(__file__).resolve().parents[1]
def load(name,file):
 spec=importlib.util.spec_from_file_location(name,root/'tools'/file);module=importlib.util.module_from_spec(spec);spec.loader.exec_module(module);return module
h=load('mode_host','chatgpt-dual-transport-live-check.py');f=load('mode_faults','chatgpt-dual-transport-fault-smoke.py');sdk=load('mode_sdk','session-autonomy-host-smoke.py');h.stripped_environment();os.environ['LINGER_TEST_NATIVE_EXECUTABLE']=str(Path(shutil.which('node')).resolve())
base=Path(args.output).resolve() if args.output else root/'.linger-recon';base.mkdir(parents=True,exist_ok=True);out=base/('mode-handoff-'+uuid.uuid4().hex[:8]);out.mkdir();host=None
try:
 host=h.Host(Path(args.binary).resolve(),out/'profile',out/'host.log')
 def api(body):
  body=sdk.with_registration_scope(api, body)
  code,value=h.api(host.origin,'/session-autonomy',body,host.control['token']);assert code==200,(code,value);return value
 code,value=h.api(host.origin,'/session-autonomy/quota-fixture',{'accountId':'fixture-account','userId':'fixture-user-a','refreshAtRead':True,'error':None,'primary':{'usedPercent':0,'resetsAt':0},'secondary':{'usedPercent':0,'resetsAt':0},'rawLimits':{},'limitReason':None},host.control['token']);assert code==200
 project=out/'project';project.mkdir();script=sdk.sdk(f.FAKE_SDK).replace("setTimeout(()=>autoWait(turn,repairing?'proposed_complete':'continue'),100);","releaseTimer=setInterval(()=>{},1000);")
 (project/'app-server').write_text(script,encoding='utf-8');(project/'case.json').write_text('{"mode":"autonomy"}',encoding='utf-8');sid=host.call('create',cwd=str(project),transport='silent')['sessionId'];host.call('send',sessionId=sid,text='seed',deliveryId='mode-seed');h.wait_until(lambda:len(f.logs(project,'terminal'))==1,timeout=15,label='mode seed')
 fixed={'sessionId':sid,'enabled':True,'delaySeconds':60,'maxCount':3,'note':'continue fixture'}
 assert host.mobile('/api/busy-auto',fixed)[0]==200
 api({'action':'enroll','operationId':'mode-enroll','sessionId':sid,'requirement':'Keep original turn running for mode handoff.','checks':[]})
 def view():return next(v for v in api({'action':'status'})['goals'] if v['sessionId']==sid)
 running=h.wait_until(lambda:view() if view()['runtime']['message'].startswith('原回合执行中') else False,timeout=30,label='goal running')
 blocked=host.mobile('/api/busy-auto',fixed);assert blocked[0]==400 and blocked[1]['error']=='autonomy_auto_reply_not_ready',blocked
 before=running['goal'];api({'action':'control','operationId':'mode-to-reply','goalId':before['id'],'expectedRevision':before['control_revision'],'control':{'action':'set_mode','mode':'auto_reply'}})
 ready=h.wait_until(lambda:view() if view()['legacyAutoReplyReady'] else False,timeout=30,label='writer proof before fixed replies')
 assert ready['goal']['rounds_used']==before['rounds_used'];assert host.mobile('/api/busy-auto',fixed)[0]==200
 assert len(f.logs(project,'turn/start'))==2,'mode change never sends an extra model turn'
 api({'action':'control','operationId':'mode-back-goal','goalId':before['id'],'expectedRevision':ready['goal']['control_revision'],'control':{'action':'resume'}})
 resumed=h.wait_until(lambda:view() if view()['goal']['rounds_used']==before['rounds_used']+1 and view()['runtime']['message'].startswith('原回合执行中') else False,timeout=30,label='same goal resumed')
 blocked=host.mobile('/api/busy-auto',fixed);assert blocked[0]==400 and blocked[1]['error']=='autonomy_auto_reply_not_ready',blocked;assert resumed['goal']['id']==before['id'];assert len(f.logs(project,'turn/start'))==3
 result={'ok':True,'modelCalls':0,'fixedReplyBlockedDuringGoal':True,'writerProofBeforeReply':True,'sameGoalAndBudgetPreserved':True,'noDuplicateTurns':True,'output':str(out)};(out/'result.json').write_text(json.dumps(result,indent=2),encoding='utf-8');print(json.dumps(result),flush=True)
finally:
 if host:host.close()
