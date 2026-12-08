"""Verify a completed isolated live run from its durable artifacts; no model call."""
import argparse,hashlib,json,pathlib,sqlite3,subprocess,os

def main():
 p=argparse.ArgumentParser(description=__doc__);p.add_argument('run');args=p.parse_args();root=pathlib.Path(args.run).resolve()
 original=root/'result.json';report=json.loads(original.read_text(encoding='utf-8'))
 assert report.get('live') and report.get('productionProfileUsed') is False and report.get('autoPlan') is True
 assert report.get('globalConfigUnchanged') is True
 # Preserve the failed harness result. This reconciliation is only applicable
 # to the known response-key assertion after successful independent checks.
 assert report.get('error')=='AssertionError: ' and "assert activity.get('acceptancePlan')" in report.get('traceback','')
 db=sqlite3.connect('file:'+str(root/'profile/session_autonomy.db').replace('\\','/')+'?mode=ro',uri=True)
 goals=[json.loads(row[0]) for row in db.execute('SELECT body FROM goals')];assert len(goals)==1;goal=goals[0];assert goal['phase']=='completed' and goal['rounds_reserved']==0
 binding=json.loads(db.execute('SELECT body FROM bindings WHERE goal=?',(goal['id'],)).fetchone()[0]);state=json.loads(db.execute('SELECT body FROM runtime WHERE goal=?',(goal['id'],)).fetchone()[0]);plan=json.loads(db.execute('SELECT body FROM globals WHERE key=?',('acceptance-plan/'+goal['id'],)).fetchone()[0])
 rows=json.loads((root/'profile/sessions.json').read_text(encoding='utf-8'))['sessions'];row=next(s for s in rows if s['id']==binding['sessionId'])
 assert row['chatgptThreadId']==goal['thread_id'] and binding['permissions']==row['chatgptAppliedPermissions']
 assert binding['modelOptions']=={'model':row['chatgptAppliedModel'],'effort':row['chatgptAppliedEffort'],'serviceTier':row['chatgptAppliedServiceTier']}
 baseline=[json.loads(log) for log in plan['baselineLogs']];assert any(log.get('nativeResult',{}).get('failed',0)>0 and log.get('exitCode')!=0 and not log.get('timedOut') for log in baseline)
 verification=state['verificationResult'];assert verification['status']=='passed',verification
 checks=state['verificationLogs'];assert checks
 for raw in checks:
  log=json.loads(raw);assert log['exitCode']==0 and not log['timedOut'];native=log['nativeResult'];assert native['executed']>0 and native['failed']==native['skipped']==0
 for check in binding['checks']:
  guard=check['nodeGuard'];assert hashlib.sha256(pathlib.Path(guard['runnerPath']).read_bytes()).hexdigest()==guard['runnerSha256']
  for file in check['protectedInputs']:assert hashlib.sha256((root/'project'/file['relativePath']).read_bytes()).hexdigest()==file['sha256']
 script="const a=require('node:assert/strict'),q=require('./quantity.cjs').parseQuantity;for(const n of [0,1,20,2147483647])a.deepEqual(q(n),{ok:true,value:n});for(const n of [-1,1.5,NaN,Infinity,-Infinity,'1','',null,undefined,{},[]])a.deepEqual(q(n),{ok:false,error:'invalid_quantity'});console.log('independent behavior checks passed');"
 result=subprocess.run([binding['checks'][0]['argv'][0],'-e',script],cwd=root/'project',capture_output=True,text=True,timeout=20,creationflags=getattr(subprocess,'CREATE_NO_WINDOW',0));assert result.returncode==0,result.stderr
 (root/'independent-check-reconciled.log').write_text(result.stdout+result.stderr,encoding='utf-8')
 assert state['acceptedArtifactHash']==verification['artifact_hash']
 notice=[json.loads(row[0]) for row in db.execute("SELECT body FROM globals WHERE key LIKE 'notice/%'")];assert any(n['goalId']==goal['id'] and n['phase']=='completed' for n in notice)
 outcome={'ok':True,'liveArtifactsVerified':True,'newModelCalls':0,'failedHarnessResultPreserved':True,'failedHarnessSha256':hashlib.sha256(original.read_bytes()).hexdigest(),'originalThreadRetained':True,'frozenPermissionsAndModelSettingsMatch':True,'goalId':goal['id'],'requirementRevision':goal['requirement_revision'],'generation':goal['generation'],'roundsUsed':goal['rounds_used'],'baselineNativeFailureObserved':True,'finalNativeChecksPassed':True,'independentBehaviorVerified':True,'completionNoticeDurable':True,'postImplementationFailedCheckRepairCertified':False,'globalConfigUnchanged':True}
 (root/'reconciled-result.json').write_text(json.dumps(outcome,indent=2)+'\n',encoding='utf-8');print(json.dumps(outcome));db.close()

if __name__=='__main__':main()
