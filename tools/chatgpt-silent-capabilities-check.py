"""Read-only capability discovery for an independent native app-server; zero turns."""
import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import sys
import tomllib


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--executable', required=True)
    parser.add_argument('--out', required=True)
    args = parser.parse_args()
    out = Path(args.out).resolve()
    out.mkdir(parents=True, exist_ok=True)
    module_path = Path(__file__).with_name('chatgpt-silent-compat-check.py')
    spec = importlib.util.spec_from_file_location('silent_compat', module_path)
    compat = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(compat)
    home = Path(os.environ.get('CODEX_HOME', str(Path.home()/'.codex')))
    tracked = [home/'config.toml', home/'auth.json']
    before = [compat.digest(p) for p in tracked]
    config = tomllib.loads(tracked[0].read_text(encoding='utf-8'))
    overrides = ['project_doc_max_bytes=0', 'notify=[]', 'features.hooks=false',
        'features.apps=true', 'features.plugins=true', 'features.skip_host_skill_discovery=false']
    for name in config.get('mcp_servers', {}):
        if not name.replace('_','').replace('-','').isalnum():
            raise ValueError('invalid MCP identifier')
        overrides.append('mcp_servers.'+name+'.enabled=false')
    report = {'modelTurnsStarted': 0, 'desktopOperations': 0, 'checks': {},
              'limitations': ['Discovery only; connector actions and browser/computer-use host routing are not invoked.']}
    rpc = None
    try:
        rpc = compat.Rpc(args.executable, out, overrides)
        for method, params in [
            ('project/list', {'limit':100}),
            ('skills/list', {'cwds':[str(Path.cwd())], 'forceReload':False}),
            ('plugin/installed', {'cwds':[str(Path.cwd())]}),
            ('app/list', {'limit':100, 'forceRefetch':False}),
            ('app/installed', {'forceRefresh':False}),
        ]:
            try:
                value = rpc.request(method, params, timeout=30)
                report['checks'][method] = {'success':True, 'responseKeys':list(value)}
                if method == 'project/list':
                    wanted = os.path.normcase(os.path.realpath(Path.cwd()))
                    matched = [p for p in value.get('data',[]) if any(
                        os.path.normcase(os.path.realpath(r['path'])) == wanted for r in p.get('roots',[]))]
                    report['currentProject'] = matched
                elif method == 'skills/list':
                    entries = value.get('data',[])
                    report['skills'] = [{'cwd':v.get('cwd'), 'count':len(v.get('skills',[])),
                        'names':[s.get('name') for s in v.get('skills',[])],
                        'errorCount':len(v.get('errors',[]))} for v in entries]
                elif method == 'plugin/installed':
                    # Keep only names, counts and feature states, not plugin content.
                    report['pluginInstalledShape'] = {key:type(v).__name__ for key,v in value.items()}
                    report['pluginInstalledCounts'] = {key:len(v) for key,v in value.items() if isinstance(v,(list,dict))}
                    report['pluginInstalledDiscovery'] = value
                elif method in ('app/list','app/installed'):
                    report[method] = value
            except Exception as error:
                report['checks'][method] = {'success':False, 'error':str(error)[:400]}
        # A thread-scoped inventory distinguishes installed metadata from live tool routing.
        thread = rpc.request('thread/start', {'cwd':str(out), 'ephemeral':True,
            'permissions':':read-only', 'approvalPolicy':'never',
            'developerInstructions':'Compatibility metadata only. No model turn or tool execution.'})['thread']
        report['ephemeralInventoryThread'] = thread['id']
        try:
            value = rpc.request('mcpServerStatus/list', {'threadId':thread['id'],
                'detail':'toolsAndAuthOnly', 'limit':100}, timeout=40)
            report['liveMcpInventory'] = value
            report['checks']['mcpServerStatus/list'] = {'success':True, 'responseKeys':list(value)}
        except Exception as error:
            report['checks']['mcpServerStatus/list'] = {'success':False, 'error':str(error)[:400]}
        installed = report.get('app/installed',{}).get('apps',[])
        try:
            value = rpc.request('app/read', {'threadId':thread['id'],
                'appIds':[a['id'] for a in installed], 'includeTools':True}, timeout=35)
            report['appReadDiscovery'] = value
            report['checks']['app/read'] = {'success':True,'responseKeys':list(value)}
        except Exception as error:
            report['checks']['app/read'] = {'success':False,'error':str(error)[:400]}
        pages = next((p for m in report.get('pluginInstalledDiscovery',{}).get('marketplaces',[])
            for p in m.get('plugins',[]) if p.get('name')=='pages'),None)
        if pages:
            try:
                value = rpc.request('plugin/skill/read', {'remoteMarketplaceName':'openai-curated-remote',
                    'remotePluginId':pages['remotePluginId'], 'skillName':'write-page'}, timeout=35)
                report['checks']['plugin/skill/read'] = {'success':True,
                    'responseKeys':list(value),'responseBytes':len(json.dumps(value).encode())}
            except Exception as error:
                report['checks']['plugin/skill/read'] = {'success':False,'error':str(error)[:400]}
    finally:
        if rpc:
            rpc.close()
            report['ownedParentExited'] = rpc.process.poll() is not None
        report['configAndAuthUnchanged'] = [compat.digest(p)==v for p,v in zip(tracked,before)]
        (out/'capabilities-result.json').write_text(json.dumps(report,ensure_ascii=False,indent=2),encoding='utf-8')
        print(json.dumps({'checks':report['checks'],'projectMatches':len(report.get('currentProject',[])),
            'skills':report.get('skills'), 'configAndAuthUnchanged':report['configAndAuthUnchanged']},ensure_ascii=False))


if __name__ == '__main__':
    main()
