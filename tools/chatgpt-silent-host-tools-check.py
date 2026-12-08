"""Zero-model, read-only calls through the installed native MCP host routing."""
import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import tomllib


def main():
    parser=argparse.ArgumentParser()
    parser.add_argument('--executable',required=True)
    parser.add_argument('--out',required=True)
    args=parser.parse_args()
    out=Path(args.out).resolve();out.mkdir(parents=True,exist_ok=True)
    spec=importlib.util.spec_from_file_location('compat',Path(__file__).with_name('chatgpt-silent-compat-check.py'))
    compat=importlib.util.module_from_spec(spec);spec.loader.exec_module(compat)
    home=Path(os.environ.get('CODEX_HOME',str(Path.home()/'.codex')))
    before={n:compat.digest(home/n) for n in ('config.toml','auth.json')}
    config=tomllib.loads((home/'config.toml').read_text(encoding='utf-8'))
    overrides=['features.hooks=false','features.apps=true','features.plugins=true',
        'notify=[]','project_doc_max_bytes=0','mcp_servers.linger.enabled=false']
    report={'modelTurnsStarted':0,'productionLingerConnected':False,'checks':{},'calls':{}}
    rpc=None
    try:
        rpc=compat.Rpc(args.executable,out,overrides)
        thread=rpc.request('thread/start',{'cwd':str(out),'ephemeral':True,
            'permissions':':read-only','approvalPolicy':'never',
            'developerInstructions':'Compatibility probe. No model turn and no user data access.'})['thread']['id']
        inventory=rpc.request('mcpServerStatus/list',{'threadId':thread,'detail':'toolsAndAuthOnly','limit':100},timeout=40)
        report['serverToolCounts']={s['name']:len(s.get('tools',{})) for s in inventory.get('data',[])}
        for label,server,tool,arguments,marker in [
            ('connectorRead','codex_apps','search_service.web_run',{'time':[{'utc_offset':'+08:00'}],'response_length':'short'},None),
            ('browserHostStateRead','cua_repl','js',{'code':'await cua.getState();','title':'Read-only browser host compatibility check'},None),
            ('nodeRuntimeArithmetic','node_repl','js',{'code':'nodeRepl.write(12345 * 6789);','title':'Isolated arithmetic compatibility check'},'83810205'),
        ]:
            try:
                value=rpc.request('mcpServer/tool/call',{'threadId':thread,'server':server,'tool':tool,'arguments':arguments},timeout=45)
                encoded=json.dumps(value,ensure_ascii=False)
                report['checks'][label]=not value.get('isError',False) and (marker is None or marker in encoded)
                report['calls'][label]={'isError':value.get('isError',False),'bytes':len(encoded.encode()),
                    'sha256':hashlib.sha256(encoded.encode()).hexdigest(),
                    'contentTypes':[c.get('type') for c in value.get('content',[])]}
                # Keep error details, but no screenshots, unrelated window titles or user data.
                if value.get('isError'):
                    report['calls'][label]['error']=str(value.get('content'))[:500]
            except Exception as error:
                report['checks'][label]=False
                report['calls'][label]={'error':type(error).__name__+':'+str(error)[:500]}
    except Exception as error:
        report['error']=type(error).__name__+':'+str(error)[:500]
    finally:
        if rpc:
            rpc.close();report['ownedParentExited']=rpc.process.poll() is not None
        report['configAndAuthUnchanged']={n:compat.digest(home/n)==v for n,v in before.items()}
        (out/'host-tools-result.json').write_text(json.dumps(report,ensure_ascii=False,indent=2),encoding='utf-8')
        print(json.dumps(report,ensure_ascii=True))


if __name__=='__main__':main()
