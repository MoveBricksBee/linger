"""Temporarily expose one owned archived compatibility thread; read UI, then rearchive."""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import time
import tomllib


def main():
    parser=argparse.ArgumentParser()
    parser.add_argument('--executable',required=True)
    parser.add_argument('--thread-id',required=True)
    parser.add_argument('--out',required=True)
    parser.add_argument('--cwd',help='Temporarily use this cwd for the owned test thread; restored in finally')
    parser.add_argument('--hold-seconds',type=int,default=0)
    args=parser.parse_args()
    out=Path(args.out).resolve();out.mkdir(parents=True,exist_ok=True)
    # Only an ID already recorded by our advanced probe is eligible for mutation.
    evidence_root=Path('.linger-recon/silent-compat-20261027/advanced')
    own_evidence=[]
    for path in evidence_root.glob('*/result.json'):
        text=path.read_text(encoding='utf-8')
        if args.thread_id in text:
            own_evidence.append(str(path))
    if not own_evidence:
        raise ValueError('Thread was not recorded in owned compatibility evidence')
    spec=importlib.util.spec_from_file_location('compat',Path(__file__).with_name('chatgpt-silent-compat-check.py'))
    compat=importlib.util.module_from_spec(spec);spec.loader.exec_module(compat)
    home=Path(os.environ.get('CODEX_HOME',str(Path.home()/'.codex')))
    config=tomllib.loads((home/'config.toml').read_text(encoding='utf-8'))
    before={name:compat.digest(home/name) for name in ('config.toml','auth.json')}
    overrides=['features.hooks=false','notify=[]','project_doc_max_bytes=0']
    for name in config.get('mcp_servers',{}):
        if not name.replace('_','').replace('-','').isalnum(): raise ValueError('Invalid MCP name')
        overrides.append('mcp_servers.'+name+'.enabled=false')
    report={'modelTurnsStarted':0,'threadId':args.thread_id,'ownedEvidence':own_evidence,'checks':{}}
    rpc=None;restore=False;restore_cwd=None
    try:
        rpc=compat.Rpc(args.executable,out,overrides)
        thread=rpc.request('thread/read',{'threadId':args.thread_id,'includeTurns':False})['thread']
        report['threadMetadata']={key:thread.get(key) for key in ('id','cwd','projectId','source','originator','path')}
        if thread.get('projectId'):
            project=rpc.request('project/read',{'projectId':thread['projectId']})
            report['nativeProject']=project
            report['checks']['nativeProjectRead']=True
        archived=rpc.request('thread/list',{'cwd':thread['cwd'],'archived':True,'limit':100})
        was_archived=(any(t.get('id')==args.thread_id for t in archived.get('data',[]))
            or 'archived_sessions' in Path(thread.get('path','')).parts)
        report['wasArchived']=was_archived
        if was_archived:
            # Set restoration intent before the mutation: a dropped reply must not skip cleanup.
            restore=True
            rpc.request('thread/unarchive',{'threadId':args.thread_id})
        if args.cwd:
            restore_cwd=thread['cwd']
            resumed=rpc.request('thread/resume',{'threadId':args.thread_id,'excludeTurns':True,
                'cwd':str(Path(args.cwd).resolve()),'permissions':':read-only','approvalPolicy':'never'})['thread']
            report['resumedCwd']=resumed['cwd']
            thread=resumed
        params={'archived':False,'limit':100}
        if thread.get('projectId'):params['projectId']=thread['projectId']
        else:params['cwd']=thread['cwd']
        listed=rpc.request('thread/list',params)
        report['checks']['nativeProjectThreadList']=any(t.get('id')==args.thread_id for t in listed.get('data',[]))
        for attempt in range(10):
            path=out/('desktop-'+str(attempt)+'.json')
            done=subprocess.run(['node',str(Path(__file__).with_name('chatgpt-silent-desktop-snapshot.cjs')),
                args.thread_id,str(path)],capture_output=True,text=True,encoding='utf-8',timeout=20,
                creationflags=subprocess.CREATE_NO_WINDOW)
            if done.returncode:
                report['desktopProbeError']=done.stderr[-400:];break
            snap=json.loads(path.read_text(encoding='utf-8'))
            report['desktopSnapshot']=snap
            if snap['targetVisible']:break
            time.sleep(.5)
        report['checks']['desktopLiveVisibility']=report.get('desktopSnapshot',{}).get('targetVisible',False)
        if args.hold_seconds:
            (out/'ready.json').write_text(json.dumps({'threadId':args.thread_id,'unarchived':True}),encoding='utf-8')
            time.sleep(min(max(args.hold_seconds,0),30))
    except Exception as error:
        report['error']=type(error).__name__+':'+str(error)[:400]
    finally:
        if rpc:
            if restore_cwd:
                try:
                    restored=rpc.request('thread/settings/update',{'threadId':args.thread_id,'cwd':restore_cwd})
                    report['cwdRestoreAcknowledged']=True
                    # A successful request is not proof of persisted metadata restoration.
                    report['cwdRestoreResponse']=restored
                    report['cwdRestorationRequiresFreshVerification']=True
                except Exception as error:
                    report['cwdRestoreError']=str(error)[:250]
            if restore:
                try:
                    rpc.request('thread/archive',{'threadId':args.thread_id})
                    report['archiveRestored']=True
                except Exception as error:
                    report['archiveRestoreError']=str(error)[:250]
            rpc.close()
            report['ownedParentExited']=rpc.process.poll() is not None
        report['configAndAuthUnchanged']={name:compat.digest(home/name)==value for name,value in before.items()}
        (out/'project-result.json').write_text(json.dumps(report,ensure_ascii=False,indent=2),encoding='utf-8')
        print(json.dumps({key:report.get(key) for key in ('checks','error','archiveRestored','configAndAuthUnchanged')},ensure_ascii=False))
        if 'error' in report or (restore and not report.get('archiveRestored')):raise SystemExit(1)


if __name__=='__main__':main()
