"""Native and phone failure receipts against a private SDK; zero model turns."""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import shutil
import time
import uuid


def load(name, filename):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(filename))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def run(args):
    helper = load('routing_helper', 'chatgpt-dual-transport-live-check.py')
    faults = load('routing_faults', 'chatgpt-dual-transport-fault-smoke.py')
    helper.stripped_environment()
    os.environ['LINGER_TEST_NATIVE_EXECUTABLE'] = str(Path(shutil.which('node')).resolve())
    output = Path(args.output).resolve() / ('run-' + uuid.uuid4().hex[:8])
    cwd = output / 'workspace'
    cwd.mkdir(parents=True)
    anchor = 'case "account/read":reply(r,{account:{type:"chatgpt"},requiresOpenaiAuth:true});break;'
    assert faults.FAKE_SDK.count(anchor) == 1
    sdk = faults.FAKE_SDK.replace(anchor, '''case "account/read":
        if(config.mode==="routing-timeout")emit({id:r.id,error:{code:-32603,message:"workspace routing discovery timed out"}});
        else reply(r,{account:{type:"chatgpt"},requiresOpenaiAuth:true});break;''')
    (cwd / 'app-server').write_text(sdk, encoding='utf-8')
    (cwd / 'case.json').write_text('{"mode":"routing-timeout"}', encoding='utf-8')
    report = {'passed': False, 'productionConnections': 0, 'modelTurns': 0, 'checks': {}}
    host = None
    try:
        host = helper.Host(Path(args.binary).resolve(), output / 'profile', output / 'host.log')
        sid = host.call('create', cwd=str(cwd), transport='silent')['sessionId']
        status, failure = helper.api(host.origin, '/chatgpt',
            {'op': 'send', 'sessionId': sid, 'text': 'desktop message', 'deliveryId': 'routing-desktop'},
            host.control['token'])
        hint = failure.get('error', '')
        assert status >= 400 and '账号工作区连接超时' in hint and '代理节点' in hint, (status, failure)
        assert 'workspace routing discovery timed out' in hint
        assert '[delivery_unknown]' not in hint
        report['error'] = hint
        report['checks']['desktopActionableError'] = True
        status, receipt = host.mobile('/api/reply',
            {'sessionId': sid, 'text': 'phone message', 'requestId': 'routing-phone', 'queue': False})
        assert status in (200, 202), receipt
        deadline = time.monotonic() + 15
        while receipt.get('pending') and time.monotonic() < deadline:
            time.sleep(.1)
            status, receipt = host.mobile('/api/reply-status?sessionId=' + sid + '&requestId=routing-phone')
        assert receipt.get('deliveryRejected') is True and receipt.get('error') == hint, receipt
        assert not receipt.get('deliveryUnknown'), receipt
        report['checks']['phoneKeepsExactFailure'] = True
        row = helper.row_of(host.state(sid), sid)
        assert not [m for m in row['messages'] if m['role'] == 'user']
        assert not faults.logs(cwd, 'turn/start')
        report['checks']['failureStartsNoTurnOrUserBubble'] = True
        (cwd / 'case.json').write_text('{"mode":"normal"}', encoding='utf-8')
        assert host.call('send', sessionId=sid, text='recovered message', deliveryId='routing-recovered') is True
        assert host.call('send', sessionId=sid, text='recovered message', deliveryId='routing-recovered') is True
        assert len(faults.logs(cwd, 'turn/start')) == 1
        report['checks']['manualRetryAfterRecoveryAcceptedOnce'] = True
        report['passed'] = True
    finally:
        if host:
            host.close()
        output.parent.mkdir(parents=True, exist_ok=True)
        (output / 'result.json').write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding='utf-8')
        (output.parent / 'result.json').write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding='utf-8')
        if report.get('error'):
            (output.parent / 'error.txt').write_text(report['error'], encoding='utf-8')
        print(json.dumps(report, ensure_ascii=True), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--binary', default='src-tauri/target/debug/linger.exe')
    parser.add_argument('--output', default='.linger-recon/workspace-routing-hint-20261103/native')
    run(parser.parse_args())
