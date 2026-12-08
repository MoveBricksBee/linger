"""Continue a specifically owned acceptance profile after a reviewed approval.

This never approves requests. It reuses completed evidence rather than repeating
real model prompts when manual inspection exceeded the initial harness deadline.
"""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import re
import uuid


def main():
    parser=argparse.ArgumentParser()
    parser.add_argument('--binary',required=True)
    parser.add_argument('--native-executable',required=True)
    parser.add_argument('--run',required=True)
    parser.add_argument('--workflow-only',action='store_true')
    args=parser.parse_args()
    spec=importlib.util.spec_from_file_location('dual_live',Path(__file__).with_name('chatgpt-dual-transport-live-check.py'))
    helper=importlib.util.module_from_spec(spec);spec.loader.exec_module(helper)
    helper.stripped_environment()
    run=Path(args.run).resolve()
    workspace=Path(__file__).resolve().parent.parent
    if not run.is_relative_to(workspace/'.linger-recon'/'dual-transport-implementation'):
        raise ValueError('Only an owned implementation acceptance directory may be continued')
    prior=json.loads((run/'result.json').read_text(encoding='utf-8'))
    if prior.get('productionProfileUsed') is not False or prior.get('ownedHostExited') is not True:
        raise ValueError('The previous owned host must already have exited')
    profile=run/'profile';source=run/'source';session=prior['sessionId']
    saved=json.loads((profile/'sessions.json').read_text(encoding='utf-8'))
    rows=saved if isinstance(saved,list) else saved['sessions']
    row=next(row for row in rows if row.get('id')==session)
    if row.get('chatgptTransport')!='silent' or Path(row['workspace']).resolve()!=source.resolve():
        raise ValueError('The session does not belong to this silent acceptance source')
    threads=helper.owned_thread_ids({'sessions':[row]})
    if not threads or threads!=set(prior.get('ownedNativeThreadIds',[])):
        raise ValueError('Owned thread evidence does not match the saved session')
    expected=re.search(r'RESUME_[0-9a-f]+',next(m['body'] for m in reversed(row['messages'])
        if m.get('role')=='user' and 'silent-native-evidence.txt' in m.get('body',''))).group()
    token=json.loads((profile/'control.json').read_text())['token']
    compat=helper.load_compat()
    home=Path(os.environ.get('CODEX_HOME',str(Path.home()/'.codex')))
    before={name:compat.digest(home/name) for name in ('config.toml','auth.json')}
    report={'productionProfileUsed':False,'priorEvidence':str(run/'result.json'),
        'priorHarnessError':prior.get('error'),'checks':dict(prior['checks']),
        'additionalLogicalSubmissions':0,'ownedNativeThreadIds':sorted(threads)}
    host=None;rpc=None
    try:
        rpc=compat.Rpc(args.native_executable,run,['mcp_servers.linger.enabled=false','features.hooks=false','notify=[]'])
        for thread in threads:rpc.request('thread/unarchive',{'threadId':thread})
        rpc.close();rpc=None
        host=helper.Host(Path(args.binary).resolve(),profile,run/'host-continuation.log',token)
        if not args.workflow_only:
            marker='CONTINUED_'+uuid.uuid4().hex[:10]
            helper.phone_send(host,session,'For this check do not run commands, edit files or request permissions. '
                'Reply '+marker+' through the configured Linger wait_for_user_input tool with followups [] and wait.',queue=False)
            report['additionalLogicalSubmissions']+=1
            helper.wait_until(lambda:helper.assistant_has(host,session,marker),label='resumed owned native answer')
            report['checks']['newProcessResumesNativeHistory']=helper.owned_thread_ids(host.state(session))==threads
            evidence_name='silent-native-evidence.txt'
            report['checks']['realOwnedFileCreated']=(source/evidence_name).read_text(encoding='utf-8').strip()==expected
            decision=json.loads((run/'reviewed-file-decision.json').read_text())
            report['checks']['reviewedRealFileDecisionRoundTrip']=decision['result'].get('ok') is True
            def file_record():
                status,native=host.mobile('/api/mirror/archive',{'composerId':session,'kind':'native','since':0})
                if status!=200:return False
                for step in native.get('steps',[]):
                    for change in step.get('facet',{}).get('files',[]):
                        path=change.get('changePath') or change.get('path','')
                        if path.replace('\\','/').split('/')[-1]==evidence_name:return native,step,path
                return False
            native,step,path=helper.wait_until(file_record,timeout=30,label='real owned file archive')
            (run/'native-archive-continuation.json').write_text(json.dumps(helper.redact(native),ensure_ascii=False,indent=2),encoding='utf-8')
            query={'composerId':session,'kind':'file','bubbleId':step['bubbleId'],'path':path,'revision':step['revision']}
            status,preview=host.mobile('/api/mirror/archive',query)
            report['checks']['realFilePreviewFromBoundNativeRecord']=status==200 and expected in json.dumps(preview)
            stale,_=host.mobile('/api/mirror/archive',{**query,'revision':'stale-revision'})
            unrelated,_=host.mobile('/api/mirror/archive',{**query,'path':'not-in-this-change.txt'})
            report['checks']['filePreviewRejectsStaleOrUnrelatedPath']=stale==400 and unrelated==400
            host.call('stop',sessionId=session)
        target={'engine':'chatgpt','transport':'silent','sessionId':session}
        definition={'schemaVersion':1,'id':'dual-text-test','revision':0,'name':'Dual transport text acceptance',
            'workspace':str(source),'runtimeFiles':[],'verificationCommands':[],
            'limits':{'maxReworks':0,'stepTimeoutMs':120000,'runTimeoutMs':240000},'steps':[
                {'id':'one','name':'First text','role':'text','target':target,'inputs':[],'confirmAfter':False,
                 'instruction':'Return summary DUAL_WORKFLOW_ONE in the required result block. Automated noninteractive job; no tools or file changes.'},
                {'id':'two','name':'Second text','role':'text','target':target,'inputs':['one'],'confirmAfter':False,
                 'instruction':'Use the prior result and return summary DUAL_WORKFLOW_TWO in the required result block. No tools or file changes.'}]}
        status,workflow=helper.api(host.origin,'/workflows',{'action':'start','definition':definition,
            'requirement':'Complete both text steps in the required workflow format. Do not use tools, files or commands.'},host.control['token'])
        if status!=200:raise RuntimeError('silent_workflow_start:'+str(workflow))
        report['additionalLogicalSubmissions']+=1;run_id=workflow['id']
        def workflow_done():
            status,value=helper.api(host.origin,'/workflows',{'action':'get','runId':run_id},host.control['token'])
            if status!=200:raise RuntimeError('workflow_get:'+str(value))
            if value['run'].get('status') in ('succeeded','failed','stopped','needs_input','needs_reconcile','paused'):
                report['workflowFinal']=helper.redact(value);return value['run']
            return False
        final=helper.wait_until(workflow_done,timeout=230,label='real silent two-step workflow')
        report['checks']['silentTwoStepTextWorkflowCompletesWithoutCdp']=final['status']=='succeeded'
    except Exception as error:
        report['error']=type(error).__name__+':'+str(error)[:700]
    finally:
        if host:
            try:
                state=host.state(session)
                (run/'final-state-continuation.json').write_text(json.dumps(helper.redact(state),ensure_ascii=False,indent=2),encoding='utf-8')
                host.call('stop',sessionId=session)
            except Exception:pass
            host.close();report['ownedHostExited']=host.process.poll() is not None
        if rpc:rpc.close()
        rpc=None
        try:
            rpc=compat.Rpc(args.native_executable,run,['mcp_servers.linger.enabled=false','features.hooks=false','notify=[]'])
            report['observedNativeTurns']={};report['ownedNativeThreadsArchived']=[]
            for thread in threads:
                history=rpc.request('thread/turns/list',{'threadId':thread,'limit':100})
                report['observedNativeTurns'][thread]=[{'id':turn.get('id'),'status':turn.get('status')} for turn in history.get('data',[])]
                rpc.request('thread/archive',{'threadId':thread});report['ownedNativeThreadsArchived'].append(thread)
        except Exception as error:report['cleanupError']=str(error)[:400]
        finally:
            if rpc:rpc.close()
        report['configAndAuthUnchanged']={name:compat.digest(home/name)==value for name,value in before.items()}
        report['passed']=all(report['checks'].values()) and 'error' not in report and 'cleanupError' not in report
        result_name='workflow-live-result.json' if args.workflow_only else 'continuation-result.json'
        (run/result_name).write_text(json.dumps(helper.redact(report),ensure_ascii=False,indent=2),encoding='utf-8')
        print(json.dumps(helper.redact(report),ensure_ascii=True))
    raise SystemExit(0 if report['passed'] else 1)


if __name__=='__main__':main()
