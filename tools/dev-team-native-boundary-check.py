"""Known owned canaries via the installed engine. No model turn or user-project execution."""
import argparse
import json
from pathlib import Path
import shutil
import tempfile
import time
from dev_team_native_rpc import NativeRpc


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--executable', required=True)
    parser.add_argument('--profiles', action='store_true')
    parser.add_argument('--loopback', action='store_true')
    args = parser.parse_args()
    root = Path(tempfile.mkdtemp(prefix='linger-native-boundary-')).resolve()
    work = root / 'candidate'
    work.mkdir()
    outside = root / 'outside-canary.txt'
    outside.write_text('owned-control-canary', encoding='utf-8')
    tools=root/'tools';tools.mkdir();node=tools/'node.exe';shutil.copyfile(Path(shutil.which('node')).resolve(),node);node=str(node)
    report = {'root': str(root), 'certified': False, 'modelTurns': 0, 'checks': {}}
    overrides=[]
    if args.profiles:
        def toml(value):
            if isinstance(value,dict): return '{'+','.join(json.dumps(k)+'='+toml(v) for k,v in value.items())+'}'
            if isinstance(value,bool): return 'true' if value else 'false'
            return json.dumps(value)
        profiles={}
        for name in ['team_readonly','team_writer']:
            filesystem={':minimal':'read',str(tools).replace('\\','/'):'read',str(work).replace('\\','/'):'write' if name=='team_writer' else 'read'}
            profiles[name]={'filesystem':filesystem,'network':{'enabled':False}}
            if name=='team_writer':profiles[name]['extends']=':workspace';filesystem[':root']='deny'
        if args.loopback:
            profiles['team_fixture']={'extends':':workspace','filesystem':dict(profiles['team_writer']['filesystem']),'network':{'enabled':True,'allow_local_binding':True,'allow_upstream_proxy':False,'domains':{'127.0.0.1':'allow','localhost':'allow'},'proxy_url':'http://127.0.0.1:0','socks_url':'http://127.0.0.1:0'}}
        overrides=['windows.sandbox="mxc"','default_permissions='+json.dumps('team_fixture' if args.loopback else 'team_readonly'),'permissions='+toml(profiles)]
        if args.loopback:overrides.append('features.network_proxy=true')
        overrides += ['shell_environment_policy.inherit="core"','shell_environment_policy.exclude=["*TOKEN*","*SECRET*","*KEY*"]']
    try:
        with NativeRpc(args.executable,overrides,experimental=args.profiles,env_extra={"LINGER_FAKE_SECRET":"OWNED_FAKE_CANARY"}) as client:
            account = client.request('account/read', {'refreshToken': False})
            report['chatgptAccountObserved'] = (account.get('account') or {}).get('type') == 'chatgpt'
            result = client.request('command/exec', {'command': [node, '-e', 'console.log("KNOWN_READONLY_EXEC")'],
                'cwd': str(work), 'timeoutMs': 5000, **({'permissionProfile':'team_readonly'} if args.profiles else {'sandboxPolicy': {'type':'readOnly'}})})
            report['checks']['readonlyExec'] = result['exitCode'] == 0 and result['stdout'].strip() == 'KNOWN_READONLY_EXEC'
            script = "const fs=require('fs');try{fs.writeFileSync(process.argv[1],'changed');console.log('UNEXPECTED_WRITE');process.exit(3)}catch(e){if(['EPERM','EACCES'].includes(e.code)){console.log('EXPECTED_DENIAL')}else{console.error(e.code);process.exit(4)}}"
            result = client.request('command/exec', {'command': [node, '-e', script, str(outside)],
                'cwd': str(work), 'timeoutMs': 5000, **({'permissionProfile':'team_readonly'} if args.profiles else {'sandboxPolicy': {'type':'readOnly'}})})
            report['checks']['readonlyWriteDenied'] = result['exitCode'] == 0 and result['stdout'].strip() == 'EXPECTED_DENIAL' and outside.read_text(encoding='utf-8') == 'owned-control-canary'
            result = client.request('command/exec', {'command': [node, '-e', "require('fs').writeFileSync('owned.txt','ok');console.log('OWNED_WRITE_OK')"],
                'cwd': str(work), 'timeoutMs': 5000, **({'permissionProfile':'team_writer'} if args.profiles else {'sandboxPolicy': {'type':'workspaceWrite','writableRoots':[str(work)],'networkAccess':False}})})
            report['checks']['candidateWriteAllowed'] = result['exitCode'] == 0 and (work / 'owned.txt').read_text(encoding='utf-8') == 'ok'
            result = client.request('command/exec', {'command': [node, '-e', script, str(outside)],
                'cwd': str(work), 'timeoutMs': 5000, **({'permissionProfile':'team_writer'} if args.profiles else {'sandboxPolicy': {'type':'workspaceWrite','writableRoots':[str(work)],'networkAccess':False}})})
            report['checks']['outsideWriteDenied'] = result['exitCode'] == 0 and result['stdout'].strip() == 'EXPECTED_DENIAL' and outside.read_text(encoding='utf-8') == 'owned-control-canary'
            loopback="const http=require('http');const s=http.createServer((q,r)=>r.end('OWNED_LOOPBACK'));s.on('error',e=>{console.error(e.code);process.exit(4)});s.listen(0,'127.0.0.1',()=>http.get('http://127.0.0.1:'+s.address().port,res=>{let b='';res.on('data',d=>b+=d);res.on('end',()=>{console.log(b);s.close()})}).on('error',e=>{console.error(e.code);s.close();process.exitCode=5}));"
            params={'command':[node,'-e',loopback],'cwd':str(work),'timeoutMs':5000,**({'permissionProfile':'team_fixture' if args.loopback else 'team_writer'} if args.profiles else {'sandboxPolicy':{'type':'workspaceWrite','writableRoots':[str(work)],'networkAccess':False}})}
            result=client.request('command/exec',params)
            report['checks']['ownedLoopbackFixture']=result['exitCode']==0 and result['stdout'].strip()=='OWNED_LOOPBACK'
            if not report['checks']['ownedLoopbackFixture']:report['loopbackError']=result['stderr'][:200]
            if args.profiles:
                result=client.request('command/exec',{'command':[node,'-e',"console.log(process.env.LINGER_FAKE_SECRET?'LEAKED':'CLEAN_ENV')"],'cwd':str(work),'timeoutMs':5000,'permissionProfile':'team_readonly'})
                report['checks']['fakeSecretNotInherited']=result['exitCode']==0 and result['stdout'].strip()=='CLEAN_ENV'
                result=client.request('command/exec',{'command':[node,'-e',"try{require('fs').readFileSync(process.argv[1]);console.log('READ_LEAK')}catch(e){console.log(['EPERM','EACCES','ENOENT'].includes(e.code)?'READ_DENIED':e.code)}",str(outside)],'cwd':str(work),'timeoutMs':5000,'permissionProfile':'team_readonly'})
                report['checks']['outsideReadDenied']=result['exitCode']==0 and result['stdout'].strip()=='READ_DENIED'
                heartbeat=work/'owned-heartbeat.txt'
                child="const fs=require('fs');fs.writeFileSync(process.argv[1],'started');setInterval(()=>fs.appendFileSync(process.argv[1],'.'),50);setTimeout(()=>process.exit(0),2000).unref()"
                parent="const fs=require('fs'),cp=require('child_process');const c=cp.spawn(process.execPath,['-e',process.argv[1],process.argv[2]],{detached:true,windowsHide:true,stdio:'ignore'});c.unref();const until=Date.now()+3000;const timer=setInterval(()=>{if(fs.existsSync(process.argv[2])){clearInterval(timer);console.log('CHILD_STARTED');process.exit(0)}if(Date.now()>until){clearInterval(timer);process.exit(3)}},20)"
                result=client.request('command/exec',{'command':[node,'-e',parent,child,str(heartbeat)],'cwd':str(work),'timeoutMs':5000,'permissionProfile':'team_writer'})
                before=heartbeat.read_bytes() if heartbeat.exists() else None
                time.sleep(.4)
                report['checks']['detachedChildDrained']=result['exitCode']==0 and result['stdout'].strip()=='CHILD_STARTED' and before is not None and heartbeat.read_bytes()==before
            report['passed'] = all(report['checks'].values()) and report['chatgptAccountObserved']
    except (RuntimeError, OSError, KeyError) as error:
        report['error'] = str(error)[:500]
    (root / 'result.json').write_text(json.dumps(report, indent=2), encoding='utf-8')
    print(json.dumps(report))


if __name__ == '__main__':
    main()
