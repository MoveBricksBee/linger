"""Regression for foreign turns, stale snapshots and stopping a blocked reader.
Real Debug host + private IPC/SDK fixtures. No production or model connections.
"""
import argparse,importlib.util,json,os,shutil,subprocess,time,uuid
from pathlib import Path

def load(name,path):
 spec=importlib.util.spec_from_file_location(name,path);m=importlib.util.module_from_spec(spec);spec.loader.exec_module(m);return m

def main():
 parser=argparse.ArgumentParser(description=__doc__);parser.add_argument('--binary',required=True,type=Path);parser.add_argument('--modes',nargs='+');args=parser.parse_args()
 tools=Path(__file__).resolve().parent;f=load('shared_fixture',tools/'chatgpt-shared-owner-smoke.py');h=load('shared_helpers',tools/'chatgpt-dual-transport-live-check.py');h.stripped_environment()
 root=Path('.linger-recon/shared-owner-fault-tests').resolve()/('run-'+uuid.uuid4().hex[:10]);root.mkdir(parents=True);node=shutil.which('node');report={'passed':False,'checks':[],'productionConnections':0,'cdpConnections':0,'modelCalls':0}
 def read(path):
  deadline=time.monotonic()+3
  while True:
   try:return json.loads(path.read_text(encoding='utf-8'))
   except (OSError,ValueError):
    if time.monotonic()>=deadline:raise
    time.sleep(.01)
 def write(path,s):path.write_text(json.dumps(s),encoding='utf-8')
 try:
  for mode in args.modes or ['foreign-turn','later-foreign-turn','stale-busy','stop-during-read','stop-unknown','observe-completed','mismatched-client-history','recover-decision','recover-resolved-decision','observer-decision','decision-reconnect']:
   case=root/mode;case.mkdir();profile=case/'profile';profile.mkdir();thread=str(uuid.uuid4());sid='chatgpt-review-fixture';pipe=f.owner_pipe()
   external=mode in ['foreign-turn','observe-completed','mismatched-client-history','recover-decision','recover-resolved-decision','observer-decision']
   state={'thread':thread,'mode':'lost-ack'if mode=='stop-unknown'else'review','settings':{'model':'fixture','effort':'high','serviceTier':'default','approvalPolicy':'never','sandboxPolicy':{'type':'dangerFullAccess'}},'active':external,'turns':[{'id':'external-turn','status':'inProgress','items':[]}]if external else[]}
   if mode=='observe-completed':state['settings'].update(approvalPolicy='on-request',sandboxPolicy={'type':'workspaceWrite'})
   if mode=='mismatched-client-history':state['turns'][0]['items']=[{'type':'userMessage','id':'foreign-user','clientId':'foreign-client'}]
   if mode in ['recover-decision','recover-resolved-decision']:state['turns'][0]['items']=[{'type':'userMessage','id':'restored-user','clientId':'restored-client'}]
   if mode in ['recover-decision','recover-resolved-decision','observer-decision']:
    state['requests']=[{'id':701,'method':'item/commandExecution/requestApproval','params':{'threadId':thread,'command':'printf RESTORED_APPROVAL',**({'turnId':'external-turn'}if mode!='observer-decision'else{})}}]
   if mode=='recover-resolved-decision':state['expireDecision']=True
   write(case/'owner-state.json',state)
   owner=f.OWNER.replace("if(r.type==='broadcast'){send", "if(r.type==='broadcast'){if(s.mute)continue;send")
   owner=owner.replace('requests:[]','requests:s.requests||[]')
   owner=owner.replace("if(r.type==='broadcast'){", "if(r.type==='broadcast'){if(s.dropSnapshot){s.dropSnapshot=false;save(s);socket.destroy();continue;}")
   owner=owner.replace("if(r.type==='broadcast'){", "if(r.type==='broadcast'){if(s.expireDecision){s.snapshotCount=(s.snapshotCount||0)+1;if(s.snapshotCount>1)s.requests=[];save(s);}")
   owner=owner.replace("s.turns.unshift(turn);save(s);result=", "turn.status='inProgress';s.active=true;turn.items=turn.items.filter(i=>i.type!=='agentMessage');s.turns.unshift(turn);save(s);result=")
   owner=owner.replace("}else throw Error('Unexpected owner request '+r.method);", "}else if(r.method==='thread-follower-interrupt-turn'){s.active=false;s.turns[0].status='interrupted';save(s);result={ok:true,interruptedTurnId:r.params.expectedTurnId};}else throw Error('Unexpected owner request '+r.method);")
   owner=owner.replace("}else throw Error('Unexpected owner request '+r.method);", "}else if(r.method==='thread-follower-command-approval-decision'){if(r.params.requestId!==701||r.params.decision!=='decline')throw Error('Unexpected decision');s.requests=[];s.active=false;s.turns[0].status='interrupted';save(s);result={ok:true};}else throw Error('Unexpected owner request '+r.method);")
   if mode=='decision-reconnect':owner=owner.replace('s.turns.unshift(turn);save(s);result=',"s.turns.unshift(turn);s.requests=[{id:701,method:'item/commandExecution/requestApproval',params:{threadId:s.thread,turnId:turn.id,command:'printf FIRST_APPROVAL'}}];save(s);result=")
   if mode=='stop-during-read':
    owner=owner.replace("s.active=false;s.turns[0].status='interrupted';save(s);result={ok:true","setTimeout(()=>{const next=read();next.active=false;next.turns[0].status='interrupted';save(next)},300);result={ok:true")
    broadcast=f.OWNER.split("if(r.type==='broadcast'){",1)[1].split(';continue;}',1)[0]
    broadcast='send(socket,'+broadcast.split('send(socket,',1)[1]
    broadcast=broadcast.replace('requests:[]','requests:s.requests||[]')
    owner=owner.replace("if(r.type==='broadcast'){", "if(r.type==='broadcast'){if(s.active){fs.writeFileSync(path.join(root,'read-blocked'),'true');setTimeout(()=>{const s=read();"+broadcast+";},4000);continue;}")
   (case/'owner.cjs').write_text(owner);sdk=f.SDK
   (case/'app-server').write_text(sdk)
   row={'id':sid,'title':'Review','workspace':str(case),'workspace_source':'authoritative','pinned':False,'platform':'chatgpt','draft':False,'chatgptTransport':'silent','chatgptThreadId':thread,'pageThreadId':thread,'messages':[{'id':'original','role':'assistant','body':'ORIGINAL ANSWER','ts':1}]}
   if mode=='observe-completed':row.update(chatgptNativeConnection='sharedOwner',chatgptNativeReceipt={'ownerKind':'shared','status':'completed','clientUserMessageId':'older','turnId':'older-turn'})
   if mode=='mismatched-client-history':row.update(chatgptNativeConnection='sharedOwner',chatgptNativeReceipt={'ownerKind':'shared','status':'unknown','clientUserMessageId':'local-client','turnId':'external-turn','deliveryId':'local-unknown','text':'UNCONFIRMED LOCAL INTENT','images':[],'at':1})
   if mode=='observer-decision':row.update(chatgptNativeConnection='sharedOwner',chatgptNativeReceipt={'ownerKind':'shared','status':'completed','clientUserMessageId':'older','turnId':'older-turn'})
   if mode in ['recover-decision','recover-resolved-decision']:row.update(chatgptNativeConnection='sharedOwner',chatgptNativeReceipt={'ownerKind':'shared','status':'accepted','clientUserMessageId':'restored-client','turnId':'external-turn','deliveryId':'restored-owned','text':'RESTORED LOCAL INTENT','images':[],'at':2,'afterMessageId':'original'})
   write(profile/'sessions.json',{'sessions':[row],'activeSessionId':sid});token=uuid.uuid4().hex;write(profile/'control.json',{'token':token,'pid':0})
   os.environ.update(LINGER_TEST_NATIVE_EXECUTABLE=node,LINGER_TEST_SHARED_OWNER_PIPE=pipe,LINGER_TEST_RESUME_TOKEN=token,CODEX_HOME=str(case/'codex-home'),LOCALAPPDATA=str(case/'local'))
   log=open(case/'owner.log','wb');ownerp=subprocess.Popen([node,str(case/'owner.cjs'),str(case),pipe],stdout=log,stderr=log,creationflags=f.CREATE_NO_WINDOW);host=None
   def stored():return read(profile/'sessions.json')['sessions'][0]
   def calls():return [json.loads(l)for l in (case/'owner.jsonl').read_text().splitlines()]
   def starts():return sum(r['method']=='thread-follower-start-turn'for r in calls())
   def user_count():return sum(m['role']=='user'for m in stored()['messages'])
   def original_preserved():return next(m for m in stored()['messages']if m['id']=='original')['body']=='ORIGINAL ANSWER'
   def card():return host.state(sid).get('composerLive',{}).get(sid,{}).get('pendingDecision')
   def reject(bubble):return h.api(host.origin,'/chatgpt',{'op':'decision','sessionId':sid,'bubbleId':bubble,'kind':'run_terminal','action':'reject'},host.control['token'])
   def complete(text,muted=False):
    s=read(case/'owner-state.json');s['active']=False;s['mute']=muted;s['turns'][0]['status']='completed';s['turns'][0]['items'].append({'type':'agentMessage','id':'final-'+str(len(s['turns'])),'phase':'final_answer','text':text});write(case/'owner-state.json',s)
   try:
    h.wait_until(lambda:(case/'owner-ready.json').exists(),timeout=10);host=h.Host(args.binary.resolve(),profile,case/'host.log',token)
    send=lambda delivery:h.api(host.origin,'/chatgpt',{'op':'send','sessionId':sid,'text':'draft from Linger','images':[],'deliveryId':delivery},host.control['token'])
    code,value=(h.api(host.origin,'/chatgpt',{'op':'observe','sessionId':sid},host.control['token'])if mode in ['observe-completed','mismatched-client-history','recover-decision','recover-resolved-decision','observer-decision']else send('first'))
    if mode=='recover-resolved-decision':
     assert(code,value)==(200,True)
     h.wait_until(lambda:user_count()==1,timeout=8,label='exact local receipt restored')
     time.sleep(1)
     assert not card(),'a decision resolved during recovery cannot reappear after receipt acceptance'
     assert read(case/'owner-state.json')['snapshotCount']>1 and original_preserved()and starts()==0
     assert not any(r['method']=='thread-follower-command-approval-decision'for r in calls())
     outcome={'resolvedApprovalNotRevived':True,'ownerDecisions':0,'ownerStarts':0}
    elif mode=='recover-decision':
     assert(code,value)==(200,True)
     decision=h.wait_until(card,timeout=10,label='approval restored after exact receipt recovery')
     assert decision['kind']=='run_terminal'and user_count()==1 and starts()==0
     assert reject(decision['bubbleId'])[0]==200
     h.wait_until(lambda:not read(case/'owner-state.json')['requests'],timeout=5,label='one explicit owner decision')
     assert sum(r['method']=='thread-follower-command-approval-decision'for r in calls())==1 and original_preserved()
     outcome={'ownedApprovalRestored':True,'ownerDecisions':1,'ownerStarts':0}
    elif mode=='observer-decision':
     assert(code,value)==(200,True)
     observed=h.wait_until(card,timeout=8,label='scoped external decision')
     assert observed.get('observed')is True and observed.get('observedTurnId')=='external-turn'
     assert user_count()==0 and starts()==0
     reply=reject(observed['bubbleId']);assert reply[0]==200
     assert reply[1].get('status')=='accepted' and reply[1].get('receiptLevel')=='native-owner-ack',reply
     h.wait_until(lambda:not read(case/'owner-state.json')['requests'],timeout=5,label='external decision accepted by original owner')
     assert sum(r['method']=='thread-follower-command-approval-decision'for r in calls())==1 and user_count()==0 and starts()==0
     assert stored()['chatgptNativeReceipt']['turnId']=='older-turn','answer must not claim ownership of the external turn'
     outcome={'scopedExternalApproval':True,'ownerDecisions':1,'ownerStarts':0,'localUserMessages':0}
    elif mode=='decision-reconnect':
     assert(code,value)==(200,True)
     first=h.wait_until(card,timeout=8,label='first owner approval')
     s=read(case/'owner-state.json');s['requests'][0]['params']['command']='printf REPLACED_APPROVAL';s['dropSnapshot']=True;write(case/'owner-state.json',s)
     second=h.wait_until(lambda:(lambda current:current if current and current['bubbleId']!=first['bubbleId']else None)(card()),timeout=12,label='fresh decision generation after reconnect')
     assert reject(first['bubbleId'])[0]==409,'a pre-disconnect card must expire even if the owner reused its request id'
     assert reject(second['bubbleId'])[0]==200
     h.wait_until(lambda:not read(case/'owner-state.json')['requests'],timeout=5,label='new owner approval answered')
     assert sum(r['method']=='thread-follower-command-approval-decision'for r in calls())==1 and starts()==1 and original_preserved()
     outcome={'oldApprovalExpired':True,'ownerDecisions':1,'ownerStarts':1}
    elif mode=='mismatched-client-history':
     assert(code,value)==(200,True)
     h.wait_until(lambda:(case/'owner.jsonl').exists()and len(calls())>=3,timeout=8,label='owner identity check')
     time.sleep(1.5)
     assert stored()['chatgptNativeReceipt']['status']=='unknown','another client cannot accept a local delivery merely by sharing its turn id'
     assert user_count()==0 and len(stored()['messages'])==1 and original_preserved(),'mismatched history must not insert a local user bubble'
     complete('FOREIGN FINAL');time.sleep(1.5)
     assert stored()['chatgptNativeReceipt']['status']=='unknown'and user_count()==0 and starts()==0 and original_preserved()
     outcome={'exactTurnStillRequiresClientIdentity':True,'localIntentNotAdopted':True,'ownerStarts':0}
    elif mode=='observe-completed':
     assert(code,value)==(200,True)
     h.wait_until(lambda:host.state(sid)['waitSnapshot'].get('sessionRuntimeStatuses',{}).get(sid,{}).get('status')=='replying',timeout=8,label='read-only restored observer')
     assert sid not in host.state(sid)['stoppableSessionIds'],'observing an external turn cannot grant an owned stop target'
     assert not (case/'sdk.jsonl').exists(),'read-only restoration must not create an SDK connection'
     assert read(case/'owner-state.json')['settings']['approvalPolicy']=='on-request'
     code,stopped=h.api(host.origin,'/chatgpt',{'op':'stop','sessionId':sid},host.control['token'])
     assert code==409 and stopped.get('error'),'read-only observation must not report an external turn as stopped'
     assert read(case/'owner-state.json')['active']and not any(r['method']=='thread-follower-interrupt-turn'for r in calls())
     complete('EXTERNAL ANSWER MUST STAY EXTERNAL')
     h.wait_until(lambda:host.state(sid)['waitSnapshot'].get('sessionRuntimeStatuses',{}).get(sid) is None,timeout=8,label='observed completion')
     assert original_preserved()and user_count()==0 and starts()==0 and len(stored()['messages'])==1
     assert stored()['chatgptNativeReceipt']['status']=='completed'
     outcome={'restoredReadOnlyObserver':True,'permissionsUnchanged':True,'externalAnswerNotImported':True,'ownerStarts':0}
    elif mode=='foreign-turn':
     assert (code,value)==(200,False),(code,value)
     h.wait_until(lambda:host.state(sid)['waitSnapshot'].get('sessionRuntimeStatuses',{}).get(sid,{}).get('status')=='replying',timeout=4,label='exact external owner activity is visible without adopting its answer')
     stopped,receipt=h.api(host.origin,'/chatgpt',{'op':'stop','sessionId':sid},host.control['token'])
     assert stopped==409 and receipt.get('error'),receipt
     assert read(case/'owner-state.json')['active']and not any(r['method']=='thread-follower-interrupt-turn'for r in calls())
     complete('EXTERNAL DESKTOP ANSWER');time.sleep(1.8)
     assert original_preserved()and user_count()==0 and starts()==0,stored()
     assert send('after-external')==(200,True);complete('LOCAL FINAL');h.wait_until(lambda:stored().get('chatgptNativeReceipt',{}).get('status')=='completed',timeout=8)
     assert original_preserved()and user_count()==1 and starts()==1
     assert any(m['body']=='LOCAL FINAL'for m in stored()['messages'])
     outcome={'originalAnswerPreserved':True,'foreignAnswerNotImported':True,'localDeliveryAfterForeignTurn':True,'ownerStarts':1}
    elif mode=='later-foreign-turn':
     assert (code,value)==(200,True);complete('LOCAL FINAL');h.wait_until(lambda:stored().get('chatgptNativeReceipt',{}).get('status')=='completed',timeout=8)
     before=stored()['messages'];s=read(case/'owner-state.json');s['active']=True;s['turns'].insert(0,{'id':'later-external','status':'inProgress','items':[]});write(case/'owner-state.json',s);time.sleep(1.2);complete('LATER EXTERNAL FINAL');time.sleep(1.8)
     assert stored()['messages']==before,'external turn changed an already completed local answer';assert user_count()==1 and starts()==1
     outcome={'completedLocalHistoryUnchanged':True,'ownerStarts':1}
    elif mode=='stale-busy':
     assert (code,value)==(200,True),(code,value);time.sleep(1.3);complete('OWN FINAL',muted=True)
     h.wait_until(lambda:stored().get('chatgptNativeError')is not None,timeout=10,label='snapshot watchdog detach')
     assert stored().get('chatgptNativeReceipt',{}).get('status')!='completed','reader history cannot settle a turn without fresh owner evidence'
     assert not any(m['body']=='OWN FINAL'for m in stored()['messages']),'unconfirmed reader final must stay out of the chat'
     second=send('second');assert second[0]==409 and second[1].get('error')and second[1]is not False,second
     assert starts()==1 and user_count()==1
     s=read(case/'owner-state.json');s['mute']=False;write(case/'owner-state.json',s)
     assert send('second')==(200,True),'restored owner must be rediscovered';complete('SECOND FINAL');h.wait_until(lambda:stored().get('chatgptNativeReceipt',{}).get('status')=='completed',timeout=8)
     assert starts()==2 and user_count()==2 and send('second')==(200,True)and starts()==2
     assert sum(v['method']=='thread/resume'for v in [json.loads(l)for l in (case/'sdk.jsonl').read_text().splitlines()])>=3
     outcome={'snapshotWatchdogFired':True,'unavailableOwnerReturnsError':True,'restoredOwnerRediscovered':True,'noReplay':True,'ownerStarts':2}
    elif mode=='stop-unknown':
     assert code==409 and starts()==1,(code,value)
     code,receipt=h.api(host.origin,'/chatgpt',{'op':'stop','sessionId':sid},host.control['token'])
     assert code==200 and receipt.get('localStopped')is True and receipt.get('remoteConfirmed')is False,receipt
     complete('MUST NOT ADOPT AFTER LOCAL STOP');time.sleep(4.5)
     assert stored()['chatgptNativeReceipt'].get('localStopped')is True and stored()['chatgptNativeReceipt']['status']=='unknown'
     assert user_count()==0 and starts()==1 and original_preserved(),stored()['messages']
     assert not any('MUST NOT ADOPT'in m['body']for m in stored()['messages'])
     outcome={'unknownStoppedLocally':True,'lateHistoryNotAdopted':True,'ownerStarts':1}
    else:
     assert (code,value)==(200,True),(code,value);h.wait_until(lambda:(case/'read-blocked').exists(),timeout=8)
     code,value=h.api(host.origin,'/chatgpt',{'op':'stop','sessionId':sid},host.control['token']);time.sleep(.2)
     count=sum(r['method']=='thread-follower-interrupt-turn'for r in calls());assert code==200,(code,value)
     assert count==1 and not read(case/'owner-state.json')['active']and ownerp.poll()is None,(value,count)
     assert value.get('remoteConfirmed')is True,value
     assert stored()['chatgptNativeReceipt']['status']=='interrupted'and original_preserved()
     time.sleep(3.5);assert stored()['chatgptNativeReceipt']['status']=='interrupted'and starts()==1,'automatic recovery must not revive a user-stopped turn'
     outcome={'stopStatus':code,'writerInterrupted':True,'ownerProcessPreserved':True,'ownerInterrupts':count}
    assert stored()['chatgptTransport']=='silent'and stored()['chatgptThreadId']==thread
    assert not (case/'sdk.jsonl').exists()or all(json.loads(l)['method']!='turn/start'for l in (case/'sdk.jsonl').read_text().splitlines())
    report['checks'].append({'name':mode,'passed':True,**outcome});print('PASS: '+mode,flush=True)
   finally:
    if host:host.close()
    ownerp.terminate();ownerp.wait(timeout=5);log.close()
    f.remove_owner_pipe(pipe)
  report['passed']=True
 finally:
  (root/'result.json').write_text(json.dumps(report,indent=2));print(json.dumps({'output':str(root),**report}),flush=True)

if __name__=='__main__':main()
