"""Reproducible private decision checks. Hardware skips never become passes."""
import argparse,hashlib,json,os,platform,re,subprocess,sys,time
from pathlib import Path
p=argparse.ArgumentParser();p.add_argument('--binary',type=Path);p.add_argument('--unit-binary',type=Path);p.add_argument('--webkit',action='store_true');p.add_argument('--mobile-only',action='store_true');p.add_argument('--out',type=Path,default=Path('.linger-recon/universal-decisions/checks'));a=p.parse_args()
root=Path(__file__).resolve().parent.parent;out=a.out.resolve();out.mkdir(parents=True,exist_ok=True)
report={'passed':False,'host':{'os':platform.system(),'arch':platform.machine(),'version':platform.release()},'checks':[],'skipped':['physical macOS arm64/Intel','physical iPhone Safari/PWA','physical Android Chrome/PWA'],'productionConnections':0,'modelCalls':0}
if a.binary:report['binarySha256']=hashlib.sha256(a.binary.read_bytes()).hexdigest()
def run(name,command,env=None,timeout=180):
 start=time.monotonic();result=subprocess.run(command,cwd=root,env=env,stdout=subprocess.PIPE,stderr=subprocess.STDOUT,text=True,encoding='utf-8',errors='replace',timeout=timeout,creationflags=getattr(subprocess,'CREATE_NO_WINDOW',0))
 (out/(name+'.log')).write_text(result.stdout,encoding='utf-8')
 count=re.search(r'running (\d+) tests?',result.stdout) if name.startswith('rust-')else None
 if name.startswith('rust-')and(not count or int(count[1])==0):result.returncode=1
 report['checks'].append({'name':name,'passed':result.returncode==0,'exit':result.returncode,'seconds':round(time.monotonic()-start,2),**({'testCount':int(count[1])}if count else{})})
 print(('PASS: 'if result.returncode==0 else'FAIL: ')+name,flush=True)
 if result.returncode:raise RuntimeError(name+' failed; see '+str(out/(name+'.log')))
try:
 if not a.mobile_only:run('platform-control',[sys.executable,'tools/decision-platform-control-smoke.py'])
 if a.unit_binary and not a.mobile_only:
  for case in ['host::tests','native_surfaces::tests','native_cli_path_configuration','platforms::grok_bot_cdp::tests','platforms::chatgpt_decisions::tests','wait::decision::tests','decision_registry::tests','native_interactions::tests','decision_upgrade_replaces','phone_answers_keep','claude_decision_hooks_preserve','composer_live_merges_online','platforms::decisions::tests','dev_teams::mobile::tests','patch_exposes_set_mode','mcp_form','wait::tests','permission_tests','permission_decisions_wait_for_both_acp_clients_and_cancel_cleanly','permission_decisions_wait_for_grok_and_expire_on_exit']:
   run('rust-'+case.replace('::','-'),[str(a.unit_binary.resolve()),case,'--test-threads=1'])
 for name in (['mobile-reconnect-smoke']if a.mobile_only else ['mcp-lease-smoke','mcp-decision-handshake-smoke','mcp-decision-upgrade-smoke','mcp-reply-receipt-smoke','chatgpt-decisions-smoke','desktop-decisions-smoke','claude-decision-hook-smoke','cursor-decision-protocol-smoke','chatgpt-shared-owner-protocol-smoke','viewport-guard-smoke','mobile-reconnect-smoke']):
  run(name,['node','tools/'+name+'.cjs'])
 for engine in ['cursor','chatgpt','claude','kiro','grok','antigravity','grok-bot']:
  run('ui-'+engine,['node','tools/chatgpt-decisions-ui-smoke.cjs'],dict(os.environ,LINGER_DECISION_ENGINE=engine))
 if a.webkit:run('phone-webkit',[sys.executable,'tools/decision-webkit-smoke.py'])
 if a.binary:
  run('real-host-mcp',[sys.executable,'tools/mcp-decision-integration.py','--binary',str(a.binary.resolve())])
  if not a.mobile_only:run('shared-owner-faults',[sys.executable,'tools/chatgpt-shared-owner-fault-smoke.py','--binary',str(a.binary.resolve())],timeout=300)
 report['passed']=True
finally:
 (out/'result.json').write_text(json.dumps(report,indent=2),encoding='utf-8');print(json.dumps({'report':str(out/'result.json'),'passed':report['passed'],'checkCount':len(report['checks'])}))
