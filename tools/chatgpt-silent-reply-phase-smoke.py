"""Exercise reply phase filtering through a private SDK host and phone state API."""
import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import sys
import time
import uuid


def load(name, filename):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(filename))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def phase_sdk(base):
    anchor = 'if(config.mode==="hold"&&state.turns.length===1){'
    assert base.count(anchor) == 1
    return base.replace(anchor, r'''
        if(config.mode==="reply-phases"){
          const sendItem=(id,phase,text)=>{
            const item={type:"agentMessage",id,text};if(phase!==null)item.phase=phase;
            event("item/started",{turnId:turn.id,item:{...item,text:""}});
            event("item/agentMessage/delta",{turnId:turn.id,itemId:id,delta:text});
            event("item/completed",{turnId:turn.id,item});turn.items.push(item);save();
          };
          sendItem("process","commentary","PROCESS_ONLY: 我先看项目实现");
          sendItem("unknown",null,"UNKNOWN_ONLY");
          log({event:"process-emitted"});
          releaseTimer=setInterval(()=>{
            if(!fs.existsSync(path.join(cwd,"release.flag")))return;
            clearInterval(releaseTimer);releaseTimer=null;
            event("item/started",{turnId:turn.id,item:{type:"agentMessage",id:"final",phase:"final_answer",text:""}});
            event("item/agentMessage/delta",{turnId:turn.id,itemId:"process",delta:"LATE_PROCESS"});
            event("item/agentMessage/delta",{turnId:turn.id,itemId:"final",delta:"FINAL_PART"});
            log({event:"final-part-emitted"});
            releaseTimer=setInterval(()=>{
              if(!fs.existsSync(path.join(cwd,"complete.flag")))return;
              clearInterval(releaseTimer);releaseTimer=null;
              const item={type:"agentMessage",id:"final",phase:"final_answer",text:"FINAL_COMPLETE"};
              turn.items.push(item);event("item/completed",{turnId:turn.id,item});
              sendItem("trailing","commentary","TRAILING_PROCESS");
              turn.status="completed";save();event("turn/completed",{turn:{id:turn.id,status:"completed"}});active=null;
            },40);
          },40);
        }else ''' + anchor)


def run(args):
    helper = load('phase_host', 'chatgpt-dual-transport-live-check.py')
    faults = load('phase_faults', 'chatgpt-dual-transport-fault-smoke.py')
    helper.stripped_environment()
    binary = Path(args.binary).resolve()
    os.environ['LINGER_TEST_NATIVE_EXECUTABLE'] = str(Path(shutil.which('node')).resolve())
    output = Path(args.output).resolve() / ('run-' + uuid.uuid4().hex[:10])
    output.mkdir(parents=True)
    cwd = output / 'workspace'
    cwd.mkdir()
    (cwd / 'app-server').write_text(phase_sdk(faults.FAKE_SDK), encoding='utf-8')
    (cwd / 'case.json').write_text(json.dumps({'mode': 'reply-phases'}), encoding='utf-8')
    report = {'passed': False, 'modelTurnsStarted': 0, 'productionConnections': 0,
              'binarySha256': hashlib.sha256(binary.read_bytes()).hexdigest()}
    host = None
    try:
        host = helper.Host(binary, output / 'profile', output / 'host.log')
        sid = host.call('create', cwd=str(cwd), transport='silent')['sessionId']

        def assistants():
            row = host.state(sid)['activeSession']
            return [m['body'] for m in row['messages'] if m['role'] == 'assistant']

        assert host.call('send', sessionId=sid, text='phase regression') is True
        helper.wait_until(lambda: faults.logs(cwd, 'process-emitted'), timeout=15, label='process events')
        # Keep observing beyond the 100 ms flush interval, including the run-loop flush.
        observed = []
        until = time.monotonic() + 1.2
        while time.monotonic() < until:
            observed.extend(assistants())
            time.sleep(.1)
        report['processStageMessages'] = observed
        assert not observed, 'process text created a chat bubble: ' + str(observed)
        (cwd / 'release.flag').touch()
        helper.wait_until(lambda: assistants() == ['FINAL_PART'], timeout=15, label='final streaming')
        report['streamingMessages'] = assistants()
        (cwd / 'complete.flag').touch()
        helper.wait_until(lambda: host.state(sid)['activeSession'].get('chatgptNativeState') == 'completed',
                          timeout=15, label='final completion')
        assert assistants() == ['FINAL_COMPLETE'], assistants()
        report['finalMessages'] = assistants()
        # A fresh Store load must retain only the final answer.
        profile, token = host.profile, host.control['token']
        host.close()
        host = helper.Host(binary, profile, output / 'reloaded.log', previous_token=token)
        assert assistants() == ['FINAL_COMPLETE'], assistants()
        report['reloadMessages'] = assistants()
        report['passed'] = True
        print('PASS: process excluded, final streamed/completed, trailing process excluded, reload preserved', flush=True)
    except Exception as error:
        report['error'] = str(error)
        raise
    finally:
        if host:
            host.close()
        (output / 'result.json').write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding='utf-8')
        print(json.dumps({'passed': report['passed'], 'output': str(output)}), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', required=True)
    parser.add_argument('--output', default='.linger-recon/silent-reply-phase')
    try:
        run(parser.parse_args())
    except Exception as error:
        print(type(error).__name__ + ': ' + str(error), file=sys.stderr)
        sys.exit(1)
