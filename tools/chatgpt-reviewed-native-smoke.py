"""Reviewed regressions through the real native owner and private zero-model SDK."""
import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import sys
import time
import traceback
import urllib.parse
import uuid


def load(name, filename):
    spec=importlib.util.spec_from_file_location(name,Path(__file__).with_name(filename))
    module=importlib.util.module_from_spec(spec);spec.loader.exec_module(module);return module


def reviewed_sdk(base):
    changes=[
        ('id:p.clientUserMessageId,clientUserMessageId:p.clientUserMessageId','id:crypto.randomUUID(),clientId:p.clientUserMessageId'),
        ('keys:Object.keys(p)});','keys:Object.keys(p),itemsView:p.itemsView,cursor:p.cursor});'),
        ('case "thread/turns/list":','''case "thread/turns/list":
        if(config.mode==="review-queue"&&!fs.existsSync(path.join(cwd,"reconcile.flag"))){emit({id:r.id,error:{code:-32000,message:"fixture_history_offline"}});break;}
        if(config.mode.startsWith("review-")){
          if(!p.cursor)reply(r,{data:[{id:"newer-unrelated-turn",status:"completed",items:p.itemsView==="full"?[{type:"userMessage",id:crypto.randomUUID(),clientId:"unrelated-client"},{type:"agentMessage",id:"unrelated-final",phase:"final_answer",text:"UNRELATED_FINAL"}]:[]}],nextCursor:"review-older"});
          else reply(r,{data:[...state.turns].reverse().map(t=>({...t,items:p.itemsView==="full"?t.items:[]})),nextCursor:null});break;
        }
        '''),
        ('if(config.mode==="unknown-alive"){\n          log','''if(config.mode==="review-recovery"||config.mode==="review-commentary"){
          reply(r,{turn:{id:turn.id,status:"inProgress"}});event("turn/started",{turn:{id:turn.id,status:"inProgress"}});
          event("item/agentMessage/delta",{turnId:turn.id,itemId:"partial-"+turn.id,delta:"PARTIAL"});
          const dispatch=/^Dispatch: (.+)$/m.exec(text)?.[1];
          const final=dispatch?"RECOVERED_FINAL\\n```linger-workflow-result\\n"+JSON.stringify({version:1,dispatchId:dispatch,status:"completed",summary:"RECOVERED_FINAL",review:null})+"\\n```":"RECOVERED_FINAL";
          turn.status="completed";turn.items.push({type:"agentMessage",id:"full-final-"+turn.id,phase:config.mode==="review-commentary"?"commentary":"final_answer",text:final});save();
          setTimeout(()=>{log({event:"accepted-partial-disconnect",clientId:turn.items[0].clientId,serverItemId:turn.items[0].id});process.exit(17);},800);break;
        }
        if(config.mode==="review-queue"&&state.turns.length===2){turn.status="completed";turn.items.push({type:"agentMessage",id:"full-final-"+turn.id,phase:"final_answer",text:"QUEUE_A_FINAL"});save();log({event:"queue-lost-ack"});process.stdout.write("{fixture_invalid_json}\\n");break;}
        if(config.mode==="unknown-alive"){
          log'''),
        ('if(config.mode==="hold"&&state.turns.length===1){','if(config.mode==="review-mcp"){mcpWait(turn);}else if((config.mode==="hold"||config.mode==="review-queue")&&state.turns.length===1){'),
    ]
    for old,new in changes:
        assert base.count(old)==1,'fixture extension anchor changed: '+old
        base=base.replace(old,new)
    base=base.replace('config.mode==="review-recovery"||config.mode==="review-commentary"','config.mode==="review-recovery"||config.mode==="review-commentary"||config.mode==="review-failed"')
    base=base.replace('turn.status="completed";turn.items.push({type:"agentMessage",id:"full-final-"+turn.id,phase:config.mode==="review-commentary"?"commentary":"final_answer",text:final});save();',
        'turn.status=config.mode==="review-failed"?"failed":"completed";turn.error=config.mode==="review-failed"?{message:"confirmed fixture SDK failure"}:null;turn.items.push({type:"agentMessage",id:"full-final-"+turn.id,phase:config.mode==="review-recovery"?"final_answer":"commentary",text:final});save();')
    return 'if(process.argv.includes("--fixture-syntax-only"))process.exit(0);\n'+base


def run(args):
    helpers=load('reviewed_host_helpers','chatgpt-dual-transport-live-check.py')
    faults=load('reviewed_sdk_helpers','chatgpt-dual-transport-fault-smoke.py')
    files=load('reviewed_file_helpers','chatgpt-file-change-native-smoke.py')
    helpers.stripped_environment();binary=Path(args.binary).resolve();assert binary.is_file()
    os.environ['LINGER_TEST_NATIVE_EXECUTABLE']=str(Path(args.node or shutil.which('node')).resolve())
    out=Path(args.output).resolve()/('run-'+uuid.uuid4().hex[:10]);out.mkdir(parents=True)
    report={'passed':False,'checks':[],'caseFilters':args.case or [],'fullSuite':not args.case,'modelTurnsStarted':0,'productionConnections':0,'binarySha256':hashlib.sha256(binary.read_bytes()).hexdigest()}
    host=None
    def checked(name,fn):
        if args.case and not any(selected in name for selected in args.case):return
        print('BEGIN '+name,flush=True)
        try:
            details=fn() or {};report['checks'].append({'name':name,'passed':True,**details});print('PASS '+name,flush=True)
        except Exception as error:
            report['checks'].append({'name':name,'passed':False,'error':str(error),'traceback':traceback.format_exc()});print('FAIL '+name+': '+str(error),flush=True)
    def fixture(name,mode,**config):
        cwd=out/name;cwd.mkdir();sdk=reviewed_sdk(faults.FAKE_SDK)
        if mode=='file-preview':sdk=files.sdk(sdk)
        (cwd/'app-server').write_text(sdk,encoding='utf-8');(cwd/'case.json').write_text(json.dumps({'mode':mode,**config}),encoding='utf-8')
        session=host.call('create',cwd=str(cwd),transport='silent')['sessionId'];return cwd,session
    def row(session):return helpers.row_of(host.state(session),session)
    def receipt(session):return row(session).get('chatgptNativeReceipt',{})
    def workflows(body):
        status,value=helpers.api(host.origin,'/workflows',body,host.control['token']);assert status==200,(status,value);return value
    def workflow_start(cwd,session):
        definition={'schemaVersion':1,'id':'reviewed-'+uuid.uuid4().hex,'revision':0,'name':'Reviewed history recovery','workspace':str(cwd),'runtimeFiles':[],'verificationCommands':[],
            'limits':{'maxReworks':0,'stepTimeoutMs':50000,'runTimeoutMs':60000},'steps':[{'id':'one','name':'One text','role':'text','target':{'engine':'chatgpt','transport':'silent','sessionId':session},'instruction':'Return the exact recovered final result.','inputs':[],'confirmAfter':False}]}
        return workflows({'action':'start','definition':definition,'requirement':'Zero-model ACKed partial/history fixture.'})['id']
    def restart(label):
        nonlocal host
        token=host.control['token'];profile=host.profile;host.close();host=None
        host=helpers.Host(binary,profile,out/('host-'+label+'-restart.log'),previous_token=token)
    try:
        host=helpers.Host(binary,out/'profile',out/'host.log')
        def ack_partial_final():
            cwd,session=fixture('ack-partial-final','review-recovery');run=workflow_start(cwd,session)
            helpers.wait_until(lambda:faults.logs(cwd,'accepted-partial-disconnect'),timeout=15,label='ACKed partial stream followed by disconnect')
            helpers.wait_until(lambda:any(m['role']=='assistant' and m['body'].startswith('PARTIAL') for m in row(session)['messages']),timeout=8,label='persisted partial before recovery')
            restart('accepted-final')
            final=helpers.wait_until(lambda:(lambda r:r if any('RECOVERED_FINAL' in a.get('body','') for a in r.get('artifacts',[])) else False)(workflows({'action':'get','runId':run})['run']),timeout=20,label='exact recovered workflow final')
            assert final['status'] in ('paused','succeeded') and final['attempts'][-1]['status']=='succeeded',final
            stored=row(session);users=[m for m in stored['messages'] if m['role']=='user'];answers=[m for m in stored['messages'] if m['role']=='assistant']
            assert len(users)==1 and users[0].get('workflowDispatchId');assert any('RECOVERED_FINAL' in m['body'] and not m['body'].startswith('PARTIAL') for m in answers),answers
            assert any('RECOVERED_FINAL' in a.get('body','') and a.get('dispatchId')==users[0]['workflowDispatchId'] for a in final.get('artifacts',[]));assert len(faults.logs(cwd,'turn/start'))==1
            rpc=[r for r in faults.logs(cwd,'request') if r['method']=='thread/turns/list'];assert len(rpc)>=2 and all(r.get('itemsView')=='full' for r in rpc);assert any(r.get('cursor')=='review-older' for r in rpc)
            evidence=faults.logs(cwd,'accepted-partial-disconnect')[0];assert evidence['clientId']!=evidence['serverItemId']
            return {'sessionId':session,'runId':run,'turnStarts':1,'historyItemsView':'full','targetOnOlderPage':True}
        checked('R1 accepted ACK+partial disconnect restores full exact paginated final and workflow dispatch',ack_partial_final)

        def commentary_uncertain():
            cwd,session=fixture('ack-commentary','review-commentary');run=workflow_start(cwd,session)
            helpers.wait_until(lambda:faults.logs(cwd,'accepted-partial-disconnect'),timeout=15,label='commentary-only terminal disconnect')
            restart('commentary-only')
            helpers.wait_until(lambda:any(r.get('method')=='thread/turns/list' and r.get('cursor')=='review-older' for r in faults.logs(cwd,'request')),timeout=15,label='commentary full history inspected by Recover')
            final=helpers.wait_until(lambda:(lambda r:r if r['status'] in ('needs_reconcile','failed','needs_input','succeeded') else False)(workflows({'action':'get','runId':run})['run']),timeout=20,label='uncertain workflow reconciliation')
            assert final['status']=='needs_reconcile',final
            assert all(attempt.get('status')!='failed' for attempt in final.get('attempts',[])),final
            assert len(faults.logs(cwd,'turn/start'))==1;assert not final.get('artifacts')
            return {'sessionId':session,'runId':run,'status':final['status']}
        checked('R1 terminal commentary without current final stays NeedsReconcile without failed attempt/retry',commentary_uncertain)

        def confirmed_failure():
            cwd,session=fixture('ack-sdk-failed','review-failed');run=workflow_start(cwd,session)
            helpers.wait_until(lambda:faults.logs(cwd,'accepted-partial-disconnect'),timeout=15,label='confirmed SDK failed history')
            restart('sdk-failed')
            final=helpers.wait_until(lambda:(lambda r:r if r['status'] in ('failed','needs_input','succeeded') else False)(workflows({'action':'get','runId':run})['run']),timeout=20,label='confirmed SDK failure workflow state')
            assert final['status'] in ('failed','needs_input'),final
            assert any(attempt.get('status')=='failed' for attempt in final.get('attempts',[])),final
            assert len(faults.logs(cwd,'turn/start'))==1;return {'sessionId':session,'runId':run,'status':final['status']}
        checked('R1 confirmed SDK failed history follows failure path rather than uncertain reconciliation',confirmed_failure)

        def late_source():
            cwd,session=fixture('late-rollout','file-preview');assert host.call('send',sessionId=session,text='owned file intent',deliveryId='late-file') is True
            shown=helpers.wait_until(lambda:host.state(session).get('composerLive',{}).get(session,{}).get('pendingDecision'),timeout=15,label='file supplement before rollout')
            def native(**body):
                status,value=host.mobile('/api/mirror/archive',{'composerId':session,'kind':'native',**body});assert status==200,(status,value);return value
            first=native(since=0);assert first['totalSteps']==1;old_cursor=first['cursor'];old_generation=first['sourceGeneration']
            records=[{'type':'session_meta','payload':{'id':shown['threadId'],'cwd':str(cwd)}},{'type':'event_msg','payload':{'type':'task_started','turn_id':shown['turnId']}},{'type':'event_msg','payload':{'type':'item_completed','item':{'id':shown['itemId'],'type':'FileChange','status':'completed','changes':{'fixture.txt':{'type':'update','unified_diff':'@@ -1 +1 @@\n-old\n+CANONICAL_VISIBLE'}}}}}]
            (cwd/'fake-rollout.jsonl').write_text(''.join(json.dumps(r)+'\n' for r in records),encoding='utf-8')
            for _ in range(2):
                page=helpers.wait_until(lambda:(lambda v:v if v.get('sourceGeneration')!=old_generation else False)(native(since=old_cursor,sourceGeneration=old_generation)),timeout=15,label='late own rollout source switch')
                assert page['reset'] is True and page['totalSteps']==1 and len(page['steps'])==1,page
            row_file=page['steps'][0];assert row_file['facet']['sourceThreadId']==shown['threadId'] and row_file['facet']['sourceTurnId']==shown['turnId'] and row_file['facet']['sourceItemId']==shown['itemId']
            assert native(since=page['cursor'],sourceGeneration=page['sourceGeneration'])['sourceGeneration']==page['sourceGeneration']
            host.call('stop',sessionId=session);return {'sessionId':session,'oldCursor':old_cursor,'newCursor':page['cursor'],'independentClientsReset':2}
        checked('R2 supplement-only source becomes exact canonical history with independent client resets and no duplicate',late_source)

        def phone_unknown():
            cwd,session=fixture('phone-unknown-head','review-queue');assert host.call('send',sessionId=session,text='initial hold',deliveryId='initial-hold') is True
            for label in ['A','B']:
                status,value=host.mobile('/api/reply',{'sessionId':session,'text':label,'queue':True,'requestId':'review-phone-'+label});assert status in (200,202),(status,value)
            helpers.wait_until(lambda:len(host.state(session).get('outbox',[]))==2,timeout=10,label='two durable phone intents')
            (cwd/'release.flag').write_text('release',encoding='utf-8')
            def unknown():
                items=host.state(session).get('outbox',[]);return items if len(items)==2 and items[0].get('status')=='unknown' else False
            items=helpers.wait_until(unknown,timeout=20,label='A unknown remains ahead of B');a,b=items;assert a['requestId']=='review-phone-A'
            for route in ['/api/outbox/update','/api/outbox/hold']:
                status,value=host.mobile(route,{'sessionId':session,'id':a['id'],'text':'MUST_NOT_REPLACE_A'});assert status==409,(route,status,value)
            persisted=json.loads((host.profile/'mobile-outbox.json').read_text(encoding='utf-8'));assert persisted[session][0]['text']=='A' and persisted[session][0]['deliveryId']=='review-phone-A' and persisted[session][0]['status']=='unknown'
            for _ in range(2):
                host.mobile('/api/reply-status?requestId=review-phone-A&sessionId='+urllib.parse.quote(session))
            assert len(faults.logs(cwd,'turn/start'))==2,'unknown status checks cannot start A or bypass with B'
            (cwd/'reconcile.flag').write_text('available',encoding='utf-8')
            def accepted():
                status,value=host.mobile('/api/reply-status?requestId=review-phone-A&sessionId='+urllib.parse.quote(session));return value if value.get('accepted') and value.get('ok') else False
            helpers.wait_until(accepted,timeout=20,label='GET original native ledger accepts A')
            helpers.wait_until(lambda:len(faults.logs(cwd,'turn/start'))==3 and not host.state(session).get('outbox'),timeout=20,label='B automatically wakes exactly once')
            assert [r['text'] for r in faults.logs(cwd,'turn/start')]==['initial hold','A','B'];return {'sessionId':session,'turnStarts':3,'originalDeliveryId':'review-phone-A'}
        checked('R6 actual phone unknown A persists immutable original ID and GET reconciliation wakes B once',phone_unknown)

        def boot_parked():
            nonlocal host
            cases=[]
            for status in ['completed','accepted']:
                cwd,session=fixture('boot-'+status,'early');host.call('send',sessionId=session,text='before boot',deliveryId='boot-'+status)
                helpers.wait_until(lambda:receipt(session).get('status')=='completed',timeout=10,label='seed completed receipt');cases.append((cwd,session,status))
            token=host.control['token'];profile=host.profile;host.close();host=None
            sessions_path=profile/'sessions.json';stored=json.loads(sessions_path.read_text(encoding='utf-8'))
            for cwd,session,status in cases:
                target=next(s for s in stored['sessions'] if s['id']==session);target['chatgptNativeReceipt']['status']=status
                (cwd/'app-server').write_text('process.exit(23);\n',encoding='utf-8')
            sessions_path.write_text(json.dumps(stored),encoding='utf-8')
            (profile/'waits.json').write_text(json.dumps({'waits':[{'sessionId':session,'requestId':'parked-'+status,'message':'old parked '+status,'prompt':'','enqueuedAt':1} for _,session,status in cases]}),encoding='utf-8')
            started=time.monotonic();host=helpers.Host(binary,profile,out/'host-restarted.log',previous_token=token)
            for _,session,_ in cases:
                helpers.wait_until(lambda:not host.call('wait_state',sessionId=session).get('sessionQueueCounts',{}).get(session),timeout=8,label='offline parked wait cleanup')
            boot_log=(out/'host-restarted.log').read_text(encoding='utf-8',errors='replace')
            assert all('[wait] restore waiting session='+session in boot_log for _,session,_ in cases),'the fixture must actually restore both waits before testing cleanup'
            assert time.monotonic()-started<15,'must not wait for old 90-second wait timeout'
            cwd,session,_=cases[0];(cwd/'app-server').write_text(reviewed_sdk(faults.FAKE_SDK),encoding='utf-8')
            assert host.call('send',sessionId=session,text='fresh after parked cleanup',deliveryId='fresh-after-boot') is True
            helpers.wait_until(lambda:receipt(session).get('status')=='completed',timeout=10,label='fresh turn after offline parked cleanup')
            return {'bootReceiptStatuses':['completed','accepted'],'parkedCleanupSeconds':round(time.monotonic()-started,2)}
        checked('R3 normal boot clears offline silent parked waits for accepted/completed receipts and accepts a fresh sentence',boot_parked)

        def live_wait():
            cwd,session=fixture('live-mcp-preserved','review-mcp');host.call('send',sessionId=session,text='first live',deliveryId='live-first')
            helpers.wait_until(lambda:host.call('wait_state',sessionId=session).get('sessionQueueCounts',{}).get(session),timeout=15,label='fresh real private MCP reply channel')
            assert host.call('send',sessionId=session,text='resolve fresh live tx',deliveryId='live-second') is True
            reply=helpers.wait_until(lambda:faults.logs(cwd,'private-mcp-reply'),timeout=10,label='fresh live MCP preserved and resolved')
            assert 'resolve fresh live tx' in reply[0]['text'];assert len(faults.logs(cwd,'turn/start'))==1
            return {'sessionId':session,'turnStarts':1,'privateMcpReplyCount':1}
        checked('R3 live MCP reply_tx survives silent cleanup and receives the next message in the same native turn',live_wait)

        def command_durability():
            nonlocal host
            host.close();host=None
            host=helpers.Host(binary,out/'mutation-profile',out/'host-mutations.log')
            cwd,session=fixture('commands-write-failure','hold');host.call('send',sessionId=session,text='owned held turn',deliveryId='commands-first')
            status,value=host.mobile('/api/reply',{'sessionId':session,'text':'durable queued intent','queue':True,'requestId':'commands-queued'});assert status in (200,202),(status,value)
            helpers.wait_until(lambda:len(host.state(session).get('outbox',[]))==1,timeout=10,label='command cancellation specimen queued')
            blocked=host.profile/'mobile-outbox.json.tmp';blocked.mkdir()
            def persisted_session_exists():
                return any(s['id']==session for s in json.loads((host.profile/'sessions.json').read_text(encoding='utf-8'))['sessions'])
            for body in [{'op':'delete','sessionId':session},{'op':'clear_all'},{'op':'set_mobile_enabled','enabled':False}]:
                status,value=helpers.api(host.origin,'/chatgpt',body,host.control['token'])
                assert status==409 and value.get('error','').startswith('outbox_persist_failed:'),(body,status,value)
                assert persisted_session_exists(),'failed queue cancellation cannot delete Store rows'
                assert json.loads((host.profile/'settings.json').read_text(encoding='utf-8'))['mobileSyncEnabled'] is True,'failed cancellation cannot acknowledge disabled sync'
                assert host.mobile('/api/state')[0]==200 and len(host.state(session).get('outbox',[]))==1
            assert not any(r['method']=='turn/interrupt' for r in faults.logs(cwd,'request')),'failed cancellation must precede destructive session stop'
            blocked.rmdir();host.call('delete',sessionId=session);assert not persisted_session_exists()
            assert not host.state().get('outboxCounts')
            host.call('create',cwd=str(cwd),transport='silent');host.call('clear_all');assert host.state()['sessions']==[]
            host.call('set_mobile_enabled',enabled=False)
            assert json.loads((host.profile/'settings.json').read_text(encoding='utf-8'))['mobileSyncEnabled'] is False
            assert host.mobile('/api/state')[0]==403
            restart('durable-commands');assert host.state()['sessions']==[] and not host.state().get('outboxCounts'),'successful deletion/cancellation cannot resurrect at restart'
            return {'failedCommands':['delete','clear_all','set_mobile_enabled'],'positiveCommands':3,'restartOutboxEmpty':True}
        checked('R6 production delete/clear/disable fail before Store mutation on outbox IO failure and succeed durably after recovery',command_durability)
        report['passed']=bool(report['checks']) and all(check['passed'] for check in report['checks'])
    finally:
        if host:
            host.close();report['hostExited']=host.process.poll() is not None
        (out/'result.json').write_text(json.dumps(report,ensure_ascii=False,indent=2),encoding='utf-8');print(json.dumps({'passed':report['passed'],'output':str(out)}),flush=True)
    return report['passed']


if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__);parser.add_argument('--binary',required=True);parser.add_argument('--node');parser.add_argument('--case',action='append',help='Optional case name substring for a focused rerun; omit for all eight groups.');parser.add_argument('--output',default='.linger-recon/dual-transport-implementation/reviewed-native-tests')
    try:sys.exit(0 if run(parser.parse_args()) else 1)
    except Exception as error:print(type(error).__name__+': '+str(error),file=sys.stderr);sys.exit(1)
