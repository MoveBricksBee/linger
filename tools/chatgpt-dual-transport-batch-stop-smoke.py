"""Zero-model batch stop of unknown, unaccepted native owners in a fresh profile."""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import shutil
import sys
import traceback
import uuid


def load(name,filename):
    spec=importlib.util.spec_from_file_location(name,Path(__file__).with_name(filename))
    module=importlib.util.module_from_spec(spec);spec.loader.exec_module(module);return module


def run(args):
    helper=load('batch_host_helpers','chatgpt-dual-transport-live-check.py')
    fault=load('batch_sdk_fixture','chatgpt-dual-transport-fault-smoke.py')
    helper.stripped_environment()
    binary=Path(args.binary).resolve();assert binary.is_file()
    node=Path(args.node or shutil.which('node') or '').resolve();assert node.is_file()
    os.environ['LINGER_TEST_NATIVE_EXECUTABLE']=str(node)
    output=Path(args.output).resolve()/('run-'+uuid.uuid4().hex[:10]);output.mkdir(parents=True)
    report={'passed':False,'modelTurnsStarted':0,'productionConnections':0,'checks':[]}
    host=None
    def fixture(name,unknown=True):
        cwd=output/name;cwd.mkdir();(cwd/'app-server').write_text(fault.FAKE_SDK,encoding='utf-8')
        (cwd/'case.json').write_text(json.dumps({'mode':'unknown-alive'}),encoding='utf-8')
        session=host.call('create',cwd=str(cwd),transport='silent')['sessionId']
        if not unknown:return cwd,session,None
        status,value=helper.api(host.origin,'/chatgpt',{'op':'send','sessionId':session,'text':'unknown-'+name,'deliveryId':'batch-'+name},host.control['token'])
        assert status==409,(status,value)
        pid=fault.logs(cwd,'startup')[0]['pid'];assert fault.process_alive(pid)
        state=host.state(session);row=state['activeSession']
        assert row['chatgptNativeReceipt']['status']=='unknown'
        assert not any(m['role']=='user' for m in row['messages']),'fixture must be unaccepted locally'
        assert state['waitSnapshot'].get('sessionRuntimeStatuses',{}).get(session,{}).get('status')!='replying'
        return cwd,session,pid
    def stopped(result,expected):
        assert result.get('ok') is True and not result.get('failed'),result
        ids=[row['sessionId'] for row in result['stopped']]
        assert len(ids)==len(set(ids)) and set(ids)==set(expected),result
    def closed(fixture):
        cwd,session,pid=fixture
        helper.wait_until(lambda:not fault.process_alive(pid),timeout=10,label='batch-stop SDK exit')
        row=host.state(session)['activeSession'];receipt=row['chatgptNativeReceipt']
        assert receipt['status']=='unknown' and receipt['localStopped'] is True,receipt
        assert not host.call('wait_state',sessionId=session).get('pendingWaits')
        assert len(fault.logs(cwd,'turn/start'))==1
        return True
    try:
        host=helper.Host(binary,output/'profile',output/'host.log')
        idle=fixture('idle-draft',unknown=False);first=fixture('all-unknown')
        stopped(host.call('stop_sessions',sessionIds=[]),[first[1]]);closed(first)
        assert not fault.logs(idle[0]),'batch all cannot start the idle draft SDK'
        stopped(host.call('stop_sessions',sessionIds=[first[1],idle[1]]),[])
        report['checks'].append({'name':'stop-all includes unknown unaccepted owner and excludes idle/localStopped','passed':True})
        one=fixture('explicit-one');two=fixture('explicit-two')
        for invalid in ['not-an-array',['']]:
            status,value=helper.api(host.origin,'/chatgpt',{'op':'stop_sessions','sessionIds':invalid},host.control['token'])
            assert status==409,(status,value)
            assert fault.process_alive(one[2]) and fault.process_alive(two[2]),'invalid IDs must never become stop-all'
        stopped(host.call('stop_sessions',sessionIds=[one[1],one[1],idle[1]]),[one[1]]);closed(one)
        assert fault.process_alive(two[2]),'explicit IDs cannot stop an unselected owner'
        report['checks'].append({'name':'explicit unknown IDs are deduplicated and do not stop other owners','passed':True})
        stopped(host.call('stop_sessions'),[two[1]]);closed(two)
        host.call('delete',sessionId=one[1])
        stopped(host.call('stop_sessions',sessionIds=[one[1],first[1],idle[1]]),[])
        assert len(fault.logs(one[0],'startup'))==1 and len(fault.logs(two[0],'startup'))==1
        report['checks'].append({'name':'deleted and already stopped owners stay excluded without native restart','passed':True})
        report['passed']=True
        print('PASS: batch all/explicit unknown owners, idle/stopped/deleted exclusions',flush=True)
    except Exception as error:
        report['error']=type(error).__name__+':'+str(error);report['traceback']=traceback.format_exc();raise
    finally:
        if host:
            try:report['lastState']=helper.redact(host.state())
            except Exception:pass
            host.close();report['hostExited']=host.process.poll() is not None
        (output/'result.json').write_text(json.dumps(report,ensure_ascii=False,indent=2),encoding='utf-8')
        print(json.dumps({'passed':report['passed'],'output':str(output)}),flush=True)


if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__);parser.add_argument('--binary',required=True);parser.add_argument('--node')
    parser.add_argument('--output',default='.linger-recon/dual-transport-implementation/batch-stop-tests')
    try:run(parser.parse_args())
    except Exception as error:
        print(type(error).__name__+': '+str(error),file=sys.stderr);sys.exit(1)
