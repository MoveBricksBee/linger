"""Zero-model replay of a specifically owned, completed native file specimen."""
import argparse
import hashlib
import importlib.util
import json
from pathlib import Path


def main():
    parser=argparse.ArgumentParser()
    parser.add_argument('--binary',required=True)
    parser.add_argument('--run',required=True)
    parser.add_argument('--output',required=True)
    args=parser.parse_args()
    spec=importlib.util.spec_from_file_location('dual_live',Path(__file__).with_name('chatgpt-dual-transport-live-check.py'))
    h=importlib.util.module_from_spec(spec);spec.loader.exec_module(h);h.stripped_environment()
    run=Path(args.run).resolve();workspace=Path(__file__).resolve().parent.parent
    if not run.is_relative_to(workspace/'.linger-recon'/'dual-transport-implementation'):
        raise ValueError('Only an owned implementation acceptance directory may be replayed')
    prior=json.loads((run/'result.json').read_text(encoding='utf-8'))
    if prior.get('productionProfileUsed') is not False or prior.get('ownedHostExited') is not True:
        raise ValueError('The original owned host must already have exited')
    required=('completeRealPreviewAndExactSingleApproval','nativeTurnActuallyCompleted','exactFileActuallyWritten','finalMarkerPublished')
    if not all(prior.get('checks',{}).get(key) is True for key in required):
        raise ValueError('This replay requires evidence of the completed, reviewed real native patch')
    binary=Path(args.binary).resolve();profile=run/'profile';session=prior['sessionId']
    name='single-native-evidence.txt';nonce=(run/'source'/name).read_text(encoding='utf-8').strip()
    if not nonce.startswith('FILE_') or '\n' in nonce:raise ValueError('Unexpected owned file specimen')
    control=json.loads((profile/'control.json').read_text())
    report={'productionProfileUsed':False,'modelTurnsStarted':0,'originalRealEvidence':str(run/'result.json'),
        'binarySha256':hashlib.sha256(binary.read_bytes()).hexdigest(),'checks':{},'run':str(run)}
    host=None
    try:
        host=h.Host(binary,profile,run/'host-preview-replay.log',control['token'])
        state=host.state(session)
        report['checks']['internalFileRecordsExcludedFromMobileState']='chatgptNativeFileChanges' not in json.dumps(state)
        status,native=host.mobile('/api/mirror/archive',{'composerId':session,'kind':'native','since':0})
        if status!=200:raise RuntimeError('native archive unavailable:'+str(native))
        matches=[(step,change) for step in native.get('steps',[]) for change in step.get('facet',{}).get('files',[])
            if (change.get('changePath') or change.get('path','')).replace('\\','/').split('/')[-1]==name]
        report['checks']['oneExactNativeFileRecord']=len(matches)==1
        if len(matches)!=1:raise AssertionError('Expected one exact native file record')
        step,change=matches[0]
        query={'composerId':session,'kind':'file','bubbleId':step['bubbleId'],
            'path':change.get('changePath') or change['path'],'revision':step['revision']}
        status,body=host.mobile('/api/mirror/archive',query)
        report['filePreview']={'status':status,'body':h.redact(body)}
        report['checks']['realContentPublishedByNativeFileApi']=status==200 and nonce in json.dumps(body)
        report['checks']['completeDiffHasLines']=bool(body.get('lines')) and not body.get('partial',False)
        stale,_=host.mobile('/api/mirror/archive',{**query,'revision':'stale-revision'})
        unrelated,_=host.mobile('/api/mirror/archive',{**query,'path':'not-in-this-change.txt'})
        report['checks']['staleAndUnrelatedPreviewRefused']=stale==400 and unrelated==400
        previous=host.control['token'];host.close();host=None
        host=h.Host(binary,profile,run/'host-preview-replay-restart.log',previous)
        status,restarted=host.mobile('/api/mirror/archive',query)
        report['checks']['filePreviewSurvivesRestart']=status==200 and nonce in json.dumps(restarted)
        report['checks']['internalRecordsStillExcludedAfterRestart']='chatgptNativeFileChanges' not in json.dumps(host.state(session))
    except Exception as error:
        report['error']=type(error).__name__+':'+str(error)[:700]
    finally:
        if host:
            host.close();report['ownedHostExited']=host.process.poll() is not None
        report['passed']=bool(report['checks']) and all(report['checks'].values()) and 'error' not in report
        output=Path(args.output).resolve();output.parent.mkdir(parents=True,exist_ok=True)
        output.write_text(json.dumps(h.redact(report),ensure_ascii=False,indent=2),encoding='utf-8')
        print(json.dumps({key:value for key,value in report.items() if key!='filePreview'},ensure_ascii=True))
    raise SystemExit(0 if report['passed'] else 1)


if __name__=='__main__':main()
