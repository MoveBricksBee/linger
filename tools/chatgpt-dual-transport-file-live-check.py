"""One owned native patch, with a strict review of the actual approval card.

Only an exact, fully previewed, one-line addition inside this test's fresh source
may be approved. Other requests are rejected. No permissions are broadened.
"""
import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import time
import uuid


def review_change(card,source,name,nonce):
    if card.get('kind')!='file_change' or card.get('previewComplete') is not True or card.get('allowAccept') is not True:
        raise ValueError('The SDK did not supply a complete, approvable file preview')
    if not card.get('previewRevision'):
        raise ValueError('Missing preview revision')
    changes=card.get('changes',[])
    if len(changes)!=1:raise ValueError('Expected exactly one proposed change')
    change=changes[0];kind=change.get('kind',{})
    if not isinstance(kind,dict) or kind.get('type')!='add' or kind.get('move_path'):
        raise ValueError('Only a file addition is authorized by this specimen')
    path=Path(change.get('path',''))
    if not path.is_absolute():path=source/path
    canonical=lambda value:os.path.normcase(str(value.resolve()).removeprefix('\\\\?\\'))
    if canonical(path)!=canonical(source/name):raise ValueError('Proposed path is outside the exact owned target')
    diff=change.get('diff','')
    added=[line[1:] for line in diff.splitlines() if line.startswith('+') and not line.startswith('+++')]
    removed=[line for line in diff.splitlines() if line.startswith('-') and not line.startswith('---')]
    if (added!=[nonce] or removed) and diff.strip()!=nonce:
        raise ValueError('Proposed diff is not the exact single test line')
    return hashlib.sha256(json.dumps(card,sort_keys=True).encode()).hexdigest()


def main():
    parser=argparse.ArgumentParser()
    parser.add_argument('--binary',required=True)
    parser.add_argument('--native-executable',required=True)
    parser.add_argument('--out',required=True)
    args=parser.parse_args()
    spec=importlib.util.spec_from_file_location('dual_live',Path(__file__).with_name('chatgpt-dual-transport-live-check.py'))
    h=importlib.util.module_from_spec(spec);spec.loader.exec_module(h)
    removed=h.stripped_environment();compat=h.load_compat()
    run=Path(args.out).resolve()/('run-'+uuid.uuid4().hex[:10]);source=run/'source';source.mkdir(parents=True)
    (source/'README.txt').write_text('Owned native file approval specimen.\n',encoding='utf-8')
    for command in (['git','init','--quiet',str(source)],['git','-C',str(source),'add','.'],
        ['git','-C',str(source),'-c','user.name=Linger Test','-c','user.email=linger-test@localhost','commit','--quiet','-m','Owned fixture']):
        subprocess.run(command,check=True,stdout=subprocess.DEVNULL,stderr=subprocess.PIPE,creationflags=subprocess.CREATE_NO_WINDOW)
    name='single-native-evidence.txt';nonce='FILE_'+uuid.uuid4().hex[:12]
    home=Path(os.environ.get('CODEX_HOME',str(Path.home()/'.codex')))
    before={key:compat.digest(home/key) for key in ('config.toml','auth.json')}
    report={'productionProfileUsed':False,'checks':{},'logicalSubmissions':0,
        'removedCallerEnvironmentNames':removed,'run':str(run)}
    host=None;session=None;threads=set();handled=set()
    try:
        host=h.Host(Path(args.binary).resolve(),run/'profile',run/'host.log')
        created=host.call('create',cwd=str(source),transport='silent',effort='low')
        session=created['sessionId'];report['sessionId']=session
        prompt=('This is one owned, noninteractive automated file approval check. Use apply_patch to add only '
            +name+' to the current source, containing exactly one line '+nonce+'. No shell commands, '
            'other file changes, permission changes, browser or account operations. If a tool returns '
            'Script running with a cell ID, poll it with wait until complete; do not leave any tool call '
            'pending. After the patch has actually completed, return native final '+nonce+
            ' only. Do not call the interactive Linger waiting tool for this automated job.')
        host.call('send',sessionId=session,text=prompt,deliveryId='file-specimen-'+uuid.uuid4().hex)
        report['logicalSubmissions']=1
        deadline=time.monotonic()+600
        final_state=None
        while time.monotonic()<deadline:
            state=host.state(session);row=h.row_of(state,session) or {}
            threads.update(h.owned_thread_ids(state))
            card=state.get('composerLive',{}).get(session,{}).get('pendingDecision')
            if isinstance(card,dict) and card.get('bubbleId') and card['bubbleId'] not in handled:
                handled.add(card['bubbleId'])
                (run/('decision-'+str(len(handled))+'.json')).write_text(json.dumps(h.redact(card),ensure_ascii=False,indent=2),encoding='utf-8')
                try:
                    if card.get('threadId')!=row.get('chatgptThreadId') or card.get('turnId')!=row.get('chatgptNativeTurnId') or not card.get('itemId'):
                        raise ValueError('The preview is not bound to this exact owned native turn and item')
                    digest=review_change(card,source,name,nonce)
                except ValueError:
                    host.call('decision',sessionId=session,bubbleId=card['bubbleId'],kind=card['kind'],action='reject')
                    report['unreviewableRequestRejected']=True
                    raise
                response=host.call('decision',sessionId=session,bubbleId=card['bubbleId'],kind=card['kind'],action='accept')
                report['reviewedApproval']={'cardSha256':digest,'previewRevision':card['previewRevision'],'response':response}
                report['checks']['completeRealPreviewAndExactSingleApproval']=response.get('ok') is True
            if row.get('chatgptNativeState') in ('failed','interrupted','unknown'):
                raise RuntimeError('native terminal '+str(row.get('chatgptNativeState')))
            if row.get('chatgptNativeState')=='completed':
                final_state=state;break
            time.sleep(.5)
        if final_state is None:raise TimeoutError('native patch turn did not complete')
        row=h.row_of(final_state,session) or {}
        report['checks']['nativeTurnActuallyCompleted']=True
        report['checks']['exactFileActuallyWritten']=(source/name).read_text(encoding='utf-8').strip()==nonce
        report['checks']['finalMarkerPublished']=any(nonce in m.get('body','') for m in row.get('messages',[]) if m.get('role')=='assistant')
        def file_step():
            status,native=host.mobile('/api/mirror/archive',{'composerId':session,'kind':'native','since':0})
            if status!=200:return False
            for step in native.get('steps',[]):
                for change in step.get('facet',{}).get('files',[]):
                    path=change.get('changePath') or change.get('path','')
                    if path.replace('\\','/').split('/')[-1]==name:return native,step,path
            return False
        native,step,path=h.wait_until(file_step,timeout=30,label='completed native FileChange published')
        (run/'native-archive.json').write_text(json.dumps(h.redact(native),ensure_ascii=False,indent=2),encoding='utf-8')
        request={'composerId':session,'kind':'file','bubbleId':step['bubbleId'],'path':path,'revision':step['revision']}
        status,body=host.mobile('/api/mirror/archive',request)
        report['checks']['boundNativeFilePreview']=status==200 and nonce in json.dumps(body)
        stale,_=host.mobile('/api/mirror/archive',{**request,'revision':'stale-revision'})
        unrelated,_=host.mobile('/api/mirror/archive',{**request,'path':'not-in-this-change.txt'})
        report['checks']['previewIsolationPreserved']=stale==400 and unrelated==400
        host.call('stop',sessionId=session);previous=host.control['token'];host.close();host=None
        host=h.Host(Path(args.binary).resolve(),run/'profile',run/'host-restart.log',previous)
        status,persisted=host.mobile('/api/mirror/archive',request)
        report['checks']['filePreviewSurvivesHostRestart']=status==200 and nonce in json.dumps(persisted)
    except Exception as error:
        report['error']=type(error).__name__+':'+str(error)[:700]
    finally:
        if host:
            try:
                state=host.state(session);threads.update(h.owned_thread_ids(state))
                (run/'final-state.json').write_text(json.dumps(h.redact(state),ensure_ascii=False,indent=2),encoding='utf-8')
                if session:host.call('stop',sessionId=session)
            except Exception:pass
            host.close();report['ownedHostExited']=host.process.poll() is not None
        report['ownedNativeThreadIds']=sorted(threads)
        rpc=None
        try:
            rpc=compat.Rpc(args.native_executable,run,['mcp_servers.linger.enabled=false','features.hooks=false','notify=[]'])
            report['observedNativeTurns']={};report['ownedNativeThreadsArchived']=[]
            for thread in threads:
                history=rpc.request('thread/turns/list',{'threadId':thread,'limit':100})
                report['observedNativeTurns'][thread]=[{'id':t.get('id'),'status':t.get('status')} for t in history.get('data',[])]
                rpc.request('thread/archive',{'threadId':thread});report['ownedNativeThreadsArchived'].append(thread)
        except Exception as error:report['cleanupError']=str(error)[:400]
        finally:
            if rpc:rpc.close()
        report['configAndAuthUnchanged']={key:compat.digest(home/key)==value for key,value in before.items()}
        report['passed']=bool(report['checks']) and all(report['checks'].values()) and 'error' not in report and 'cleanupError' not in report
        (run/'result.json').write_text(json.dumps(h.redact(report),ensure_ascii=False,indent=2),encoding='utf-8')
        print(json.dumps(h.redact(report),ensure_ascii=True))
    raise SystemExit(0 if report['passed'] else 1)


if __name__=='__main__':main()
