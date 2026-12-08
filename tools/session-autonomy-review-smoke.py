"""Regression for permanent-error cleanup and ignored-deliverable manual acceptance; zero model calls."""

import importlib.util,json,os,shutil,time,uuid
from pathlib import Path
import argparse
parser=argparse.ArgumentParser(description=__doc__);parser.add_argument('--binary',required=True);args=parser.parse_args()
repo=Path(__file__).resolve().parents[1]
def load(name,file):
 spec=importlib.util.spec_from_file_location(name,repo/'tools'/file);m=importlib.util.module_from_spec(spec);spec.loader.exec_module(m);return m
h=load('review_helpers','chatgpt-dual-transport-live-check.py');f=load('review_faults','chatgpt-dual-transport-fault-smoke.py');a=load('review_sdk','session-autonomy-host-smoke.py');h.stripped_environment();os.environ['LINGER_TEST_NATIVE_EXECUTABLE']=str(Path(shutil.which('node')).resolve())
out=repo/'.linger-recon'/('review-fixes-'+uuid.uuid4().hex[:8]);out.mkdir();host=None;result={'ok':False,'modelCalls':0}
try:
 host=h.Host(Path(args.binary).resolve(),out/'profile',out/'host.log')
 def api(body):
  body=a.with_registration_scope(api, body)
  code,value=h.api(host.origin,'/session-autonomy',body,host.control['token']);assert code==200,(code,value);return value
 code,value=h.api(host.origin,'/session-autonomy/quota-fixture',{'accountId':'fixture-account','userId':'fixture-user-a','refreshAtRead':True,'error':None,'primary':{'usedPercent':0,'resetsAt':0},'secondary':{'usedPercent':0,'resetsAt':0},'rawLimits':{},'limitReason':None},host.control['token']);assert code==200
 api({'action':'concurrency','value':1})
 script=a.sdk(f.FAKE_SDK);script=script.replace("setTimeout(()=>autoWait(turn,repairing?'proposed_complete':'continue'),100);","releaseTimer=setInterval(()=>{},1000);")
 needle="if(p.threadId&&p.threadId!==state.thread){";assert script.count(needle)==1
 script=script.replace(needle,"if(fs.existsSync(path.join(cwd,'permanent-probe-error'))){emit({id:r.id,error:{code:-32000,message:'permission revoked fixture'}});break;}\n "+needle)
 rows=[]
 for i in range(2):
  project=out/('project-'+str(i));project.mkdir();(project/'app-server').write_text(script,encoding='utf-8');(project/'case.json').write_text('{"mode":"autonomy"}',encoding='utf-8');sid=host.call('create',cwd=str(project),transport='silent')['sessionId'];host.call('send',sessionId=sid,text='seed',deliveryId='review-seed-'+str(i));h.wait_until(lambda:len(f.logs(project,'terminal'))==1,timeout=15,label='seed');rows.append((sid,project))
 def enroll(i):return api({'action':'enroll','operationId':'review-'+str(i),'sessionId':rows[i][0],'requirement':'Hold native turn for review fixture.','checks':[]})
 def view(i):return next(v for v in api({'action':'status'})['goals'] if v['sessionId']==rows[i][0])
 enroll(0);h.wait_until(lambda:view(0)['runtime']['message'].startswith('原回合执行中'),timeout=30,label='first observed running')
 tracked=view(0)
 (rows[0][1]/'permanent-probe-error').write_text('true',encoding='utf-8');failed=h.wait_until(lambda:view(0) if view(0)['goal']['phase']=='needs_input' else False,timeout=20,label='permanent probe error')
 enroll(1);h.wait_until(lambda:view(1)['goal']['phase']=='running' and view(1)['goal']['rounds_used']==1,timeout=30,label='second receives released model slot')
 before=view(0);time.sleep(12);after=view(0);second=view(1);native=h.row_of(host.state(rows[0][0]),rows[0][0]);
 assert before['goal']['active_ms']>=tracked['goal']['active_ms']
 assert before['goal']['active_ms']==after['goal']['active_ms'],'stopped wait must not consume effective time'
 assert native.get('chatgptNativeState') not in ['running','sending'],'failed owner must be stopped'
 assert len(f.logs(rows[0][1],'turn/start'))==2,'failed goal must not resample'

 result={'firstPhase':after['goal']['phase'],'activeMsBefore':before['goal']['active_ms'],'activeMsAfter':after['goal']['active_ms'],'nativeState':native.get('chatgptNativeState'),'nativeReceiptStatus':(native.get('chatgptNativeReceipt')or{}).get('status'),'secondPhase':second['goal']['phase'],'secondRoundsUsed':second['goal']['rounds_used'],'output':str(out)}

 # Corrupt an archived input while another controlled turn is active. Cleanup
 # must run before fallible input validation, otherwise the failure loops forever.
 import sqlite3
 connection=sqlite3.connect(out/'profile/session_autonomy.db');binding=json.loads(connection.execute('SELECT body FROM bindings WHERE goal=?',(second['goal']['id'],)).fetchone()[0]);connection.close()
 (out/'profile'/binding['artifacts'][0]['relativePath']).write_bytes(b'corrupt review fixture input')
 h.wait_until(lambda:view(1)['goal']['phase']=='needs_input',timeout=30,label='corrupt input still drains its writer')
 input_native=h.row_of(host.state(rows[1][0]),rows[1][0]);assert input_native.get('chatgptNativeState') not in ['running','sending'];result['inputFailureDrained']=True
 # Drain the second private fixture before checking a separate manual deliverable.
 g=second['goal'];api({'action':'control','operationId':'stop-second','goalId':g['id'],'expectedRevision':g['control_revision'],'control':{'action':'stop'}})
 h.wait_until(lambda:view(1)['goal']['phase']=='cancelled',timeout=25,label='second fixture drains')
 project=out/'manual';project.mkdir();import subprocess
 subprocess.run(['git','init','--quiet'],cwd=project,check=True,creationflags=getattr(subprocess,'CREATE_NO_WINDOW',0));(project/'.gitignore').write_text('dist/\n',encoding='utf-8')
 manual=a.sdk(f.FAKE_SDK);needle="const repairing=text.includes('上次主机验收失败');";assert needle in manual
 manual=manual.replace(needle,"fs.mkdirSync(path.join(cwd,'dist'),{recursive:true});fs.writeFileSync(path.join(cwd,'dist/result.txt'),'original');"+needle).replace("repairing?'proposed_complete':'continue'","'proposed_complete'")
 (project/'app-server').write_text(manual,encoding='utf-8');(project/'case.json').write_text('{"mode":"autonomy"}',encoding='utf-8');sid=host.call('create',cwd=str(project),transport='silent')['sessionId'];host.call('send',sessionId=sid,text='seed manual',deliveryId='manual-seed');h.wait_until(lambda:len(f.logs(project,'terminal'))==1,timeout=15,label='manual seed')
 api({'action':'enroll','operationId':'manual-output','sessionId':sid,'requirement':'Deliver dist/result.txt for manual review.','outputs':['dist'],'checks':[]})
 def manual_view():return next(v for v in api({'action':'status'})['goals'] if v['sessionId']==sid)
 waiting=h.wait_until(lambda:manual_view() if manual_view()['goal']['phase']=='awaiting_acceptance' else False,timeout=40,label='manual acceptance checkpoint')
 assert waiting.get('outputs')==['dist'],'configured delivery scope must round-trip through status'
 old=waiting['runtime']['acceptedArtifactHash'];(project/'dist/result.txt').write_text('changed for review',encoding='utf-8')
 code,value=h.api(host.origin,'/session-autonomy',{'action':'control','operationId':'stale-accept','goalId':waiting['goal']['id'],'expectedRevision':waiting['goal']['control_revision'],'control':{'action':'accept','artifact_hash':old}},host.control['token']);assert code==409,(code,value)
 api({'action':'control','operationId':'recheck-output','goalId':waiting['goal']['id'],'expectedRevision':waiting['goal']['control_revision'],'control':{'action':'recheck'}})
 renewed=h.wait_until(lambda:manual_view() if manual_view()['goal']['phase']=='awaiting_acceptance' and manual_view()['goal']['control_revision']>waiting['goal']['control_revision'] else False,timeout=35,label='changed output rechecked')
 assert renewed['runtime']['acceptedArtifactHash']!=old;assert renewed['goal']['rounds_used']==waiting['goal']['rounds_used']
 api({'action':'control','operationId':'fresh-accept','goalId':renewed['goal']['id'],'expectedRevision':renewed['goal']['control_revision'],'control':{'action':'accept','artifact_hash':renewed['runtime']['acceptedArtifactHash']}})
 assert manual_view()['goal']['phase']=='completed'
 result.update(ok=True,modelCalls=0,permanentFailureDrained=True,otherGoalContinued=True,staleIgnoredArtifactRejected=True,recheckPreservedBudget=True)
 (out/'result.json').write_text(json.dumps(result,ensure_ascii=False,indent=2),encoding='utf-8');print(json.dumps(result,ensure_ascii=False),flush=True)

except BaseException as error:
 import traceback
 result.update(error=type(error).__name__+': '+str(error),traceback=traceback.format_exc(),output=str(out))
 (out/'result.json').write_text(json.dumps(result,ensure_ascii=False,indent=2),encoding='utf-8');raise
finally:
 if host:host.close()
