"""Private SDK regression: final history is complete but its terminal event was lost."""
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
    helper = load('completed_host', 'chatgpt-dual-transport-live-check.py')
    faults = load('completed_faults', 'chatgpt-dual-transport-fault-smoke.py')
    helper.stripped_environment()
    os.environ['LINGER_TEST_NATIVE_EXECUTABLE'] = str(Path(shutil.which('node')).resolve())
    output = Path(args.output).resolve() / ('run-' + uuid.uuid4().hex[:10])
    output.mkdir(parents=True)
    cwd = output / 'workspace'
    cwd.mkdir()
    anchor = 'if(config.mode==="hold"&&state.turns.length===1){'
    assert faults.FAKE_SDK.count(anchor) == 1
    sdk = faults.FAKE_SDK.replace(anchor, '''if(state.turns.length===1){
          const item={type:"agentMessage",id:"final-first",phase:"final_answer",text:"finished answer"};
          turn.items.push(item);save();
          event("item/completed",{turnId:turn.id,item});
          // History completion is released separately. A visible answer alone
          // must never authorize a second live turn.
          releaseTimer=setInterval(()=>{
            if(!fs.existsSync(path.join(cwd,"complete.flag")))return;
            clearInterval(releaseTimer);releaseTimer=null;
            turn.status="completed";active=null;save();log({event:"history-complete"});
          },20);
        }else ''' + anchor)
    (cwd / 'app-server').write_text(sdk, encoding='utf-8')
    (cwd / 'case.json').write_text('{"mode":"missing-terminal"}', encoding='utf-8')
    host = None
    report = {'passed': False, 'productionConnections': 0}
    try:
        host = helper.Host(Path(args.binary).resolve(), output / 'profile', output / 'host.log')
        sid = host.call('create', cwd=str(cwd), transport='silent')['sessionId']
        assert host.call('send', sessionId=sid, text='first', deliveryId='first') is True
        helper.wait_until(lambda: any(m['role'] == 'assistant' for m in host.state(sid)['activeSession']['messages']),
                          timeout=15, label='visible final answer')
        assert host.call('send', sessionId=sid, text='next', deliveryId='next') is False, 'live turn must stay busy'
        assert len(faults.logs(cwd, 'turn/start')) == 1
        (cwd / 'complete.flag').touch()
        helper.wait_until(lambda: faults.logs(cwd, 'history-complete'), timeout=5, label='history terminal')
        started = time.monotonic()
        result = host.call('send', sessionId=sid, text='next', deliveryId='next')
        report['sendMs'] = round((time.monotonic() - started) * 1000)
        assert result is True, f'completed turn still rejected the next empty-queue send: {result}'
        assert host.call('send', sessionId=sid, text='next', deliveryId='next') is True
        assert len(faults.logs(cwd, 'turn/start')) == 2, 'same delivery must not start twice'
        assert not [r for r in faults.logs(cwd, 'request') if r.get('method') == 'turn/interrupt']
        report['passed'] = True
    finally:
        if host:
            host.close()
        (output / 'result.json').write_text(json.dumps(report, indent=2), encoding='utf-8')
        print(json.dumps(report))


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--binary', default='src-tauri/target/debug/linger.exe')
    parser.add_argument('--output', default='.linger-recon/completed-send-20261102/native')
    run(parser.parse_args())
