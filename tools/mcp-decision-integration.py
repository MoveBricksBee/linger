"""Private real Rust host + shipped Node hook/bridge. No model or production IPC."""
import argparse,hashlib,importlib.util,json,os,subprocess,uuid,time,shutil,queue,threading,urllib.request
from pathlib import Path

def main():
 p=argparse.ArgumentParser();p.add_argument('--binary',required=True,type=Path);a=p.parse_args()
 tools=Path(__file__).resolve().parent
 spec=importlib.util.spec_from_file_location('helpers',tools/'chatgpt-dual-transport-live-check.py');h=importlib.util.module_from_spec(spec);spec.loader.exec_module(h)
 h.stripped_environment()
 out=Path('.linger-recon/mcp-decision-integration').resolve()/uuid.uuid4().hex[:12];out.mkdir(parents=True)
 host=h.Host(a.binary.resolve(),out/'profile',out/'host.log');child=None;unknown=None;second=None
 report={'passed':False,'productionConnections':0,'modelCalls':0}
 try:
  resources={}
  for name in ['app.js','app.css']:
   response=urllib.request.urlopen(host.phone+'/'+name,timeout=10);assert 'no-cache'in response.headers.get('Cache-Control','');served=response.read();source=(tools.parent/'src-tauri/src/mobile/web'/name).read_bytes();assert served==source,'candidate resource differs from source: '+name;resources[name]=hashlib.sha256(served).hexdigest()
  report['candidateResourceHashes']=resources
  env=dict(os.environ,LINGER_BRIDGE_PORT_FILE=str(out/'profile/bridge.port'),LINGER_DECISION_BRIDGE=str(tools.parent/'src-tauri/resources/mcp/linger_mcp_bridge.js'))
  child=subprocess.Popen([shutil.which('node'),str(tools.parent/'src-tauri/resources/mcp/linger_claude_decision_hook.cjs')],env=env,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True,encoding='utf-8',creationflags=getattr(subprocess,'CREATE_NO_WINDOW',0))
  child.stdin.write(json.dumps({'hook_event_name':'PermissionRequest','session_id':'independent-'+uuid.uuid4().hex,'tool_use_id':'fixture','cwd':str(out),'tool_name':'Bash','tool_input':{'command':'echo not-executed'}}));child.stdin.close()
  def card():
   state=host.state()
   for sid,row in state.get('composerLive',{}).items():
    if (row.get('pendingDecision')or{}).get('source')=='mcp':return sid,row['pendingDecision']
  sid,decision=h.wait_until(card,timeout=20,label='structured hook decision reaches real backend')
  result=host.call('decision',sessionId=sid,bubbleId=decision['bubbleId'],kind='ask_question',action='accept',answers=[{'questionId':'permission','selectedOptionIds':['deny']}])
  repeat=host.call('decision',sessionId=sid,bubbleId=decision['bubbleId'],kind='ask_question',action='accept',answers=[{'questionId':'permission','selectedOptionIds':['deny']}])
  assert repeat.get('ok')is True,repeat
  child.wait(timeout=10);output=child.stdout.read();assert child.returncode==0,(output,child.stderr.read())
  native=json.loads(output);assert native['hookSpecificOutput']['decision']['behavior']=='deny'
  journal=json.loads((out/'profile/decision-deliveries-v1.json').read_text())
  assert journal['schemaVersion']==1 and len(journal['deliveries'])==1
  unknown=subprocess.Popen([shutil.which('node'),str(tools.parent/'src-tauri/resources/mcp/linger_mcp_bridge.js')],env=env,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.DEVNULL,text=True,encoding='utf-8',creationflags=getattr(subprocess,'CREATE_NO_WINDOW',0))
  messages=queue.Queue();notifications=[]
  def reader():
   for line in unknown.stdout:
    try:messages.put(json.loads(line))
    except ValueError:pass
  threading.Thread(target=reader,daemon=True).start()
  def send(i,method,params):unknown.stdin.write(json.dumps({'jsonrpc':'2.0','id':i,'method':method,'params':params})+'\n');unknown.stdin.flush()
  def receive(i):
   deadline=time.monotonic()+15
   while time.monotonic()<deadline:
    row=messages.get(timeout=max(.1,deadline-time.monotonic()))
    if row.get('method'):notifications.append(row)
    if row.get('id')==i:
     assert not row.get('error'),row
     return row['result']
   raise TimeoutError('MCP response missing')
  send(1,'initialize',{'protocolVersion':'2025-06-18','capabilities':{},'clientInfo':{'name':'previously-unknown-client-fixture','version':'1'}})
  assert receive(1)['serverInfo']['version']=='0.2.0'
  unknown.stdin.write(json.dumps({'jsonrpc':'2.0','method':'notifications/initialized','params':{}})+'\n');unknown.stdin.flush()
  send(2,'tools/list',{});assert 'decision'in receive(2)['tools'][0]['inputSchema']['properties']
  assert any(n.get('method')=='notifications/tools/list_changed'for n in notifications),'Reconnected host must be told to refresh its cached tool schema'
  generic_args={'name':'wait_for_user_input','arguments':{'message':'private generic question','sessionId':'mcp-777777-1','followups':[],'decision':{'schemaVersion':1,'decisionId':'generic-source','questions':[{'id':'q','prompt':'Private answer','secret':True}]}}}
  send(3,'tools/call',generic_args)
  generic_sid,generic=h.wait_until(card,timeout=15,label='unknown client structured question')
  status,checked=host.mobile('/api/decision',{'sessionId':generic_sid,'bubbleId':generic['bubbleId'],'kind':'ask_question','action':'reconcile'})
  assert status==200 and checked.get('state')=='pending' and checked.get('retryAllowed')is True,(status,checked)
  assert not any(row.get('id')==3 for row in list(messages.queue)),'Reconciliation cannot answer a pending request'
  second=subprocess.Popen([shutil.which('node'),str(tools.parent/'src-tauri/resources/mcp/linger_mcp_bridge.js')],env=env,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.DEVNULL,text=True,encoding='utf-8',creationflags=getattr(subprocess,'CREATE_NO_WINDOW',0))
  second_messages=queue.Queue()
  def read_second():
   for line in second.stdout:
    try:second_messages.put(json.loads(line))
    except ValueError:pass
  threading.Thread(target=read_second,daemon=True).start()
  for i,method,params in [(1,'initialize',{'protocolVersion':'2025-06-18','capabilities':{},'clientInfo':{'name':'second-unknown-client-fixture','version':'1'}}),(2,'tools/call',generic_args)]:second.stdin.write(json.dumps({'jsonrpc':'2.0','id':i,'method':method,'params':params})+'\n');second.stdin.flush()
  def separate_owners():
   cards=(host.state().get('composerLive',{}).get(generic_sid)or{}).get('decisions',[])
   return cards if len(cards)==2 else None
  owners=h.wait_until(separate_owners,timeout=15,label='identical requests in the same session retain separate bridge owners')
  assert owners[0]['ownerId']!=owners[1]['ownerId'] and owners[0]['decisionId']==owners[1]['decisionId']
  second_card=next(c for c in owners if c['ownerId']!=generic['ownerId'])
  status,denied=host.mobile('/api/decision',{'sessionId':generic_sid,'bubbleId':second_card['bubbleId'],'kind':'ask_question','action':'reject'})
  assert status==200 and denied.get('ok'),denied
  second_result=second_messages.get(timeout=10)
  while second_result.get('id')!=2:second_result=second_messages.get(timeout=10)
  assert second_result['result']['structuredContent']['decisionResponse']['action']=='reject'
  assert not any(row.get('id')==3 for row in list(messages.queue)),'another owner must not receive this answer'
  status,invalid=host.mobile('/api/decision',{'sessionId':generic_sid,'bubbleId':generic['bubbleId'],'kind':'ask_question','action':'accept','answers':[{'questionId':'q','selectedOptionIds':['forged']}]})
  assert invalid.get('ok')is not True,(status,invalid)
  status,accepted=host.mobile('/api/decision',{'sessionId':generic_sid,'bubbleId':generic['bubbleId'],'kind':'ask_question','action':'accept','answers':[{'questionId':'q','text':'private-fixture-not-log'}]})
  assert status==200 and accepted.get('ok'),(status,accepted)
  result3=receive(3);structured=result3['structuredContent']['decisionResponse'];assert structured['answers'][0]['freeformText']=='private-fixture-not-log'
  assert 'private-fixture-not-log'not in(out/'profile/decision-deliveries-v1.json').read_text()
  assert 'private-fixture-not-log'not in(out/'host.log').read_text(errors='replace')
  report.update(passed=True,structuredProtocol=True,nativeHookAnswered=True,unknownClientViaPhone=True,distinctOwnersWithIdenticalSourceIds=True,invalidAnswersRejected=True,secretNotPersisted=True,idempotentReceiptReplay=True,receipt=result)
 finally:
  if child and child.poll()is None:child.kill();child.wait()
  if unknown and unknown.poll()is None:unknown.kill();unknown.wait()
  if second and second.poll()is None:second.kill();second.wait()
  host.close();(out/'result.json').write_text(json.dumps(report,indent=2));print(json.dumps({'out':str(out),**report}))
if __name__=='__main__':main()
