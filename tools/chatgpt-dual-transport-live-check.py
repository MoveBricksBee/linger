"""Independent dual-transport acceptance; strips the caller's Codex task context.

The preflight is zero-model and never connects the production Linger bridge.
The live mode uses only an explicitly supplied debug binary and a fresh profile.
"""
import argparse
import hashlib
import importlib.util
import json
import os
import signal
from pathlib import Path
import subprocess
import sys
import time
import urllib.error
import urllib.request
import urllib.parse
import uuid


def stripped_environment():
    keep={'CODEX_HOME'}
    removed=[]
    for name in list(os.environ):
        if (name not in keep and name.startswith(('CODEX_', '_CODEX_', 'OPENAI_', 'CHATGPT_', 'MCP_', 'MSB_'))
                or name in ('LINGER_TEST_NATIVE_EXECUTABLE','LINGER_TEST_RESUME_TOKEN')):
            removed.append(name)
            del os.environ[name]
    return sorted(removed)


def load_compat():
    path=Path(__file__).with_name('chatgpt-silent-compat-check.py')
    spec=importlib.util.spec_from_file_location('dual_compat',path)
    module=importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def native_preflight(executable, root, removed):
    compat=load_compat()
    report={'modelTurnsStarted':0,'removedCallerEnvironmentNames':removed,
        'callerContextSanitized':True,'checks':{},'productionBridgeConnected':False}
    home=Path(os.environ.get('CODEX_HOME',str(Path.home()/'.codex')))
    tracked={name:compat.digest(home/name) for name in ('config.toml','auth.json')}
    rpc=None
    try:
        rpc=compat.Rpc(executable,root,['mcp_servers.linger.enabled=false',
            'features.hooks=false','notify=[]','project_doc_max_bytes=0'])
        account=rpc.request('account/read',{'refreshToken':False})
        report['checks']['existingChatgptAccount']=(account.get('account') or {}).get('type')=='chatgpt'
        models=rpc.request('model/list',{'limit':100})
        report['checks']['modelCatalog']=bool(models.get('data'))
        started=rpc.request('thread/start',{'cwd':str(root),'ephemeral':True,
            'permissions':':read-only','approvalPolicy':'never',
            'developerInstructions':'Zero-model metadata compatibility check only.'},timeout=35)
        thread=started['thread']
        report['thread']={name:thread.get(name) for name in ('id','source','originator','cwd','ephemeral')}
        inventory=rpc.request('mcpServerStatus/list',{'threadId':thread['id'],
            'detail':'toolsAndAuthOnly','limit':100},timeout=45)
        report['serverToolCounts']={s['name']:len(s.get('tools',{})) for s in inventory.get('data',[])}
        report['checks']['nativeToolInventory']=bool(inventory.get('data'))
        for label,server,tool,arguments,marker in [
            ('connectorRead','codex_apps','search_service.web_run',{'time':[{'utc_offset':'+08:00'}],'response_length':'short'},None),
            ('nodeArithmetic','node_repl','js',{'code':'nodeRepl.write(12345 * 6789);','title':'Independent native arithmetic probe'},'83810205'),
        ]:
            if not report['serverToolCounts'].get(server):
                report['checks'][label]=False
                report.setdefault('errors',{})[label]='server_has_no_callable_tools'
                continue
            try:
                value=rpc.request('mcpServer/tool/call',{'threadId':thread['id'],
                    'server':server,'tool':tool,'arguments':arguments},timeout=40)
                encoded=json.dumps(value)
                report['checks'][label]=not value.get('isError',False) and (marker is None or marker in encoded)
                report.setdefault('toolReplyHashes',{})[label]=hashlib.sha256(encoded.encode()).hexdigest()
                if value.get('isError'):
                    report.setdefault('errors',{})[label]=str(value.get('content'))[:400]
            except Exception as error:
                report['checks'][label]=False
                report.setdefault('errors',{})[label]=type(error).__name__+':'+str(error)[:300]
    except Exception as error:
        report['error']=type(error).__name__+':'+str(error)[:500]
    finally:
        if rpc:
            rpc.close();report['ownedProcessExited']=rpc.process.poll() is not None
        report['configAndAuthUnchanged']={name:compat.digest(home/name)==value for name,value in tracked.items()}
        report['passed']=bool(report['checks']) and all(report['checks'].values()) and 'error' not in report
        (root/'sanitized-native-preflight.json').write_text(json.dumps(report,ensure_ascii=False,indent=2),encoding='utf-8')
        print(json.dumps(report,ensure_ascii=True))
    return report


def api(origin,path,body=None,token=None,timeout=90):
    headers={'Content-Type':'application/json'}
    if token:headers['Authorization']='Bearer '+token
    request=urllib.request.Request(origin+path,
        data=None if body is None else json.dumps(body).encode(),headers=headers,
        method='GET' if body is None else 'POST')
    try:
        with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(request,timeout=timeout) as response:
            return response.status,json.loads(response.read())
    except urllib.error.HTTPError as error:
        return error.code,json.loads(error.read())


def redact(value):
    if isinstance(value,dict):
        return {key:('<redacted>' if any(s in key.lower() for s in ('token','password','secret')) else redact(item))
                for key,item in value.items()}
    if isinstance(value,list):return [redact(item) for item in value]
    return value


class Host:
    def __init__(self,binary,profile,log,previous_token=None):
        self.profile=profile
        self.log=open(log,'ab')
        env=dict(os.environ)
        env.update(LINGER_CHATGPT_NO_RELAUNCH='1',LINGER_CHATGPT_CDP_PORT='1')
        if previous_token:env['LINGER_TEST_RESUME_TOKEN']=previous_token
        self.process=subprocess.Popen([str(binary),'--workflow-host',str(profile)],
            stdin=subprocess.DEVNULL,stdout=self.log,stderr=self.log,env=env,
            creationflags=getattr(subprocess, 'CREATE_NO_WINDOW', 0),
            start_new_session=os.name != 'nt')
        try:
            deadline=time.monotonic()+90
            while time.monotonic()<deadline:
                path=profile/'control.json'
                if path.exists():
                    try:
                        value=json.loads(path.read_text(encoding='utf-8'))
                        if value.get('pid')==self.process.pid:
                            self.control=value
                            self.origin='http://127.0.0.1:'+str(value['port'])
                            self.phone='http://127.0.0.1:'+str(value['mobilePort'])
                            return
                    except (ValueError,KeyError):pass
                if self.process.poll() is not None:raise RuntimeError('isolated_host_exited_before_ready')
                time.sleep(.15)
            raise TimeoutError('isolated_host_not_ready')
        except BaseException:
            self.close()
            raise

    def call(self,op,**body):
        status,value=api(self.origin,'/chatgpt',{'op':op,**body},self.control['token'])
        if status!=200:raise RuntimeError(op+':'+str(value.get('error',value)))
        return value

    def mobile(self,path,body=None):
        path+=('&' if '?' in path else '?')+'k='+urllib.parse.quote(self.control['token'])
        return api(self.phone,path,body)

    def state(self,session=None):
        status,value=self.mobile('/api/state'+('?view='+urllib.parse.quote(session) if session else ''))
        if status!=200:raise RuntimeError('mobile_state_unavailable')
        return value

    def close(self):
        if self.process.poll() is None:
            if hasattr(self,'control'):
                try:api(self.origin,'/shutdown',{},self.control['token'],timeout=3)
                except Exception:pass
            try:self.process.wait(timeout=12)
            except subprocess.TimeoutExpired:
                # Only this freshly spawned, private-profile host and its children.
                if os.name == 'nt':
                    subprocess.run(['taskkill.exe','/PID',str(self.process.pid),'/T','/F'],
                        stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,
                        creationflags=subprocess.CREATE_NO_WINDOW,timeout=12)
                else:
                    try:os.killpg(self.process.pid,signal.SIGKILL)
                    except ProcessLookupError:pass
                self.process.wait(timeout=5)
        self.log.close()


def wait_until(check,timeout=150,label='condition'):
    deadline=time.monotonic()+timeout
    last=None
    while time.monotonic()<deadline:
        last=check()
        if last:return last
        time.sleep(.6)
    raise TimeoutError(label+' not observed')


def row_of(state,session):
    active=state.get('activeSession')
    if isinstance(active,dict) and active.get('id')==session:return active
    return next((row for row in state.get('sessions',[]) if row.get('id')==session),None)


def assistant_has(host,session,marker):
    state=host.state(session)
    row=row_of(state,session)
    if not row:return False
    return row if any(marker in m.get('body','') for m in row.get('messages',[]) if m.get('role')=='assistant') else False


def phone_send(host,session,text,queue=True,images=None):
    request_id='dual-'+uuid.uuid4().hex
    body={'sessionId':session,'text':text,'queue':queue,'requestId':request_id}
    if images:body['images']=images
    status,value=host.mobile('/api/reply',body)
    if status not in (200,202):raise RuntimeError('phone_reply:'+str(value))
    if value.get('pending'):
        def receipt():
            status,value=host.mobile('/api/reply-status?requestId='+request_id+'&sessionId='+urllib.parse.quote(session))
            if status not in (200,202):raise RuntimeError('phone_receipt:'+str(value))
            return value if not value.get('pending') else False
        value=wait_until(receipt,timeout=100,label='phone receipt')
    if value.get('ok') is False:raise RuntimeError('phone_send_failed:'+str(value))
    return value


def owned_thread_ids(state):
    ids=set()
    rows=list(state.get('sessions',[]))
    if isinstance(state.get('activeSession'),dict):rows.append(state['activeSession'])
    for row in rows:
        if row.get('chatgptTransport')!='silent':continue
        for key in ('chatgptThreadId','pageThreadId'):
            if row.get(key):ids.add(row[key])
    return ids


def host_acceptance(args,out,removed):
    run=out/('run-'+uuid.uuid4().hex[:10]);run.mkdir()
    source=run/'source';source.mkdir()
    (source/'README.txt').write_text('Owned dual-transport acceptance fixture. No user data.\n',encoding='utf-8')
    for command in (['git','init','--quiet',str(source)],['git','-C',str(source),'add','.'],
                    ['git','-C',str(source),'-c','user.name=Linger Test','-c','user.email=linger-test@localhost','commit','--quiet','-m','Owned fixture']):
        subprocess.run(command,check=True,stdout=subprocess.DEVNULL,stderr=subprocess.PIPE,creationflags=subprocess.CREATE_NO_WINDOW)
    profile=run/'profile'
    compat=load_compat()
    home=Path(os.environ.get('CODEX_HOME',str(Path.home()/'.codex')))
    before={name:compat.digest(home/name) for name in ('config.toml','auth.json')}
    report={'live':args.live,'callerContextSanitized':True,'removedCallerEnvironmentNames':removed,
        'productionProfileUsed':False,'checks':{},'submittedTestPrompts':0,'run':str(run)}
    host=None;active=[];threads=set()
    try:
        host=Host(Path(args.binary).resolve(),profile,run/'host.log')
        report['checks']['privateMobileUnauthorizedRejected']=api(host.phone,'/api/state')[0]==401
        before_rows=len(host.state().get('sessions',[]))
        invalid=[]
        for invalid_transport in ('wrong',False,123,{}):
            bad_status,bad=host.mobile('/api/chatgpt/create',{'cwd':str(source),'transport':invalid_transport})
            invalid.append(bad_status>=400 and len(host.state().get('sessions',[]))==before_rows)
        report['checks']['invalidTransportRejected']=all(invalid)
        status,legacy=host.mobile('/api/chatgpt/create',{'cwd':str(source)})
        if status!=200:raise RuntimeError('legacy_create:'+str(legacy))
        legacy_row=row_of(host.state(legacy['sessionId']),legacy['sessionId'])
        report['checks']['defaultRemainsDesktop']=(legacy.get('transport','desktop')=='desktop'
            and legacy_row.get('chatgptTransport','desktop')=='desktop')
        report['checks']['desktopDraftCreatedWithoutCdp']=legacy.get('draft') is True
        status,created=host.mobile('/api/chatgpt/create',{'cwd':str(source),'transport':'silent'})
        if status!=200:raise RuntimeError('silent_create:'+str(created))
        session=created['sessionId'];active.append(session)
        row=row_of(host.state(session),session)
        report['checks']['silentMetadataPersisted']=created.get('transport')=='silent' and row.get('chatgptTransport')=='silent'
        report['sessionId']=session
        empty=host.call('create',cwd=str(source),transport='silent')
        host.call('stop',sessionId=empty['sessionId'])
        report['checks']['emptySilentDraftStops']=True
        if not args.live:return report
        if not all(report['checks'].values()):raise AssertionError('zero-model host smoke failed before model submission')
        host.call('set_model',sessionId=session,effort='low')
        marker='DUAL_'+uuid.uuid4().hex[:12]
        prompt=('This is an owned integration check. Do not access files, shell, browser or other tools. '
            'Identify the attached solid image color. Deliver the exact marker '+marker+' and the color '
            'through the configured linger wait_for_user_input tool; use the bound Linger session and followups []. '
            'After each user reply, deliver its requested marker through that same wait tool again. '
            'No separate final answer is needed for this interactive check.')
        data_url=compat.png_data_url()
        first=phone_send(host,session,prompt,queue=False,images=[{
            'name':'red.png','mimeType':'image/png','data':data_url.split(',',1)[1]}])
        report['submittedTestPrompts']+=1
        report['firstReceipt']=redact(first)
        row=wait_until(lambda:assistant_has(host,session,marker),label='first MCP answer')
        report['checks']['silentRealImageAnswer']=any('red' in m.get('body','').lower() or '红' in m.get('body','')
            for m in row.get('messages',[]) if m.get('role')=='assistant' and marker in m.get('body',''))
        wait_until(lambda:host.call('wait_state',sessionId=session).get('sessionQueueCounts',{}).get(session,0)>0,
            label='real Linger wait binding')
        threads.update(owned_thread_ids(host.state(session)))
        marker2='FOLLOW_'+uuid.uuid4().hex[:10]
        phone_send(host,session,'Use the same Linger wait tool to deliver '+marker2+' only, then wait again.',queue=False)
        report['submittedTestPrompts']+=1
        marker3='QUEUED_'+uuid.uuid4().hex[:10]
        queued=phone_send(host,session,'Deliver '+marker3+' through the same Linger wait tool and wait again.',queue=True)
        report['submittedTestPrompts']+=1
        report['queuedReceipt']=redact(queued)
        wait_until(lambda:assistant_has(host,session,marker2),label='MCP followup answer')
        wait_until(lambda:assistant_has(host,session,marker3),label='phone queue wakeup answer')
        wait_until(lambda:host.call('wait_state',sessionId=session).get('sessionQueueCounts',{}).get(session,0)>0,
            label='wait after queued answer')
        report['checks']['twoMcpFollowups']=True
        report['realQueueWakeupObserved']=bool(queued.get('queued'))
        if not report['realQueueWakeupObserved']:
            report['queueCoverageNote']='The third prompt reached an available wait directly; deterministic queued delivery is checked by the separate fault harness.'
        final_row=row_of(host.state(session),session)
        report['checks']['noDuplicateVisibleAnswers']=all(sum(
            tag in message.get('body','') for message in final_row.get('messages',[])
            if message.get('role')=='assistant')==1 for tag in (marker,marker2,marker3))
        report['checks']['stableSessionAfterFollowups']=row_of(host.state(session),session).get('chatgptTransport')=='silent'
        host.call('stop',sessionId=session)
        wait_until(lambda:host.call('wait_state',sessionId=session).get('sessionQueueCounts',{}).get(session,0)==0,
            timeout=30,label='stopped MCP wait removed')
        report['checks']['stopRemovesOwnedWait']=True
        previous=host.control['token']
        host.close();host=None
        host=Host(Path(args.binary).resolve(),profile,run/'host-restart.log',previous)
        restored=row_of(host.state(session),session)
        report['checks']['silentChoiceAndHistorySurviveRestart']=bool(restored and restored.get('chatgptTransport')=='silent'
            and any(marker3 in m.get('body','') for m in restored.get('messages',[])))
        marker4='RESUME_'+uuid.uuid4().hex[:10]
        evidence_name='silent-native-evidence.txt'
        if args.include_file_check:
            resume_prompt=('For this new controlled turn, create only '+evidence_name+' in the current owned fixture '
                'using apply_patch, with the exact single line '+marker4+'. Await the operation to completion. '
                'Do not run shell commands, edit other files or change permissions. After verifying, '
                'answer '+marker4+' through Linger wait_for_user_input with followups [] and wait again.')
        else:
            resume_prompt=('Do not access files, shell or other tools for this turn. Answer '+marker4+
                ' through Linger wait_for_user_input with followups [] and wait again.')
        phone_send(host,session,resume_prompt,queue=False)
        report['submittedTestPrompts']+=1
        wait_until(lambda:assistant_has(host,session,marker4),label='resumed native conversation')
        threads.update(owned_thread_ids(host.state(session)))
        report['checks']['newProcessResumesNativeHistory']=True
        if args.include_file_check:
            report['checks']['realOwnedFileCreated']=(source/evidence_name).read_text(encoding='utf-8').strip()==marker4
            def file_record():
                status,native=host.mobile('/api/mirror/archive',{'composerId':session,'kind':'native','since':0})
                if status!=200:return False
                for step in native.get('steps',[]):
                    for change in step.get('facet',{}).get('files',[]):
                        path=change.get('changePath') or change.get('path','')
                        if path.replace('\\','/').split('/')[-1]==evidence_name:
                            return native,step,path
                return False
            native,step,change_path=wait_until(file_record,timeout=30,label='real FileChange archive')
            (run/'native-archive.json').write_text(json.dumps(redact(native),ensure_ascii=False,indent=2),encoding='utf-8')
            file_request={'composerId':session,'kind':'file','bubbleId':step['bubbleId'],
                'path':change_path,'revision':step['revision']}
            status,preview=host.mobile('/api/mirror/archive',file_request)
            report['checks']['realFilePreviewFromBoundNativeRecord']=status==200 and marker4 in json.dumps(preview)
            stale_status,_=host.mobile('/api/mirror/archive',{**file_request,'revision':'stale-revision'})
            unrelated_status,_=host.mobile('/api/mirror/archive',{**file_request,'path':'not-in-this-change.txt'})
            report['checks']['filePreviewRejectsStaleOrUnrelatedPath']=stale_status==400 and unrelated_status==400
        host.call('stop',sessionId=session)
        definition={'schemaVersion':1,'id':'dual-text-test','revision':0,'name':'Dual transport text acceptance',
            'workspace':str(source),'runtimeFiles':[],'verificationCommands':[],
            'limits':{'maxReworks':0,'stepTimeoutMs':120000,'runTimeoutMs':240000},
            'steps':[
                {'id':'one','name':'First text','role':'text',
                 'target':{'engine':'chatgpt','transport':'silent','sessionId':session},
                 'instruction':'Return summary DUAL_WORKFLOW_ONE in the required workflow result block. This is an automated noninteractive job.',
                 'inputs':[],'confirmAfter':False},
                {'id':'two','name':'Second text','role':'text',
                 'target':{'engine':'chatgpt','transport':'silent','sessionId':session},
                 'instruction':'Use the prior result and return summary DUAL_WORKFLOW_TWO in the required result block. No file changes.',
                 'inputs':['one'],'confirmAfter':False},
            ]}
        status,workflow=api(host.origin,'/workflows',{'action':'start','definition':definition,
            'requirement':'Complete the two text transport checks exactly as instructed. Do not access or change files or run commands.'},host.control['token'])
        if status!=200:raise RuntimeError('silent_workflow_start:'+str(workflow))
        report['submittedTestPrompts']+=1
        run_id=workflow['id'];report['workflowRunId']=run_id
        def workflow_done():
            status,value=api(host.origin,'/workflows',{'action':'get','runId':run_id},host.control['token'])
            if status!=200:raise RuntimeError('workflow_get:'+str(value))
            run_state=value['run']
            if run_state.get('status') in ('succeeded','failed','stopped','needs_input','needs_reconcile','paused'):
                report['workflowFinal']=redact(value)
                return run_state
            return False
        workflow_final=wait_until(workflow_done,timeout=180,label='silent workflow terminal evidence')
        report['checks']['silentTwoStepTextWorkflowCompletesWithoutCdp']=workflow_final['status']=='succeeded'
        threads.update(owned_thread_ids(host.state()))
    except Exception as error:
        report['error']=type(error).__name__+':'+str(error)[:700]
    finally:
        if host:
            try:
                final=host.state();threads.update(owned_thread_ids(final))
                (run/'final-state.json').write_text(json.dumps(redact(final),ensure_ascii=False,indent=2),encoding='utf-8')
                for session in active:
                    try:host.call('stop',sessionId=session)
                    except Exception:pass
            except Exception:pass
            host.close()
            report['ownedHostExited']=host.process.poll() is not None
        try:
            saved=json.loads((profile/'sessions.json').read_text(encoding='utf-8'))
            threads.update(owned_thread_ids({'sessions':saved if isinstance(saved,list) else saved.get('sessions',[])}))
        except (OSError,ValueError,TypeError):pass
        report['ownedNativeThreadIds']=sorted(threads)
        if threads and args.native_executable:
            rpc=None;archived=[]
            try:
                rpc=compat.Rpc(args.native_executable,run,['mcp_servers.linger.enabled=false','features.hooks=false','notify=[]'])
                report['observedNativeTurns']={}
                for thread in threads:
                    history=rpc.request('thread/turns/list',{'threadId':thread,'limit':100})
                    report['observedNativeTurns'][thread]=[
                        {'id':turn.get('id'),'status':turn.get('status')} for turn in history.get('data',[])]
                    rpc.request('thread/archive',{'threadId':thread},timeout=15);archived.append(thread)
            except Exception as error:
                report['nativeArchiveError']=str(error)[:300]
            finally:
                if rpc:rpc.close()
                report['ownedNativeThreadsArchived']=archived
        report['configAndAuthUnchanged']={name:compat.digest(home/name)==value for name,value in before.items()}
        report['passed']=bool(report['checks']) and all(report['checks'].values()) and 'error' not in report
        (run/'result.json').write_text(json.dumps(redact(report),ensure_ascii=False,indent=2),encoding='utf-8')
        print(json.dumps(redact(report),ensure_ascii=True))
    return report


def main():
    parser=argparse.ArgumentParser()
    parser.add_argument('--native-executable')
    parser.add_argument('--binary')
    parser.add_argument('--out',required=True)
    parser.add_argument('--preflight-only',action='store_true')
    parser.add_argument('--live',action='store_true')
    parser.add_argument('--include-file-check',action='store_true',
        help='Include a file-change check that may require manual review in the owned test session')
    args=parser.parse_args()
    out=Path(args.out).resolve();out.mkdir(parents=True,exist_ok=True)
    removed=stripped_environment()
    if args.preflight_only:
        if not args.native_executable:parser.error('--native-executable is required for preflight')
        result=native_preflight(args.native_executable,out,removed)
        raise SystemExit(0 if result['passed'] else 1)
    if args.live and not args.native_executable:
        parser.error('--native-executable is required for live thread cleanup')
    if not args.binary:parser.error('--binary is required for isolated host acceptance')
    result=host_acceptance(args,out,removed)
    raise SystemExit(0 if result.get('passed') else 1)


if __name__=='__main__':main()
