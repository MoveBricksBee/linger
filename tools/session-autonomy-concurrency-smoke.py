"""Actual Tauri/native resource-slot admission with independent projects; zero model calls."""
import argparse,importlib.util,json,os,shutil,sys,time,uuid
from pathlib import Path

def load(name,file):
 spec=importlib.util.spec_from_file_location(name,Path(__file__).with_name(file));m=importlib.util.module_from_spec(spec);spec.loader.exec_module(m);return m

def run(args):
 h=load('parallel_helpers','chatgpt-dual-transport-live-check.py');f=load('parallel_faults','chatgpt-dual-transport-fault-smoke.py');a=load('parallel_sdk','session-autonomy-host-smoke.py');h.stripped_environment();os.environ['LINGER_TEST_NATIVE_EXECUTABLE']=str(Path(shutil.which('node')).resolve())
 out=Path('.linger-recon/session-autonomy-concurrency').resolve()/('run-'+uuid.uuid4().hex[:10]);out.mkdir(parents=True);host=None;report={'ok':False,'modelCalls':0};sessions=[]
 try:
  host=h.Host(Path(args.binary).resolve(),out/'profile',out/'host.log')
  def api(body):
   body=a.with_registration_scope(api, body)
   code,value=h.api(host.origin,'/session-autonomy',body,host.control['token']);assert code==200,(code,value);return value
  code,value=h.api(host.origin,'/session-autonomy/quota-fixture',{'accountId':'fixture-account','userId':'fixture-user-a','refreshAtRead':True,'error':None,'primary':{'usedPercent':0,'resetsAt':0},'secondary':{'usedPercent':0,'resetsAt':0},'rawLimits':{},'limitReason':None},host.control['token']);assert code==200
  script=a.sdk(f.FAKE_SDK);anchor="setTimeout(()=>autoWait(turn,repairing?'proposed_complete':'continue'),100);";assert script.count(anchor)==1
  script=script.replace(anchor,"releaseTimer=setInterval(()=>{if(fs.existsSync(path.join(cwd,'release-autonomy'))){clearInterval(releaseTimer);releaseTimer=null;autoWait(turn,repairing?'proposed_complete':'continue');}},50);")
  projects=[]
  for n in range(3):
   cwd=out/('project-'+str(n));cwd.mkdir();projects.append(cwd);(cwd/'app-server').write_text(script,encoding='utf-8');(cwd/'case.json').write_text('{\"mode\":\"autonomy\"}',encoding='utf-8');(cwd/'verify.cjs').write_text("process.exit(require('fs').readFileSync('value.txt','utf8')==='good'?0:3)",encoding='utf-8')
   sid=host.call('create',cwd=str(cwd),transport='silent')['sessionId'];sessions.append(sid);host.call('send',sessionId=sid,text='seed conversation',deliveryId='parallel-seed-'+str(n));h.wait_until(lambda:len(f.logs(cwd,'terminal'))==1,timeout=20,label='seed '+str(n))
  for n,(sid,cwd) in enumerate(zip(sessions,projects)):
   api({'action':'enroll','operationId':'parallel-'+str(n),'sessionId':sid,'requirement':'Implement value.txt good and pass fixed check.','checks':[{'name':'value','argv':[str(Path(shutil.which('node')).resolve()),'verify.cjs'],'protectedInputs':['verify.cjs'],'timeoutMs':5000}]})
  def counts():return [len(f.logs(p,'turn/start')) for p in projects]
  h.wait_until(lambda:sum(c==2 for c in counts())==2,timeout=35,label='two independent tasks running')
  time.sleep(6);before=counts();assert sorted(before)==[1,2,2],before
  blocked=next(i for i,c in enumerate(before) if c==1);active=next(i for i,c in enumerate(before) if c==2)
  (projects[active]/'release-autonomy').write_text('release',encoding='utf-8')
  # The active task's valid checkpoint releases its segment slot even though
  # its original native turn remains parked and project ownership is retained.
  h.wait_until(lambda:counts()[blocked]==2,timeout=40,label='queued goal receives checkpoint-released slot')
  for project in projects:(project/'release-autonomy').write_text('release',encoding='utf-8')
  def completion():
   views=api({'action':'status'})['goals'];report['lastViews']=h.redact(views)
   if any(v['goal']['phase']=='needs_input' for v in views):raise AssertionError(views)
   return len(views)==3 and all(v['goal']['phase']=='completed' for v in views)
  h.wait_until(completion,timeout=100,label='all independent goals verify and release')
  # Stop a new accepted turn before the periodic observer records its turn ID.
  # The actor must use its trusted delivery ledger, never stop a later human turn.
  (projects[0]/'release-autonomy').unlink();prior=len(f.logs(projects[0],'turn/start'))
  previous=api({'action':'status','sessionId':sessions[0]})['goals'][-1]['goal']['id']
  changed=api({'action':'enroll','operationId':'stop-before-observed','sessionId':sessions[0],'requirement':'New bounded stop certification task.','previousGoalId':previous,'checks':[]})
  g=next(v['goal'] for v in reversed(changed['goals']) if v['sessionId']==sessions[0])
  def new_turn():
   views=api({'action':'status'})['goals'];report['newGoalViews']=h.redact(views)
   if any(v['goal']['id']==g['id'] and v['goal']['phase']=='needs_input' for v in views):raise AssertionError(views)
   return len(f.logs(projects[0],'turn/start'))==prior+1
  h.wait_until(new_turn,timeout=45,label='new goal native turn accepted')
  api({'action':'control','operationId':'stop-new-goal','goalId':g['id'],'expectedRevision':g['control_revision'],'control':{'action':'stop'}})
  rejected=False
  try:host.call('send',sessionId=sessions[0],text='manual race during stop',deliveryId='manual-stop-race')
  except RuntimeError:rejected=True
  def cancelled():return any(v['goal']['id']==g['id'] and v['goal']['phase']=='cancelled' for v in api({'action':'status'})['goals'])
  if not rejected:assert cancelled(),'manual send must wait until stop is confirmed'
  h.wait_until(cancelled,timeout=25,label='explicit stop drains exact accepted controller turn')
  count=len(f.logs(projects[0],'turn/start'));host.call('send',sessionId=sessions[0],text='manual after confirmed stop',deliveryId='manual-after-stop')
  h.wait_until(lambda:len(f.logs(projects[0],'turn/start'))==count+1,timeout=15,label='manual turn after confirmed stop')
  time.sleep(6);assert len(f.logs(projects[0],'turn/start'))==count+1
  report.update(ok=True,configuredConcurrency=2,startsBeforeRelease=before,queuedProject=blocked,queuedStartedAfterRelease=True,acceptedTurnStoppedBeforeObserver=True,manualAfterStopRetained=True)
  print(json.dumps({'ok':True,'modelCalls':0,'output':str(out)}),flush=True)
 except BaseException as error:
  report['error']=type(error).__name__+': '+str(error);raise
 finally:
  if host:
   try:
    for v in api({'action':'status'})['goals']:
     if v['goal']['phase'] not in ['completed','cancelled']:api({'action':'control','operationId':'cleanup-'+v['goal']['id'],'goalId':v['goal']['id'],'expectedRevision':v['goal']['control_revision'],'control':{'action':'stop'}})
   except Exception:pass
   for sid in sessions:
    try:host.call('stop',sessionId=sid)
    except Exception:pass
   host.close()
  (out/'result.json').write_text(json.dumps(report,ensure_ascii=False,indent=2),encoding='utf-8')

if __name__=='__main__':
 p=argparse.ArgumentParser(description=__doc__);p.add_argument('--binary',required=True)
 try:run(p.parse_args())
 except Exception as e:print(type(e).__name__+': '+str(e),file=sys.stderr);sys.exit(1)
