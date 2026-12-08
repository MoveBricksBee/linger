"""API key/native send regressions with a private fake SDK; no model calls."""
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
    helper = load('api_key_helper', 'chatgpt-dual-transport-live-check.py')
    faults = load('api_key_faults', 'chatgpt-dual-transport-fault-smoke.py')
    helper.stripped_environment()
    os.environ['LINGER_TEST_NATIVE_EXECUTABLE'] = str(Path(shutil.which('node')).resolve())
    output = Path(args.output).resolve() / ('run-' + uuid.uuid4().hex[:8])
    output.mkdir(parents=True)
    anchor = 'case "account/read":reply(r,{account:{type:"chatgpt"},requiresOpenaiAuth:true});break;'
    assert faults.FAKE_SDK.count(anchor) == 1
    sdk = faults.FAKE_SDK.replace(anchor, '''case "account/read":
      reply(r,{account:config.authType?{type:config.authType}:null,requiresOpenaiAuth:true});break;''')
    report = {'passed': False, 'realModelCalls': 0, 'checks': {}}
    host = None
    try:
        host = helper.Host(Path(args.binary).resolve(), output / 'profile', output / 'host.log')
        for label, auth in [('api-key', 'apiKey'), ('subscription', 'chatgpt'), ('signed-out', None)]:
            cwd = output / label
            cwd.mkdir()
            (cwd / 'app-server').write_text(sdk, encoding='utf-8')
            (cwd / 'case.json').write_text(json.dumps({'mode': 'normal', 'authType': auth}), encoding='utf-8')
            sid = host.call('create', cwd=str(cwd), transport='silent')['sessionId']
            body = {'op': 'send', 'sessionId': sid, 'text': label + ' desktop', 'deliveryId': label + '-desktop'}
            status, receipt = helper.api(host.origin, '/chatgpt', body, host.control['token'])
            if auth:
                assert status == 200 and receipt is True, (label, status, receipt)
                helper.wait_until(lambda: helper.assistant_has(host, sid, 'fixture-answer:' + body['text']), timeout=15)
                assert host.call('send', sessionId=sid, text=body['text'], deliveryId=body['deliveryId']) is True
                assert len(faults.logs(cwd, 'turn/start')) == 1, 'retry must not duplicate an accepted turn'
                report['checks'][label + '-desktopAcceptedOnce'] = True
            else:
                assert status >= 400 and '未登录' in receipt.get('error', ''), (status, receipt)
                assert not faults.logs(cwd, 'turn/start')
                report['checks']['signedOutDesktopBlocked'] = True
            status, receipt = host.mobile('/api/reply', {'sessionId': sid, 'text': label + ' phone',
                'requestId': label + '-phone', 'queue': False})
            assert status in (200, 202), receipt
            deadline = time.monotonic() + 15
            while receipt.get('pending') and time.monotonic() < deadline:
                time.sleep(.1)
                status, receipt = host.mobile('/api/reply-status?sessionId=' + sid + '&requestId=' + label + '-phone')
            if auth:
                assert receipt.get('ok') is True and not receipt.get('pending') and not receipt.get('deliveryUnknown'), receipt
                helper.wait_until(lambda: helper.assistant_has(host, sid, 'fixture-answer:' + label + ' phone'), timeout=15)
                assert len(faults.logs(cwd, 'turn/start')) == 2
                report['checks'][label + '-phoneAccepted'] = True
            else:
                assert receipt.get('deliveryRejected') is True and '未登录' in receipt.get('error', ''), receipt
                assert not receipt.get('deliveryUnknown') and not faults.logs(cwd, 'turn/start')
                row = helper.row_of(host.state(sid), sid)
                assert not [m for m in row['messages'] if m['role'] == 'user']
                report['checks']['signedOutPhoneBlockedWithoutUserBubble'] = True
        report['passed'] = True
    except Exception as error:
        report['error'] = str(error)
        raise
    finally:
        if host:
            host.close()
        for path in [output / 'result.json', output.parent / 'result.json']:
            path.write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding='utf-8')
        print(json.dumps(report, ensure_ascii=True), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--binary', default='src-tauri/target/debug/linger.exe')
    parser.add_argument('--output', default='.linger-recon/api-key-auth-20261104/native')
    run(parser.parse_args())
