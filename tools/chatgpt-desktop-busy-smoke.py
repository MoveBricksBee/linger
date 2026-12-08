"""Real desktop routing/ledger regression with a private CDP protocol fixture."""
import argparse,importlib.util,json,os,shutil,subprocess,uuid,time
from pathlib import Path
MOCK = '\nconst fs=require(\'fs\'),http=require(\'http\'),path=require(\'path\');\nconst {WebSocketServer}=require(process.argv[2]);const root=process.argv[3];\nconst config=()=>JSON.parse(fs.readFileSync(path.join(root,\'mock.json\'),\'utf8\'));\nconst log=v=>fs.appendFileSync(path.join(root,\'cdp.jsonl\'),JSON.stringify(v)+\'\\n\');\nconst server=http.createServer((req,res)=>{res.setHeader(\'Content-Type\',\'application/json\');\n res.end(JSON.stringify([{type:\'page\',id:\'fixture\',url:\'app://-/index.html\',webSocketDebuggerUrl:\'ws://127.0.0.1:\'+server.address().port+\'/fixture\'}]));});\nconst wss=new WebSocketServer({server});wss.on(\'connection\',socket=>socket.on(\'message\',bytes=>{\n const r=JSON.parse(bytes),c=config();let result={};\n if(r.method===\'Runtime.evaluate\'){\n  const e=r.params.expression;let value={};\n  if(e.includes(\'return ui.resolveThread(\')){\n   log({kind:\'probe\'});value={ok:true,threadId:c.match?c.thread:\'different-thread\'};\n  }else if(e.includes("action: \'start\'")){\n   const tail=e.slice(e.lastIndexOf(\'return await ui.send(\'));\n   log({kind:\'send\',exactThread:tail.includes(\'threadId: \'+JSON.stringify(c.thread)),phone:tail.includes(\'phone: true\'),image:tail.includes(\'"data":\')});\n   value={state:\'done\',result:c.busy?{ok:false,reason:\'thread-busy\'}:{ok:true,threadId:c.thread,how:\'fixture\'}};\n  }else if(e.includes(\'__lingerChatgptSendReceipts\')){\n   value={state:\'done\',result:c.busy?{ok:false,reason:\'thread-busy\'}:{ok:true,threadId:c.thread,how:\'fixture\'}};\n  }else if(e.includes(\'return await ui.read(\')){\n   value={matched:true,threadId:c.thread,assistantText:\'fixture desktop final\',stop:false};\n  }\n  result={result:{type:\'object\',value}};\n }\n socket.send(JSON.stringify({id:r.id,result}));\n}));server.listen(0,\'127.0.0.1\',()=>fs.writeFileSync(path.join(root,\'cdp-ready.json\'),JSON.stringify({port:server.address().port})));\n'
def main():
 p=argparse.ArgumentParser(description=__doc__);p.add_argument('--binary',required=True,type=Path);a=p.parse_args()
 spec=importlib.util.spec_from_file_location('busy_helpers',Path(__file__).with_name('chatgpt-dual-transport-live-check.py'));h=importlib.util.module_from_spec(spec);spec.loader.exec_module(h);h.stripped_environment()
 root=Path('.linger-recon/desktop-busy-tests').resolve()/('run-'+uuid.uuid4().hex[:10]);root.mkdir(parents=True);profile=root/'profile';profile.mkdir();thread=str(uuid.uuid4());sid='chatgpt-busy-fixture';node=shutil.which('node');ws=Path(os.environ['TEMP'])/'linger-mobile-probe/node_modules/ws'
 (root/'mock.cjs').write_text(MOCK,encoding='utf-8')
 def configure(busy):(root/'mock.json').write_text(json.dumps({'thread':thread,'match':True,'busy':busy}))
 configure(True);mock_log=open(root/'mock.log','wb');mock=subprocess.Popen([node,str(root/'mock.cjs'),str(ws),str(root)],stdout=mock_log,stderr=mock_log,creationflags=subprocess.CREATE_NO_WINDOW);host=None;report={'passed':False,'productionConnections':0,'modelCalls':0}
 def stored():
  for _ in range(100):
   try:return json.loads((profile/'sessions.json').read_text(encoding='utf-8'))['sessions'][0]
   except (OSError,ValueError):time.sleep(.01)
  raise RuntimeError('profile unavailable')
 def counts():return len([r for r in (root/'cdp.jsonl').read_text().splitlines()if json.loads(r)['kind']=='send'])
 try:
  port=h.wait_until(lambda:json.loads((root/'cdp-ready.json').read_text())['port']if(root/'cdp-ready.json').exists()else None,timeout=10)
  row={'id':sid,'title':'Fixture','platform':'chatgpt','workspace':str(root),'workspace_source':'authoritative','draft':False,'chatgptThreadId':thread,'pageThreadId':thread,'messages':[{'id':'old','role':'assistant','body':'KEEP HISTORY','ts':1}]}
  (profile/'sessions.json').write_text(json.dumps({'sessions':[row],'activeSessionId':sid}));token=uuid.uuid4().hex;(profile/'control.json').write_text(json.dumps({'token':token,'pid':0}))
  env=dict(os.environ,LINGER_TEST_RESUME_TOKEN=token,LINGER_CHATGPT_CDP_PORT=str(port),LINGER_CHATGPT_NO_RELAUNCH='1',CODEX_HOME=str(root/'codex'),LOCALAPPDATA=str(root/'local'));host_log=open(root/'host.log','wb');host=subprocess.Popen([str(a.binary.resolve()),'--workflow-host',str(profile)],env=env,stdin=subprocess.DEVNULL,stdout=host_log,stderr=host_log,creationflags=subprocess.CREATE_NO_WINDOW)
  ready=h.wait_until(lambda:(lambda v:v if v.get('pid')==host.pid else None)(json.loads((profile/'control.json').read_text())),timeout=45);origin='http://127.0.0.1:'+str(ready['port'])
  send=lambda:h.api(origin,'/chatgpt',{'op':'send','sessionId':sid,'text':'one queued intent','deliveryId':'same-intent'},ready['token'])
  assert send()==(200,False);s=stored();assert not any(m['role']=='user'for m in s['messages'])and s['messages'][0]['body']=='KEEP HISTORY';assert s['chatgptDesktopDeliveries']['same-intent']['status']=='rejected'
  configure(False);assert send()==(200,True);s=stored();assert sum(m['role']=='user'for m in s['messages'])==1 and s['chatgptDesktopDeliveries']['same-intent']['status']=='accepted'
  before=counts();assert send()==(200,True)and counts()==before,'accepted retry must not touch native send'
  report.update(passed=True,busyHeldWithoutBubble=True,retryAfterIdleAccepted=True,acceptedReplayDoesNotResend=True)
  h.api(origin,'/shutdown',{},ready['token']);host.wait(timeout=10)
 finally:
  if host and host.poll()is None:host.terminate();host.wait(timeout=10)
  if host:host_log.close()
  mock.terminate();mock.wait(timeout=5);mock_log.close();(root/'result.json').write_text(json.dumps(report,indent=2));print(json.dumps({'output':str(root),**report}))
if __name__=='__main__':main()
