"""Real native actor with private SDK reader and single-writer IPC owner fixtures.
No production pipe, desktop renderer, model call, or credentials are used.
"""
import argparse,importlib.util,json,os,shutil,subprocess,uuid,time,tempfile,stat
from pathlib import Path

CREATE_NO_WINDOW=getattr(subprocess,'CREATE_NO_WINDOW',0)
def owner_pipe():
 return r'\\.\pipe\linger-shared-owner-test-'+uuid.uuid4().hex if os.name=='nt' else str(Path(tempfile.gettempdir())/('lg-shared-'+uuid.uuid4().hex[:12]+'.sock'))
def remove_owner_pipe(pipe):
 if os.name!='nt':
  path=Path(pipe)
  if path.exists()and stat.S_ISSOCK(path.lstat().st_mode):path.unlink()

SDK=r"""
const fs=require('fs'),rl=require('readline').createInterface({input:process.stdin});
rl.on('line',line=>{const r=JSON.parse(line);if(!r.method)return;
 fs.appendFileSync('sdk.jsonl',JSON.stringify({method:r.method})+'\n');let result={};const s=()=>JSON.parse(fs.readFileSync('owner-state.json'));
 if(r.method==='thread/resume')return process.stdout.write(JSON.stringify({id:r.id,error:{code:-32000,message:'thread '+r.params.threadId+' already has an active writer'}})+'\n');
 if(r.method==='account/read')result={account:{type:'chatgpt'}};
 if(r.method==='thread/read'){
  result={thread:{id:s().thread,cwd:process.cwd(),status:{type:s().active?'active':'idle'}}};
  if(s().mode==='reader-closes')setTimeout(()=>process.exit(0),1000);
  if(s().mode==='reader-notifications')setTimeout(()=>{
   const state=s(),turn=state.turns[0];if(!turn)return;
   for(const event of [
    {method:'item/started',params:{threadId:state.thread,turnId:turn.id,item:{type:'agentMessage',id:'stale-reader-item',phase:'final_answer',text:'STALE READER EVENT'}}},
    {method:'turn/completed',params:{threadId:state.thread,turn:{id:turn.id,status:'interrupted'}}}
   ])process.stdout.write(JSON.stringify(event)+'\n');
  },1200);
 }
 if(r.method==='thread/turns/list'){
  const state=s();let turns=state.turns;
  if(state.mode==='reader-missing')turns=[];
  if(state.active&&state.mode.startsWith('stale-'))turns=turns.map(t=>({...t,status:state.mode==='stale-interrupted'?'interrupted':'completed',items:[...t.items,{type:'agentMessage',id:'stale-final',phase:'final_answer',text:'STALE READER FINAL'}]}));
  result={data:turns,nextCursor:null};
 }
 process.stdout.write(JSON.stringify({id:r.id,result})+'\n');});
"""
OWNER=r"""
const net=require('net'),fs=require('fs'),root=process.argv[2],pipe=process.argv[3],path=require('path');
const read=()=>JSON.parse(fs.readFileSync(path.join(root,'owner-state.json')));
const save=s=>fs.writeFileSync(path.join(root,'owner-state.json'),JSON.stringify(s));
const log=r=>fs.appendFileSync(path.join(root,'owner.jsonl'),JSON.stringify(r)+'\n');
const send=(socket,value)=>{const b=Buffer.from(JSON.stringify(value)),h=Buffer.alloc(4);h.writeUInt32LE(b.length);socket.write(Buffer.concat([h,b]));};
const server=net.createServer(socket=>{let buffer=Buffer.alloc(0);socket.on('error',()=>{});socket.on('data',chunk=>{buffer=Buffer.concat([buffer,chunk]);while(buffer.length>=4){const n=buffer.readUInt32LE();if(buffer.length<n+4)return;const r=JSON.parse(buffer.subarray(4,n+4));buffer=buffer.subarray(n+4);const s=read();
 if(r.type==='broadcast'){send(socket,{type:'broadcast',method:'thread-stream-state-changed',sourceClientId:'owner',version:11,params:{conversationId:s.thread,hostId:'local',change:{type:'snapshot',conversationState:{id:s.thread,hostId:'local',modelProvider:'openai',cwd:root,latestThreadSettings:s.settings,threadRuntimeStatus:{type:s.active?'active':'idle'},turns:s.turns.map(t=>({...t,turnId:t.id})),requests:[]}}}});continue;}
 log(r);let result={},handled='owner';
 if(r.method==='initialize'){result={clientId:'follower'};handled='router';}
 else if(r.method==='thread-owner-discovery')result={supportsUntrustedAppInput:true};
 else if(r.method==='thread-follower-read-model-settings')result={settings:{model:s.settings.model,modelProvider:s.mode==='mismatch'?'other':'openai',reasoningEffort:s.settings.effort}};
 else if(r.method==='thread-follower-update-thread-settings'){s.settings={...s.settings,...r.params.threadSettings};s.settings.collaborationMode.settings.model=s.settings.model;s.settings.collaborationMode.settings.reasoning_effort=s.settings.effort;save(s);result={applied:true};}
 else if(r.method==='thread-follower-start-turn'){
  const request=r.params.turnStart.request;const turn={id:require('crypto').randomUUID(),status:'completed',items:[{type:'userMessage',id:request.clientUserMessageId,clientId:request.clientUserMessageId,content:request.input},{type:'agentMessage',id:'process',phase:'commentary',text:'DO NOT SHOW PROCESS'},{type:'agentMessage',id:'answer',phase:'final_answer',text:'SHARED OWNER FINAL'}]};
  if(s.mode==='stream'||s.mode.startsWith('stale-')||['reader-missing','reader-closes','reader-notifications','snapshot-drop'].includes(s.mode)){turn.status='inProgress';s.active=true;turn.items=turn.items.filter(i=>i.type!=='agentMessage');setTimeout(()=>{const next=read();next.active=false;next.turns[0].status='completed';next.turns[0].items.push({type:'agentMessage',id:'answer',phase:'final_answer',text:'SHARED OWNER FINAL'});save(next)},4000);}
  s.turns.unshift(turn);save(s);result={result:{turn:{id:turn.id,status:'inProgress'}}};if(s.mode==='lost-ack'){socket.destroy();continue;}
  if(s.mode==='snapshot-drop')setTimeout(()=>{const next=read();next.settings.approvalPolicy='on-request';next.settings.sandboxPolicy={type:'workspaceWrite'};save(next);socket.destroy();},1200);
 }else throw Error('Unexpected owner request '+r.method);
 send(socket,{type:'response',requestId:r.requestId,resultType:'success',method:r.method,handledByClientId:handled,result});
 }});});server.listen(pipe,()=>fs.writeFileSync(path.join(root,'owner-ready.json'),'true'));
"""

def main():
 parser=argparse.ArgumentParser(description=__doc__);parser.add_argument('--binary',required=True,type=Path);parser.add_argument('--modes',nargs='+');args=parser.parse_args()
 spec=importlib.util.spec_from_file_location('shared_helpers',Path(__file__).with_name('chatgpt-dual-transport-live-check.py'));h=importlib.util.module_from_spec(spec);spec.loader.exec_module(h);h.stripped_environment()
 node=shutil.which('node');root=Path('.linger-recon/shared-owner-tests').resolve()/('run-'+uuid.uuid4().hex[:10]);root.mkdir(parents=True)
 report={'passed':False,'checks':[],'productionConnections':0,'cdpConnections':0,'modelCalls':0};children=[];hosts=[];pipes=[]
 def jsonl(p):return [json.loads(l)for l in p.read_text().splitlines()]if p.exists()else[]
 def starts(case):return [r for r in jsonl(case/'owner.jsonl')if r['method']=='thread-follower-start-turn']
 def read_json(path):
  deadline=time.monotonic()+3
  while True:
   try:return json.loads(path.read_text(encoding='utf-8'))
   except (OSError,ValueError):
    if time.monotonic()>=deadline:raise
    time.sleep(.01)
 def stored(profile):return read_json(profile/'sessions.json')['sessions'][0]
 def host(case,profile,env):
  log=open(case/'host.log','ab');p=subprocess.Popen([str(args.binary.resolve()),'--workflow-host',str(profile)],env=env,stdin=subprocess.DEVNULL,stdout=log,stderr=log,creationflags=CREATE_NO_WINDOW);hosts.append((p,log))
  def ready():
   v=json.loads((profile/'control.json').read_text())
   if p.poll()is not None:raise RuntimeError('private host exited')
   return v if v.get('pid')==p.pid else None
  r=h.wait_until(ready,timeout=45,label='private host');return p,'http://127.0.0.1:'+str(r['port']),r
 def shutdown(p,origin,r):h.api(origin,'/shutdown',{},r['token']);p.wait(timeout=10)
 try:
  for mode in args.modes or ['desktop','phone','lost-ack','mismatch','offline','unknown','busy','stream','stale-interrupted','stale-completed','reader-missing','reader-closes','reader-notifications','snapshot-drop']:
   case=root/mode;case.mkdir();profile=case/'profile';profile.mkdir();thread=str(uuid.uuid4());sid='chatgpt-shared-fixture'
   settings={'model':'fixture-old','effort':'high','serviceTier':'default','approvalPolicy':'on-request','sandboxPolicy':{'type':'workspaceWrite'},'collaborationMode':{'mode':'default','settings':{'model':'fixture-old','reasoning_effort':'high','developer_instructions':'KEEP INSTRUCTIONS'}}}
   state={'thread':thread,'mode':mode,'settings':settings,'active':mode=='busy','turns':[{'id':'busy-turn','status':'inProgress','items':[]}]if mode=='busy'else[]}
   (case/'owner-state.json').write_text(json.dumps(state));(case/'app-server').write_text(SDK);(case/'owner.cjs').write_text(OWNER)
   pipe=owner_pipe();pipes.append(pipe)
   if mode!='offline':
    log=open(case/'owner.log','wb');p=subprocess.Popen([node,str(case/'owner.cjs'),str(case),pipe],stdout=log,stderr=log,creationflags=CREATE_NO_WINDOW);children.append((p,log));h.wait_until(lambda:(case/'owner-ready.json').exists(),timeout=10,label='private owner')
   row={'id':sid,'title':'Fixture','workspace':str(case),'workspace_source':'authoritative','pinned':False,'platform':'chatgpt','draft':False,'chatgptTransport':'silent','chatgptThreadId':thread,'pageThreadId':thread,'messages':[{'id':'old-answer','role':'assistant','body':'ORIGINAL ANSWER','ts':1}]}
   if mode=='unknown':row['chatgptNativeReceipt']={'status':'unknown','clientUserMessageId':'unresolved-old','deliveryId':'old','text':'original','images':[],'at':1}
   if mode in ['desktop','phone','busy']:
    row.update(preferredModel='fixture-new',preferredEffort='low',preferredServiceTier='priority',chatgptPendingModelOptions=True)
   (profile/'sessions.json').write_text(json.dumps({'sessions':[row],'activeSessionId':sid}),encoding='utf-8');token=uuid.uuid4().hex;(profile/'control.json').write_text(json.dumps({'token':token,'pid':0}))
   env=dict(os.environ,LINGER_TEST_NATIVE_EXECUTABLE=node,LINGER_TEST_SHARED_OWNER_PIPE=pipe,LINGER_CHATGPT_NO_RELAUNCH='1',LINGER_CHATGPT_CDP_PORT='1',LINGER_TEST_RESUME_TOKEN=token,CODEX_HOME=str(case/'codex-home'),LOCALAPPDATA=str(case/'local'))
   p,origin,r=host(case,profile,env)
   image={'name':'fixture.png','mimeType':'image/png','data':'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+j15kAAAAASUVORK5CYII='}
   payload={'sessionId':sid,'text':'private shared owner prompt','images':[image],'deliveryId':'shared-'+mode}
   if mode=='phone':
    phone='http://127.0.0.1:'+str(r['mobilePort']);code,value=h.api(phone,'/api/reply?k='+r['token'],{'sessionId':sid,'text':payload['text'],'images':[image],'requestId':payload['deliveryId'],'queue':False})
    if code==202:value=h.wait_until(lambda:(lambda v:v if not v.get('pending')else None)(h.api(phone,'/api/reply-status?k='+r['token']+'&sessionId='+sid+'&requestId='+payload['deliveryId'])[1]),timeout=30,label='phone receipt')
   else:code,value=h.api(origin,'/chatgpt',{'op':'send',**payload},r['token'])
   current=stored(profile);assert current['chatgptTransport']=='silent'and current['chatgptThreadId']==thread,(mode,value)
   if mode in ['desktop','phone','lost-ack','stream','stale-interrupted','stale-completed','reader-missing','reader-closes','reader-notifications','snapshot-drop']:
    assert len(starts(case))==1,(mode,value,starts(case))
    if mode=='stream':
     def since():return next(v['since']for v in read_json(profile/'replying.json')['sessions']if v['id']==sid)
     initial_since=since();time.sleep(1.7);assert since()==initial_since,'history polling reset the live wait timer'
    if mode.startswith('stale-')or mode=='reader-notifications':
     time.sleep(1.7);current=stored(profile)
     assert current['chatgptNativeReceipt']['status']=='accepted','stale reader must not finish a live shared-owner turn'
     assert not any(m['body']=='STALE READER FINAL'for m in current['messages']),'only owner history may supply the final answer'
     assert not any('STALE READER EVENT'in m['body']for m in current['messages']),'reader notifications must not mutate the live answer'
    if mode=='lost-ack':
     # Reconnect/reconcile by client id after a lost ACK; never retry the start.
     code,value=h.api(origin,'/chatgpt',{'op':'send',**payload},r['token'])
    assert (code==200 and value is True)or(mode=='phone'and code in (200,202)and value.get('accepted')is True),(mode,code,value)
    h.wait_until(lambda:stored(profile).get('chatgptNativeReceipt',{}).get('status')=='completed',timeout=20,label='read-only terminal reconciliation')
    current=stored(profile);assert len([m for m in current['messages']if m['role']=='user'])==1
    assert any(m['body']=='ORIGINAL ANSWER'for m in current['messages'])
    assert any(m['body']=='SHARED OWNER FINAL'for m in current['messages']),current['messages']
    assert not any('DO NOT SHOW PROCESS'in m['body']for m in current['messages'])
    request=starts(case)[0]['params']['turnStart']['request'];assert request['threadId']==thread and request['input'][1]['type']=='image'and request['clientUserMessageId']
    assert request['input'][0].get('text_elements')==[],'desktop optimistic input requires text_elements'
    if mode=='snapshot-drop':
     assert read_json(case/'owner-state.json')['settings']['approvalPolicy']=='on-request','read-only reconnection must preserve permission changes'
    if mode in ['desktop','phone']:
     applied=json.loads((case/'owner-state.json').read_text())['settings'];assert applied['model']=='fixture-new'and applied['effort']=='low'and applied['serviceTier']=='priority';assert applied['approvalPolicy']=='never'and applied['sandboxPolicy']['type']=='dangerFullAccess'and applied['collaborationMode']['settings']['developer_instructions']=='KEEP INSTRUCTIONS'
    code,repeated=h.api(origin,'/chatgpt',{'op':'send',**payload},r['token']);assert code==200 and repeated is True and len(starts(case))==1
    shutdown(p,origin,r);env['LINGER_TEST_RESUME_TOKEN']=r['token'];p,origin,r=host(case,profile,env)
    code,repeated=h.api(origin,'/chatgpt',{'op':'send',**payload},r['token']);assert code==200 and repeated is True and len(starts(case))==1
   else:
    assert not starts(case),(mode,value)
    assert current['messages'][0]['body'].startswith('ORIGINAL ANSWER'),(mode,current['messages'])
    if mode=='unknown':assert current['chatgptNativeReceipt']['status']=='unknown'
   assert all(v['method']!='turn/start'for v in jsonl(case/'sdk.jsonl'))
   shutdown(p,origin,r);report['checks'].append({'name':mode,'passed':True,'ownerStarts':len(starts(case)),'readerStarts':0});print('PASS: '+mode,flush=True)
  report['passed']=True
 finally:
  for p,log in hosts+children:
   if p.poll()is None:p.terminate();p.wait(timeout=10)
   log.close()
  for pipe in pipes:remove_owner_pipe(pipe)
  (root/'result.json').write_text(json.dumps(report,indent=2));print(json.dumps({'output':str(root),**report}),flush=True)

if __name__=='__main__':main()
