"""Private real-Rust/CDP routing regression. No production clients or model calls."""
import argparse, hashlib, http.client, importlib.util, json, os, re, shutil, socket, sqlite3, subprocess, time, uuid
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
from pathlib import Path


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary',required=True,type=Path)
    mcp_cases=('mcp-stop','mcp-delivery-stop','mcp-fail')
    mcp_recovery_cases=('mcp-recover','mcp-recover-replay','mcp-recover-stop-only','mcp-recover-stop-only-replay',
        'mcp-recover-delivery-only')
    draft_stop_cases=('draft-stop-recover','draft-stop-recover-mcp-withdrawal')
    stop_failure_cases=('workflow-stop-failed','mcp-stop-failed')
    ordinary_mcp_stop_cases=('mcp-ordinary-stop-failed','mcp-ordinary-stop-only-failed')
    mcp_missing_checkpoint_case='mcp-delivery-only-recycle-after-log-recovery'
    mcp_rotation_cases=('mcp-delivery-only-recycle-after-log-rotation','mcp-phone-reply-recycle-after-log-rotation-stop-only')
    mcp_recycle_cases=('mcp-desktop-reply-crash-recycle','mcp-phone-reply-crash-recycle-stop-only',
        mcp_missing_checkpoint_case,*mcp_rotation_cases)
    mcp_reply_crash_cases=('mcp-desktop-reply-crash-stop','mcp-phone-reply-crash-stop-only',*mcp_recycle_cases)
    user_mcp_reply_cases=('mcp-desktop-reply-stop','mcp-phone-reply-stop','mcp-desktop-reply-stop-only',
        'mcp-phone-reply-stop-only',*mcp_reply_crash_cases)
    workflow_stop_scope_cases=('workflow-stop-replaced','workflow-stop-replaced-stop-only')
    workflow_reload_cases=('workflow-stop-reload','workflow-stop-reload-stop-only','workflow-stop-reload-replaced')
    workflow_stop_retry_cases=('workflow-stop-retry-reload','workflow-stop-retry-reload-replaced','workflow-stop-retry-bfcache')
    workflow_recovered_reload_case='workflow-stop-only-recover-reload'
    workflow_history_recovery_cases=('workflow-stop-only-recover-history','workflow-stop-only-recover-manual-input',
        workflow_recovered_reload_case)
    workflow_identity_cases=('workflow-receipt-other-trajectory','workflow-receipt-other-nanos')
    rewritten_mcp_case='mcp-delivery-only-rewritten-input'
    rewritten_log_only_cases=('workflow-accepted-log-only-rewritten-input','workflow-stop-only-log-rewritten-input')
    rewritten_compact_case='workflow-accepted-compact-rewritten-input'
    rewritten_input_cases=('workflow-accepted-rewritten-input',rewritten_mcp_case,rewritten_compact_case,*rewritten_log_only_cases)
    delivery_only_cases=('delivery-only','mcp-recover-delivery-only',rewritten_mcp_case,mcp_missing_checkpoint_case,mcp_rotation_cases[0])
    workflow_unclicked_case='workflow-send-before-click-stop-only'
    stop_only_cases=('stop-only','mcp-stop','mcp-recover-stop-only','mcp-recover-stop-only-replay',
        'ordinary-stop-failed-stop-only','workflow-stop-replaced-stop-only','workflow-stop-reload-stop-only',
        workflow_unclicked_case,*draft_stop_cases,*workflow_history_recovery_cases,'mcp-ordinary-stop-only-failed',
        'mcp-desktop-reply-stop-only','mcp-phone-reply-stop-only','mcp-phone-reply-crash-stop-only',mcp_recycle_cases[1],
        'workflow-stop-only-log-rewritten-input',mcp_rotation_cases[1])
    workflow_cases=('repair','recovery-order','replayed-unknown','stop-only','delivery-only',
        workflow_unclicked_case,*draft_stop_cases,*stop_failure_cases,*workflow_stop_scope_cases,*workflow_reload_cases,
        *mcp_cases,*mcp_recovery_cases,*workflow_stop_retry_cases,*workflow_history_recovery_cases,
        *workflow_identity_cases,*ordinary_mcp_stop_cases,*user_mcp_reply_cases,*rewritten_input_cases)
    recovery_cases=('same-page-recovery','ordinary-history','stop-recovery','stop-rollback')
    stop_retry_cases=('stop-before-click','stop-before-click-new-turn','stop-first-stale-page')
    receipt_order_cases=('receipt-order-ab','receipt-order-ba')
    reused_delivery_cases=('reuse-delivery-tail','reuse-delivery-tail-ambiguous')
    replacement_delivery_cases=('replace-delivery-tail','replace-delivery-tail-ambiguous','replace-delivery-tail-mismatched-id',
        *reused_delivery_cases)
    tracked_cases=('legacy-modern-stop','confirmed','late-summary','terminal-failure','ordinary-stop-failed','ordinary-stop-failed-stop-only',
        'tool-step-failure','send-before-click','send-before-click-same-page','stop-projection-latency','stop-cold-replacement',
        'stop-cold-compact-log',
        *workflow_cases,*recovery_cases,*receipt_order_cases,*stop_retry_cases,*replacement_delivery_cases)
    parser.add_argument('--case',choices=('all','phone','busy-image','retry-image','sectionless',*tracked_cases),default='all')
    parser.add_argument('--ui-source',type=Path,help='Use the UI helper embedded in the baseline binary')
    parser.add_argument('--desktop-only',action='store_true',help='Skip the HTTP phone send in the baseline routing scenario')
    parser.add_argument('--legacy-image-display',action='store_true',help='Resume a pre-upgrade image receipt without a saved preview')
    args=parser.parse_args()
    # LLVM may inline the flag comparison without storing its full string.
    if b'workflow_test_profile_must_be_new' not in args.binary.read_bytes():
        parser.error('--binary must be a Debug build with the isolated --workflow-host entry point')
    repo=Path(__file__).resolve().parents[1]
    spec=importlib.util.spec_from_file_location('cross_session_helpers',repo/'tools/chatgpt-dual-transport-live-check.py')
    helpers=importlib.util.module_from_spec(spec);spec.loader.exec_module(helpers)
    root=repo/'.linger-recon/cross-session-send'/('integration-'+uuid.uuid4().hex[:10])
    root.mkdir(parents=True);profile=root/'profile';profile.mkdir()
    fixture_home=root/'home';fixture_home.mkdir()
    workspace=root
    if args.case in workflow_cases:
        workspace=root/'project'
        workspace.mkdir()
        (workspace/'title.txt').write_text('before',encoding='utf-8')
        flags=getattr(subprocess,'CREATE_NO_WINDOW',0)
        for command in (['init','-b','main'],['add','title.txt'],
                        ['-c','user.name=Fixture','-c','user.email=fixture@localhost','commit','-m','initial']):
            subprocess.run(['git',*command],cwd=workspace,check=True,capture_output=True,creationflags=flags)
    source,target,created=[str(uuid.uuid4()) for _ in range(3)]
    source_id='antigravity-'+source;target_id='antigravity-'+target;draft_id='antigravity-draft-fixture'
    if args.case=='stop-rollback':
        source_id='historic-client-session'
    rows=[{'id':source_id,'antigravityConversationId':source},
          {'id':target_id,'antigravityConversationId':target},
          {'id':draft_id,'antigravityDraft':True},
          {'id':draft_id+'-preserve','antigravityDraft':True}]
    for row in rows:
        row.update(platform='antigravity',title='Private fixture',workspace=str(workspace).replace('\\','/'),workspace_source='authoritative',messages=[])
    if args.case in receipt_order_cases:
        rows[0]['messages'].append({'id':'shared-tail','role':'assistant','ts':1,'body':'existing history'})
    if args.case=='confirmed':
        workspace_digest=hashlib.sha256(rows[0]['workspace'].encode()).hexdigest()
        rows[0]['antigravityDeliveries']={'legacy-mcp':{
            'fingerprint':'legacy','account':None,'workspace':workspace_digest,'status':'mcp','request':'old-bridge'}}
    (profile/'sessions.json').write_text(json.dumps({'sessions':rows,'activeSessionId':draft_id}),encoding='utf-8')
    token=uuid.uuid4().hex
    (profile/'control.json').write_text(json.dumps({'token':token,'pid':0}),encoding='utf-8')
    tracked={}
    def configure(**extra):
        options = dict(source=source,target=target,created=created,workspace=str(workspace).replace('\\','/'),revision=uuid.uuid4().hex,**tracked)
        temporary=root/'mock.tmp'
        temporary.write_text(json.dumps({**options, **extra}),encoding='utf-8')
        temporary.replace(root/'mock.json')
    def transcript(thread):
        return fixture_home/'.gemini/antigravity/brain'/thread/'.system_generated/logs/transcript.jsonl'
    next_index={}
    initial_input_time=int(time.time())-120
    def append_input(thread,text,native_input=None,compact=False,identity_first=False):
        path=transcript(thread)
        path.parent.mkdir(parents=True,exist_ok=True)
        position=(native_input or {}).get('position',{'stepIndex':next_index.get(thread,0),'createdAtSeconds':int(time.time())})
        next_index[thread]=max(next_index.get(thread,0),position['stepIndex']+1)
        created_at=datetime.fromtimestamp(position['createdAtSeconds'],timezone.utc).strftime('%Y-%m-%dT%H:%M:%S')
        entry={'type':'USER_INPUT','content':text,'step_index':position['stepIndex'],'created_at':created_at+'Z'}
        if not compact:
            # This form exercises native records with complete step metadata.
            # The compact-log case relies on an actual persisted delivery witness.
            trajectory=(native_input or {}).get('trajectoryId','trajectory-'+thread)
            nanos=(native_input or {}).get('nanos',0)
            entry.update(created_at=f'{created_at}.{nanos:09d}Z',source_trajectory_step_info={
                'cascade_id':thread,'trajectory_id':trajectory,'step_index':position['stepIndex']})
        if identity_first:
            entry['content']=entry.pop('content')
        with path.open('a',encoding='utf-8') as file:
            file.write(json.dumps(entry)+'\n')
    if args.case in tracked_cases:
        db=fixture_home/'.gemini/antigravity/conversation_summaries.db'
        db.parent.mkdir(parents=True)
        with sqlite3.connect(db) as connection:
            connection.execute('''CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY, title TEXT, workspace_uris TEXT, status TEXT,
                last_modified_time TEXT, not_fully_idle INTEGER, project_id TEXT)''')
            for thread in (source,target):
                connection.execute('INSERT INTO conversation_summaries VALUES (?, ?, ?, ?, ?, ?, ?)',
                    (thread,'Fixture',json.dumps([workspace.resolve().as_uri()]),'CASCADE_RUN_STATUS_RUNNING','before',1,'project'))
                append_input(thread,'继续',{'position':{'stepIndex':0,'createdAtSeconds':initial_input_time}},
                    compact=args.case=='stop-cold-compact-log' and thread==target)
        tracked.update(tracked=True,home=str(fixture_home),account='fixture-owner',summariesDb=str(db),history='继续')
    cold_input={'position':{'stepIndex':0,'createdAtSeconds':initial_input_time},'trajectoryId':'replacement-'+target,'nanos':0}
    if args.case=='stop-cold-replacement':
        configure(targetBusy=True,coldReplacement='target',replacementInput=cold_input)
    elif args.case=='stop-cold-compact-log':
        configure(replaceDeliveryTail=True,replacementOnSend=cold_input,deferLog=True,deferRunStatus=True)
    else:
        configure()
    flags=getattr(subprocess,'CREATE_NO_WINDOW',0)
    children=[];logs=[];links=[];report={'case':args.case,'passed':False,'productionConnections':0,'modelCalls':0,'checks':{}}
    def launch(command,log,env=None):
        out=open(root/log,'wb');logs.append(out)
        child=subprocess.Popen(command,cwd=repo,env=env,stdin=subprocess.DEVNULL,stdout=out,stderr=out,creationflags=flags)
        children.append(child);return child
    def wait_for(read,timeout=45):
        deadline=time.monotonic()+timeout
        while time.monotonic()<deadline:
            try:
                value=read()
                if value:return value
            except (ValueError,OSError):pass
            if any(child.poll() is not None for child in children):raise RuntimeError('fixture child exited')
            time.sleep(.05)
        raise TimeoutError('fixture deadline exceeded')
    def evidence():
        path=root/'cdp.jsonl'
        return [json.loads(line) for line in path.read_text(encoding='utf-8').splitlines()] if path.exists() else []
    try:
        ws=Path(os.environ['LINGER_TEST_WS_PATH']) if 'LINGER_TEST_WS_PATH' in os.environ else Path(os.environ.get('TEMP','/tmp'))/'linger-mobile-probe/node_modules/ws'
        ui_source=args.ui_source or repo/'src-tauri/src/platforms/antigravity_desktop_ui.js'
        launch([shutil.which('node'),str(repo/'tools/fixtures/antigravity-cross-session-cdp.cjs'),str(ws),str(root),str(ui_source.resolve())],'mock.log')
        port=wait_for(lambda:json.loads((root/'cdp-ready.json').read_text())['port'])
        env=dict(os.environ,LINGER_TEST_RESUME_TOKEN=token,LINGER_LICENSE_SKIP='1',LINGER_ANTIGRAVITY_CDP_PORT=str(port),LINGER_CHATGPT_CDP_PORT='1',LINGER_CHATGPT_NO_RELAUNCH='1',USERPROFILE=str(fixture_home),HOME=str(fixture_home),APPDATA=str(fixture_home/'roaming'),LOCALAPPDATA=str(fixture_home/'local'),CODEX_HOME=str(fixture_home/'codex'))
        env.update(LINGER_ANTIGRAVITY_CONFIRMED_STOP='0',LINGER_ANTIGRAVITY_CONFIRMED_DELIVERY='0')
        if args.case in tracked_cases:
            env.update(LINGER_ANTIGRAVITY_CONFIRMED_STOP='0' if args.case in delivery_only_cases else '1',
                LINGER_ANTIGRAVITY_CONFIRMED_DELIVERY='0' if args.case in stop_only_cases else '1')
        if args.case=='legacy-modern-stop':
            env['LINGER_ANTIGRAVITY_CONFIRMED_STOP']='0'
        host=launch([str(args.binary.resolve()),'--workflow-host',str(profile)],'host.log',env)
        ready=wait_for(lambda:(lambda value:value if value.get('pid')==host.pid else None)(json.loads((profile/'control.json').read_text())))
        origin='http://127.0.0.1:'+str(ready['port'])
        send=lambda sid,text:helpers.api(origin,'/chatgpt',{'op':'send','sessionId':sid,'text':text},ready['token'])
        def phone(path,payload=None):
            endpoint='http://127.0.0.1:'+str(ready['mobilePort'])
            return helpers.api(endpoint,path+('&' if '?' in path else '?')+'k='+ready['token'],payload,ready['token'])
        def restart(edit=None,**flags):
            nonlocal host,ready,origin
            host.kill()
            host.wait(timeout=10)
            children.remove(host)
            if edit:
                edit()
            env.update(LINGER_TEST_RESUME_TOKEN=ready['token'],**flags)
            host=launch([str(args.binary.resolve()),'--workflow-host',str(profile)],'reopened.log',env)
            ready=wait_for(lambda:(lambda value:value if value.get('pid')==host.pid else None)(json.loads((profile/'control.json').read_text())))
            origin='http://127.0.0.1:'+str(ready['port'])
        def saved(session):
            return next(row for row in json.loads((profile/'sessions.json').read_text(encoding='utf-8'))['sessions'] if row['id']==session)
        def desktop(op,session,**payload):
            return helpers.api(origin,'/chatgpt',{'op':op,'sessionId':session,**payload},ready['token'])
        def current_turn(session,page=True):
            def read():
                status,data=phone('/api/state?view='+session)
                assert status==200,(status,data)
                target=data['waitSnapshot']['antigravityStopTargets'].get(session)
                return target if target and (not page or '.' in target) else None
            return wait_for(read,timeout=8)
        def receipt(intent,session=target_id):
            return phone('/api/reply-status?sessionId='+session+'&requestId='+intent)
        def set_native_status(thread, status, revision):
            with sqlite3.connect(db) as connection:
                connection.execute('UPDATE conversation_summaries SET status=?,last_modified_time=?,not_fully_idle=? WHERE conversation_id=?',
                    (status,revision,int(status=='CASCADE_RUN_STATUS_RUNNING'),thread))
        def open_wait(session,request):
            bridge_port=int((profile/'bridge.port').read_text())
            client=socket.create_connection(('127.0.0.1',bridge_port),timeout=10)
            links.append(client)
            stream=client.makefile('rb')
            links.append(stream)
            write=lambda kind,payload:client.sendall((json.dumps({'type':kind,'payload':payload})+'\n').encode())
            def read(kind):
                while raw:=stream.readline():
                    frame=json.loads(raw)
                    if frame['type']==kind:
                        return frame['payload']
                    if frame['type']=='waitCancel':
                        raise AssertionError(frame)
                raise RuntimeError('fixture bridge closed before '+kind)
            write('bridgeHello',{'cwd':str(workspace),'cwdSource':'workspaceFolders','replyReceipts':True})
            write('waitRequest',{'sessionId':session,'requestId':request,'mcpClient':'antigravity','message':'fixture MCP '+request})
            wait_for(lambda:phone('/api/state?view='+session)[1]['waitSnapshot']['sessionRuntimeStatuses'].get(session,{}).get('status')=='waitingUser')
            return write,read
        if args.case in workflow_cases:
            def workflow(action, **payload):
                status, result = helpers.api(origin, '/workflows', {'action': action, **payload}, ready['token'])
                assert status==200, (status,result)
                return result
            def ledger(session):
                rows=json.loads((profile/'sessions.json').read_text(encoding='utf-8'))['sessions']
                return next(row for row in rows if row['id']==session).get('antigravityDeliveries',{})
            def click(number):
                return wait_for(lambda: next((row for i,row in enumerate(
                    entry for entry in evidence() if entry['kind']=='send') if i==number), None))
            def finish(turn, review=None, large_metadata=False):
                dispatch=re.search(r'^Dispatch: (.+)$',turn['text'],re.MULTILINE)[1]
                result={'version':1,'dispatchId':dispatch,'status':'completed','summary':'fixture complete','review':review}
                thread=source if turn['page']=='source' else target
                with transcript(thread).open('a',encoding='utf-8') as out:
                    record={'type':'PLANNER_RESPONSE','status':'DONE',
                        'content':'Fixture\n```linger-workflow-result\n'+json.dumps(result)+'\n```'}
                    if large_metadata:
                        record['thinking']='x'*(5*1024*1024)
                    out.write(json.dumps(record)+'\n')
                with sqlite3.connect(db) as connection:
                    connection.execute('UPDATE conversation_summaries SET status=?, not_fully_idle=0 WHERE conversation_id=?',
                        ('CASCADE_RUN_STATUS_IDLE',thread))
                return dispatch
            def step(id, role, session, inputs, repair_target=None):
                return {'id':id,'name':id,'role':role,'target':{'engine':'antigravity','sessionId':session},
                    'instruction':id,'inputs':inputs,'confirmAfter':False,'repairTarget':repair_target}
            if args.case in rewritten_input_cases:
                mcp=args.case==rewritten_mcp_case
                compact=args.case==rewritten_compact_case
                log_only=compact or args.case in rewritten_log_only_cases
                stop_only=args.case in stop_only_cases
                configure(sourceIdle=True,deferLog=not stop_only,omitSendInputIdentity=log_only,logIdentityFirst=stop_only)
                path=transcript(source)
                start=path.stat().st_size
                if mcp:
                    native_input={'position':{'stepIndex':1,'createdAtSeconds':int(time.time())},
                        'trajectoryId':'original-'+source,'nanos':123456789}
                    text='Native input before the MCP response.\n'+'x'*8192
                    append_input(source,text,native_input,identity_first=True)
                    configure(sourceIdle=True,sourceHistory=text)
                    write,read=open_wait(source_id,'mcp-rewritten-accepted-input')
                run=workflow('start',requirement='Verify the original trajectory.\n'+'x'*8192,definition={
                    'id':'workflow-accepted-rewritten-input','name':'Verify an accepted input','schemaVersion':1,'revision':0,
                    'workspace':str(workspace),'branch':'main',
                    'steps':[step('first','text',source_id,[]),step('next','text',target_id,['first'])],
                    'limits':{'maxReworks':0,'stepTimeoutMs':45000,'runTimeoutMs':120000}})
                if mcp:
                    payload=read('resolveChecked')
                    original={'page':'source','text':payload['text'],'nativeInput':native_input}
                    pending=next(item for item in ledger(source_id).values() if item['status']=='mcp')
                    assert pending['request']==payload['requestId'] and not pending['turn'].get('page_input'),pending
                    assert pending['turn']['log_input']['trajectory_id']==native_input['trajectoryId'],pending
                    write('resolveReceipt',{**payload,'accepted':True})
                else:
                    original=click(0)
                    if not stop_only:
                        append_input(source,original['text'],original['nativeInput'],compact=compact,identity_first=True)
                def accepted():
                    current=workflow('get',runId=run['id'])['run']
                    attempt=current['attempts'][-1]
                    return attempt if attempt['outbox']=='accepted' else None
                attempt=wait_for(accepted)
                intent=attempt.get('antigravityDeliveryId',attempt['dispatchId'])
                proof=saved(source_id)['antigravityWorkflowTurn'] if stop_only else ledger(source_id)[intent]['native_turn']
                cursor=proof['origin']['Desktop']['input'] if stop_only else proof['cursor']
                original_bytes=path.read_bytes()
                original_file=path.stat()
                assert cursor['offset']==len(original_bytes),proof
                assert proof['log_input']['trajectory_id']==(None if compact else original['nativeInput']['trajectoryId']),proof
                input_text=text if mcp else original['text']
                assert proof['log_input']['content_digest']==hashlib.sha256(input_text.encode()).hexdigest(),proof
                if mcp:
                    assert not proof.get('page_input') and proof['log_input']['trajectory_id']==native_input['trajectoryId'],proof
                    assert proof['continued_after']['offset']==len(original_bytes),proof
                elif log_only:
                    assert not proof.get('page_input'),proof
                else:
                    assert proof['page_input']==original['nativeInput'],proof
                assert cursor['anchor']==hashlib.sha256(original_bytes[-4096:]).hexdigest()
                def rewrite_input_in_place():
                    if compact:
                        previous,replacement=b'Verify the original trajectory.',b'Verify the replaced trajectory.'
                    else:
                        previous=original['nativeInput']['trajectoryId'].encode()
                        replacement=b'x'+previous[1:]
                    body=original_bytes[start:].replace(previous,replacement,1)
                    assert original_bytes[start:]!=body
                    with path.open('r+b') as log:
                        log.seek(start)
                        log.write(body)
                    assert path.stat().st_ino==original_file.st_ino and path.stat().st_size==original_file.st_size
                    assert path.read_bytes()[-4096:]==original_bytes[-4096:]
                    finish(original)
                restart(rewrite_input_in_place)
                if not stop_only:
                    assert receipt(intent,source_id)[1]['accepted'] is True
                time.sleep(2.5)  # More than the three required terminal samples.
                current=workflow('get',runId=run['id'])['run']
                assert current['currentStep']==0 and not current['artifacts'],current
                assert [row for row in evidence() if row['kind']=='send']==([] if mcp else [original])
                assert not saved(target_id)['messages']
                check=('deliveryOnlyMcpRejectsRewrittenTrajectoryWithSameCursor' if mcp else
                    'compactLogBodyRewriteCannotAdvanceAcceptedWorkflow' if compact else
                    'loggedInputIdentityProtectsWorkflowWithTextOnlyPageWitness' if log_only else
                    'acceptedWorkflowRejectsRewrittenTrajectoryWithSameCursor')
                report['checks'][check]=True
                assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
                host.wait(timeout=10)
                report['passed']=True
                return
            if args.case in (*ordinary_mcp_stop_cases,*user_mcp_reply_cases):
                configure(sourceIdle=True)
                text='native input before MCP continuation'
                intent='000-original-native-send'
                assert desktop('send',source_id,text=text,deliveryId=intent)==(200,True)
                original=click(0)
                configure(sourceIdle=True,sourceHistory=text)
                recycle=args.case in mcp_recycle_cases
                rotated=args.case in mcp_rotation_cases
                without_local_wait=rotated or args.case==mcp_missing_checkpoint_case
                log=transcript(source)
                previous_log=log.with_suffix('.rotated')
                def write_terminal():
                    with log.open('a',encoding='utf-8') as out:
                        record=({'status':'DONE','content':'Fixture completed this part.'} if recycle else {'status':'FAILED'})
                        out.write(json.dumps({'type':'PLANNER_RESPONSE',**record})+'\n')
                write_terminal()
                set_native_status(source,'CASCADE_RUN_STATUS_IDLE','old-idle-before-mcp')
                write,read=open_wait(source_id,'mcp-ordinary-stop-continuation')
                user_reply=args.case in user_mcp_reply_cases
                crashed=args.case in mcp_reply_crash_cases
                if user_reply:
                    phone_reply=args.case.startswith('mcp-phone-reply')
                    continuation='mcp-user-continuation'
                    def submit_reply():
                        if phone_reply:
                            return phone('/api/reply',{'sessionId':source_id,'requestId':continuation,
                                'text':'ordinary MCP response','queue':False})
                        return desktop('send',source_id,text='ordinary MCP response',deliveryId=continuation)
                    if args.case==mcp_missing_checkpoint_case:
                        hidden=log.with_suffix('.unavailable')
                        log.rename(hidden)
                        try:
                            assert submit_reply()==(200,False)
                            assert ledger(source_id)[continuation]['status']=='busy'
                            assert phone('/api/state?view='+source_id)[1]['waitSnapshot']['sessionRuntimeStatuses'][source_id]['status']=='waitingUser'
                            assert all(message['body']!='ordinary MCP response' for message in saved(source_id)['messages'])
                            assert desktop('recycle',source_id)[0]==409
                        finally:
                            hidden.rename(log)
                    with ThreadPoolExecutor(max_workers=1) as pool:
                        submission=pool.submit(submit_reply)
                        payload=read('resolveChecked')
                        assert payload['text']=='ordinary MCP response',payload
                        row=saved(source_id)
                        if args.case in stop_only_cases:
                            pending=row['antigravityPendingMcpStopRun']
                            assert 'antigravityMcpStopRun' not in row and not ledger(source_id),row
                        else:
                            pending=ledger(source_id)[continuation]
                            assert pending['status']=='mcp',pending
                        assert pending['request']==payload['requestId'],pending
                        proof=pending['turn']
                        assert proof['thread']==source and proof['account'],proof
                        assert proof.get('verified_mcp_input',False)==(args.case not in delivery_only_cases),proof
                        assert proof['cursor']['offset'] < proof['continued_after']['offset'],proof
                        if crashed:
                            # The bridge consumed the reply. Shut down the sender before returning its receipt.
                            def recover_without_consumed_wait():
                                waits_file=profile/'waits.json'
                                data=json.loads(waits_file.read_text(encoding='utf-8'))
                                remaining=[wait for wait in data['waits'] if wait['requestId']!=payload['requestId']]
                                assert len(remaining)+1==len(data['waits']),data
                                data['waits']=remaining
                                waits_file.write_text(json.dumps(data),encoding='utf-8')
                                if rotated:
                                    log.rename(previous_log)
                                    shutil.copyfile(previous_log,log)
                                    assert log.read_bytes()==previous_log.read_bytes()
                                    assert not log.samefile(previous_log)
                            restart(recover_without_consumed_wait if without_local_wait else None)
                        else:
                            write('resolveReceipt',{**payload,'accepted':True})
                            status,result=submission.result(timeout=10)
                            assert status in (200,202),(status,result)
                    def accepted_user_reply():
                        if args.case in stop_only_cases:
                            row=saved(source_id)
                            return 'antigravityPendingMcpStopRun' not in row and row.get('antigravityMcpStopRun')==pending
                        persisted=ledger(source_id)[continuation]
                        return persisted['status']=='accepted' and persisted.get('native_turn')==proof
                    if crashed:
                        still_pending=(saved(source_id)['antigravityPendingMcpStopRun'] if args.case in stop_only_cases
                            else ledger(source_id)[continuation])
                        assert still_pending==pending,still_pending
                        assert not accepted_user_reply()
                    else:
                        wait_for(accepted_user_reply)
                        if phone_reply and args.case not in stop_only_cases:
                            wait_for(lambda:receipt(continuation,source_id)[1].get('accepted') is True)
                    assert [message['body'] for message in saved(source_id)['messages']].count('ordinary MCP response')==int(not crashed)
                else:
                    run=workflow('start',requirement='Continue the original MCP input',definition={
                        'id':'mcp-ordinary-stop','name':'Verify ordinary stop after MCP','schemaVersion':1,'revision':0,
                        'workspace':str(workspace),'branch':'main','steps':[step('first','text',source_id,[])],
                        'limits':{'maxReworks':0,'stepTimeoutMs':45000,'runTimeoutMs':120000}})
                    payload=read('resolveChecked')
                    write('resolveReceipt',{**payload,'accepted':True})
                    wait_for(lambda:workflow('get',runId=run['id'])['run']['attempts'][-1]['outbox']=='accepted')
                if recycle:
                    if without_local_wait:
                        waits=phone('/api/state?view='+source_id)[1]['waitSnapshot']
                        assert not waits['sessionQueueCounts'].get(source_id,0),waits
                        assert waits['sessionRuntimeStatuses'].get(source_id,{}).get('status')!='replying',waits
                    status,result=desktop('recycle',source_id)
                    assert status==409 and '停止结果待核对' in result['error'] and saved(source_id)['id']==source_id,(status,result)
                    if rotated:
                        write_terminal()
                        status,result=desktop('recycle',source_id)
                        assert status==409 and '停止结果待核对' in result['error'] and saved(source_id)['id']==source_id,(status,result)
                        previous_log.replace(log)
                        report['checks']['rotatedLogCannotSettleSavedMcpContinuation']=True
                    write_terminal()
                    status,result=desktop('recycle',source_id)
                    assert status==200 and result['removed'],(status,result)
                    rows=json.loads((profile/'sessions.json').read_text(encoding='utf-8'))
                    assert not any(row['id']==source_id for row in rows['sessions'])
                    assert [row for row in evidence() if row['kind'] in ('send','stop')]==[original]
                    report['checks']['recycleWaitsForMcpCompletionAfterCheckpoint']=True
                    if args.case==mcp_missing_checkpoint_case:
                        report['checks']['deliveryOnlyMcpWaitsForCheckpointBeforeConsumingReply']=True
                    assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
                    host.wait(timeout=10)
                    report['passed']=True
                    return
                open_wait(source_id,'keep-this-wait-until-the-continuation-ends')
                def batch_stop():
                    return phone('/api/stop',{'sessionIds':[source_id],
                        'antigravityStopTargets':{source_id:current_turn(source_id)}})
                status,result=desktop('stop',source_id,antigravityStopTarget=current_turn(source_id))
                assert status==409 and '停止结果待核对' in result['error'],(status,result)
                status,result=batch_stop()
                assert status==200 and not result['stopped'] and len(result['failed'])==1,(status,result)
                assert result['failed'][0]['sessionId']==source_id and result['failed'][0]['pending'] is True,result
                assert phone('/api/state?view='+source_id)[1]['waitSnapshot']['sessionRuntimeStatuses'][source_id]['status']=='waitingUser'
                assert not [row for row in evidence() if row['kind']=='stop']
                write_terminal()
                if args.case in stop_only_cases:
                    status,result=desktop('stop',source_id,antigravityStopTarget=current_turn(source_id))
                    assert status==200 and result['stopOutcome']=='ended' and result['aborted']==1,(status,result)
                else:
                    status,result=batch_stop()
                    assert status==200 and not result['failed'] and len(result['stopped'])==1,(status,result)
                    stopped=result['stopped'][0]['result']
                    assert stopped['stopOutcome']=='ended' and stopped['aborted']==1,stopped
                assert not [row for row in evidence() if row['kind']=='stop']
                assert [row for row in evidence() if row['kind']=='send']==[original]
                check=('unrecordedMcpReceiptFencesDesktopAndPhoneStopsAcrossRestart' if crashed else
                    'directMcpReplyFencesOrdinaryDesktopAndPhoneStops' if user_reply
                    else 'ordinaryDesktopAndPhoneStopsPreserveWaitUntilPostMcpTerminalRecord')
                report['checks'][check]=True
                assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
                host.wait(timeout=10)
                report['passed']=True
                return
            if args.case in workflow_history_recovery_cases:
                configure(sourceIdle=True,requireWorkflowFence=True,pauseBeforeWitness=True)
                run=workflow('start',requirement='Recover the accepted workflow input and result',definition={
                    'id':'workflow-recover-history','name':'Recover workflow history','schemaVersion':1,'revision':0,
                    'workspace':str(workspace),'branch':'main',
                    'steps':[step('first','text',source_id,[]),step('second','text',target_id,['first'])],
                    'limits':{'maxReworks':0,'stepTimeoutMs':45000,'runTimeoutMs':120000}})
                original=click(0)
                wait_for(lambda:any(row['kind']=='witness-paused' for row in evidence()))
                attempt=workflow('get',runId=run['id'])['run']['attempts'][-1]
                pending=saved(source_id)
                assert pending['antigravityWorkflowTurn']['dispatch']==attempt['dispatchId']
                assert pending['antigravityWorkflowTurn']['origin']['Desktop']['input'] is None
                assert not pending['messages'] and not ledger(source_id),pending
                if args.case==workflow_recovered_reload_case:
                    intent=pending['antigravityWorkflowTurn']['delivery']
                    restart()
                    (root/'resume-witness').touch()
                    wait_for(lambda:receipt(intent,source_id)[1].get('accepted') is True)
                    proof=saved(source_id)['antigravityWorkflowTurn']
                    assert proof['delivery']==intent and proof['page_input']==original['nativeInput'],proof
                    assert proof['origin']['Desktop']['input'] and not ledger(source_id),proof
                    restart(lambda:configure(sourceHistory=original['text'],reloadPage='source'))
                    current=workflow('get',runId=run['id'])['run']
                    if current['attempts'][-1]['outbox']!='accepted':
                        workflow('reconcile',runId=run['id'],revision=current['revision'])
                        current=workflow('get',runId=run['id'])['run']
                    workflow('stop',runId=run['id'],revision=current['revision'])
                    wait_for(lambda:workflow('get',runId=run['id'])['run']['status']=='stopped')
                    assert [row for row in evidence() if row['kind']=='send']==[original]
                    assert any(row['kind']=='document-reloaded' and row['page']=='source' for row in evidence())
                    assert [row['nativeInput'] for row in evidence() if row['kind']=='stop']==[original['nativeInput']]
                    assert saved(source_id)['antigravityWorkflowTurn']==proof
                    report['checks']['recoveredStopOnlyWorkflowRetainsOriginalTurnAcrossReload']=True
                    assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
                    host.wait(timeout=10)
                    report['passed']=True
                    return
                manual=args.case=='workflow-stop-only-recover-manual-input'
                def finalize_during_restart():
                    finish(original)
                    if manual:
                        path=profile/'sessions.json'
                        data=json.loads(path.read_text(encoding='utf-8'))
                        row=next(row for row in data['sessions'] if row['id']==source_id)
                        row['messages'].append({'id':'new-manual','role':'user',
                            'ts':attempt['startedAt']+1,'body':'newer input from the user'})
                        path.write_text(json.dumps(data),encoding='utf-8')
                restart(finalize_during_restart)
                (root/'resume-witness').touch()
                def recovered():
                    current=workflow('get',runId=run['id'])['run']
                    if manual:
                        return current if current.get('reason')=='client_user_intervention' else None
                    return current if current['currentStep']==1 and len(current['artifacts'])==1 else None
                current=wait_for(recovered)
                if manual:
                    assert not current['artifacts'] and current['currentStep']==0
                    assert [row for row in evidence() if row['kind']=='send']==[original]
                    report['checks']['newerLocalInputStillPausesRecoveredStopOnlyWorkflow']=True
                else:
                    following=click(1)
                    assert following['page']=='target' and current['attempts'][0]['dispatchId']==attempt['dispatchId']
                    finish(following)
                    wait_for(lambda:workflow('get',runId=run['id'])['run']['status']=='succeeded')
                    assert [row for row in evidence() if row['kind']=='send']==[original,following]
                    assert len(workflow('get',runId=run['id'])['run']['artifacts'])==2
                    report['checks']['stopOnlyWorkflowWithoutLocalBubbleHandsOffOriginalResultOnce']=True
                assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
                host.wait(timeout=10)
                report['passed']=True
                return
            if args.case in workflow_stop_retry_cases:
                configure(sourceIdle=True)
                run=workflow('start',requirement='Retry an interrupted stop after the native document reloads',definition={
                    'id':'workflow-stop-retry','name':'Retry the original stop','schemaVersion':1,'revision':0,
                    'workspace':str(workspace),'branch':'main','steps':[step('first','text',source_id,[])],
                    'limits':{'maxReworks':0,'stepTimeoutMs':45000,'runTimeoutMs':120000}})
                original=click(0)
                def accepted_run():
                    current=workflow('get',runId=run['id'])['run']
                    return current if current['attempts'][-1]['outbox']=='accepted' else None
                current=wait_for(accepted_run)
                configure(sourceHistory=original['text'],pauseBeforeStopClick=True)
                workflow('stop',runId=run['id'],revision=current['revision'])
                wait_for(lambda:any(row['kind']=='stop-click-paused' for row in evidence()))
                pending=saved(source_id)['antigravityStopAttempt']
                assert pending['page']['document'] and pending['page_input']==original['nativeInput'] and pending['request_seq']
                assert not [row for row in evidence() if row['kind']=='stop']
                replaced=args.case=='workflow-stop-retry-reload-replaced'
                cached=args.case=='workflow-stop-retry-bfcache'
                def reload_native_page():
                    if cached:
                        configure(sourceHistory=original['text'],cachePage='source')
                    else:
                        configure(sourceHistory=original['text'],reloadPage='source',reloadReplacementKeepsPosition=replaced)
                    if replaced:
                        (root/'replace-workflow-bubble').touch()
                restart(reload_native_page)
                wait_for(lambda:any(row['kind']=='late-stop-blocked' for row in evidence()))
                if cached:
                    configure(sourceHistory=original['text'],restoreCachedPage='source')
                    wait_for(lambda:any(row['kind']=='cached-stop-blocked' for row in evidence()))
                    assert any(row['kind']=='document-restored-from-cache' for row in evidence())
                assert not [row for row in evidence() if row['kind']=='stop']
                current=workflow('get',runId=run['id'])['run']
                assert current['status']=='stopping' and saved(source_id)['antigravityStopAttempt']==pending
                arms=sum(row.get('method')=='armStop' for row in evidence())
                workflow('stop',runId=run['id'],revision=current['revision'])
                if replaced:
                    wait_for(lambda:sum(row.get('method')=='armStop' for row in evidence())>arms)
                    assert not [row for row in evidence() if row['kind']=='stop']
                    assert saved(source_id)['antigravityStopAttempt']==pending
                    report['checks']['explicitStopAfterReloadNeverClicksReplacementTrajectory']=True
                else:
                    wait_for(lambda:workflow('get',runId=run['id'])['run']['status']=='stopped')
                    assert [row['nativeInput'] for row in evidence() if row['kind']=='stop']==[original['nativeInput']]
                    final=saved(source_id)['antigravityStopAttempt']
                    assert final['settled'] and final['request_seq']>pending['request_seq'] and final['page']!=pending['page']
                    check='cachedDocumentRevokesEarlierStopAndExplicitRetryClicksOnce' if cached else 'reloadedPreclickStopRequiresExplicitRetryAndClicksOnce'
                    report['checks'][check]=True
                assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
                host.wait(timeout=10)
                report['passed']=True
                return
            if args.case==workflow_unclicked_case:
                configure(sourceIdle=True,requireWorkflowFence=True,pauseBeforeSendClick=True)
                run=workflow('start',requirement='Resume the original unsent workflow prompt',definition={
                    'id':'workflow-unclicked','name':'Recover unclicked send','schemaVersion':1,'revision':0,
                    'workspace':str(workspace),'branch':'main','steps':[step('first','text',source_id,[])],
                    'limits':{'maxReworks':0,'stepTimeoutMs':45000,'runTimeoutMs':120000}})
                wait_for(lambda:any(row['kind']=='send-click-paused' for row in evidence()))
                original=saved(source_id)['antigravityWorkflowTurn']
                intent=original['delivery']
                assert original['origin']['Desktop']['input'] is None and not ledger(source_id),original
                assert not [row for row in evidence() if row['kind']=='send']
                restart()
                for _ in range(2):
                    status,result=receipt(intent,source_id)
                    assert status==200 and result['confirmedUnsent'] is True and result['requestId']==intent,(status,result)
                    assert not [row for row in evidence() if row['kind']=='send']
                assert saved(source_id)['antigravityWorkflowTurn']['origin']['Desktop']['unsent'] is True
                assert len([row for row in evidence() if row['kind']=='late-send-blocked'])==1
                current=workflow('get',runId=run['id'])['run']
                workflow('reconcile',runId=run['id'],revision=current['revision'])
                current=workflow('get',runId=run['id'])['run']
                assert current['status']=='paused' and current['reason']=='delivery_confirmed_not_sent',current
                assert not [row for row in evidence() if row['kind']=='send']
                (root/'resume-send').touch()
                workflow('resume',runId=run['id'],revision=current['revision'])
                click(0)
                wait_for(lambda:receipt(intent,source_id)[1].get('accepted') is True)
                final=saved(source_id)['antigravityWorkflowTurn']
                assert (final['delivery'],final['dispatch'])==(intent,original['dispatch']) and not ledger(source_id),final
                assert len([row for row in evidence() if row['kind']=='send'])==1
                assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
                host.wait(timeout=10)
                report['checks']['stopOnlyWorkflowStatusInvalidatesPreclickTokenWithoutSubmitting']=True
                report['checks']['stopOnlyWorkflowExplicitResumeSendsOnceWithOriginalId']=True
                report['passed']=True
                return
            if args.case in (*workflow_stop_scope_cases,*workflow_reload_cases):
                configure(sourceIdle=True,requireWorkflowFence=args.case in stop_only_cases)
                run=workflow('start',requirement='Stop only the original workflow message',definition={
                    'id':'original-workflow-stop','name':'Original workflow stop','schemaVersion':1,'revision':0,
                    'workspace':str(workspace),'branch':'main','steps':[step('first','text',source_id,[])],
                    'limits':{'maxReworks':0,'stepTimeoutMs':45000,'runTimeoutMs':120000}})
                original=click(0)
                def accepted_run():
                    current=workflow('get',runId=run['id'])['run']
                    return current if current['attempts'][-1]['outbox']=='accepted' else None
                current=wait_for(accepted_run)
                row=saved(source_id)
                proof=row['antigravityWorkflowTurn'] if args.case in stop_only_cases else next(iter(ledger(source_id).values()))['native_turn']
                assert proof['stop_token'] and proof['page_input']==original['nativeInput'],proof
                if args.case in stop_only_cases:
                    assert not ledger(source_id)
                reload_page=args.case in workflow_reload_cases
                rejects_replacement=args.case in workflow_stop_scope_cases or args.case=='workflow-stop-reload-replaced'
                reuses_position=args.case=='workflow-stop-reload-replaced'
                configure(sourceHistory=original['text'],reloadPage='source' if reload_page else None,
                    reloadReplacementKeepsPosition=reuses_position)
                if rejects_replacement:
                    (root/'replace-workflow-bubble').touch()
                workflow('stop',runId=run['id'],revision=current['revision'])
                wait_for(lambda:any(row.get('method')=='armStop' for row in evidence()))
                if reload_page:
                    assert [row['page'] for row in evidence() if row['kind']=='document-reloaded']==['source']
                if rejects_replacement:
                    replacement=next(row['nativeInput'] for row in evidence() if row['kind']=='replacement-bubble')
                    if reuses_position:
                        assert replacement['position']==original['nativeInput']['position'] and replacement!=proof['page_input']
                    assert not [row for row in evidence() if row['kind']=='stop']
                    assert workflow('get',runId=run['id'])['run']['status']=='stopping'
                    report['checks']['workflowStopRejectsReplacementBeforeLogAdvances']=True
                else:
                    wait_for(lambda:workflow('get',runId=run['id'])['run']['status']=='stopped')
                    assert [row['nativeInput'] for row in evidence() if row['kind']=='stop']==[original['nativeInput']]
                    report['checks']['reloadedWorkflowStopsOnlyItsPersistedNativeMessage']=True
                assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
                host.wait(timeout=10)
                report['passed']=True
                return
            if args.case in draft_stop_cases:
                configure(sourceIdle=True,createdBusy=True,sectionless=True,pauseBeforeWitness=True,requireDraftReceipt=True)
                withdraw=args.case=='draft-stop-recover-mcp-withdrawal'
                request='draft-mcp-before-native-route'
                if withdraw:
                    bridge_write,_=open_wait(draft_id,request)
                run=workflow('start',requirement='Stop a recovered draft turn',definition={
                    'id':'stop-only-draft','name':'Stop-only draft','schemaVersion':1,'revision':0,
                    'workspace':str(workspace),'branch':'main','steps':[step('first','text',draft_id,[])],
                    'limits':{'maxReworks':0,'stepTimeoutMs':45000,'runTimeoutMs':120000}})
                if withdraw:
                    def waiting_attempt():
                        attempt=workflow('get',runId=run['id'])['run']['attempts'][-1]
                        intent=attempt.get('antigravityDeliveryId',attempt['dispatchId'])
                        return attempt.get('busyCount',0)>0 and ledger(draft_id).get(intent,{}).get('status')=='busy'
                    wait_for(waiting_attempt)
                    assert phone('/api/state?view='+draft_id)[1]['waitSnapshot']['sessionRuntimeStatuses'][draft_id]['status']=='waitingUser'
                    assert not [entry for entry in evidence() if entry['kind'] in ('send','insert')]
                    bridge_write('waitCancel',{'sessionId':draft_id,'requestId':request})
                original=click(0)
                wait_for(lambda: any(row['kind']=='witness-paused' for row in evidence()))
                attempt=workflow('get',runId=run['id'])['run']['attempts'][-1]
                intent=attempt.get('antigravityDeliveryId',attempt['dispatchId'])
                assert saved(draft_id)['antigravityDraft'] and not saved(draft_id).get('antigravityConversationId')
                record=ledger(draft_id)[intent]
                assert record['status']=='sending' and record['attempt']['thread'] is None,record
                assert record['attempt']['page']['id']==original['page'],record
                restart()
                current=workflow('get',runId=run['id'])['run']
                assert current['attempts'][-1]['outbox']=='unknown',current
                workflow('stop',runId=run['id'],revision=current['revision'])
                assert not [row for row in evidence() if row['kind']=='stop']
                (root/'resume-witness').touch()
                wait_for(lambda:workflow('get',runId=run['id'])['run']['status']=='stopped')
                assert saved(draft_id)['antigravityConversationId']==created
                assert [row for row in evidence() if row['kind']=='send']==[original]
                stops=[row for row in evidence() if row['kind']=='stop']
                assert len(stops)==1 and stops[0]['thread']==created,stops
                assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
                host.wait(timeout=10)
                report['checks']['stopOnlyRecoversUnboundDraftAndStopsSingleNativeSend']=True
                if withdraw:
                    report['checks']['withdrawnMcpWaitKeepsDraftSendRecoverable']=True
                report['passed']=True
                return
            if args.case in stop_failure_cases:
                mcp=args.case=='mcp-stop-failed'
                def fail_native_turn():
                    with transcript(source).open('a',encoding='utf-8') as out:
                        out.write(json.dumps({'type':'PLANNER_RESPONSE','status':'FAILED'})+'\n')
                if mcp:
                    fail_native_turn()
                    bridge_write,bridge_read=open_wait(source_id,'workflow-mcp-before-stop-failure')
                else:
                    configure(sourceIdle=True)
                run=workflow('start',requirement='Stop the failed original turn',definition={
                    'id':'stop-failed-turn','name':'Stop failed turn','schemaVersion':1,'revision':0,
                    'workspace':str(workspace),'branch':'main','steps':[step('first','text',source_id,[])],
                    'limits':{'maxReworks':0,'stepTimeoutMs':45000,'runTimeoutMs':120000}})
                if mcp:
                    payload=bridge_read('resolveChecked')
                    bridge_write('resolveReceipt',{**payload,'accepted':True})
                    native_input='继续'
                else:
                    native_input=click(0)['text']
                def current_run():
                    return workflow('get',runId=run['id'])['run']
                wait_for(lambda:current_run()['attempts'][-1]['outbox']=='accepted')
                wait_for(lambda:phone('/api/state?view='+source_id)[1]['waitSnapshot']['sessionRuntimeStatuses']
                    .get(source_id,{}).get('status')=='replying')
                time.sleep(.6)  # Let the workflow observer sample the running turn.
                configure(sourceIdle=True,sourceHistory=native_input)
                if not mcp:
                    fail_native_turn()
                set_native_status(source,'CASCADE_RUN_STATUS_IDLE','idle-after-failed-turn')
                workflow('stop',runId=run['id'],revision=current_run()['revision'])
                if mcp:
                    time.sleep(2.5)
                    assert current_run()['status']=='stopping',current_run()
                    assert not [entry for entry in evidence() if entry['kind']=='stop']
                    # Leave the control stale so only the transcript observer
                    # can settle this continuation after its new failure.
                    configure(sourceHistory=native_input)
                    fail_native_turn()
                wait_for(lambda:current_run()['status']=='stopped',timeout=10)
                assert current_run()['attempts'][-1]['outbox']=='cancelled'
                assert not current_run()['artifacts']
                assert not [entry for entry in evidence() if entry['kind']=='stop']
                assert any(entry.get('method')=='armStop' for entry in evidence())
                assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
                host.wait(timeout=10)
                key='onlyPostMcpFailureSettlesStoppingWorkflow' if mcp else 'failedWorkflowStopsWithoutNativeClick'
                report['checks'][key]=True
                report['passed']=True
                return
            if args.case in mcp_recovery_cases:
                stop_only=args.case in stop_only_cases
                replay=args.case.endswith('-replay')
                _,bridge_read=open_wait(source_id,'crash-after-mcp-consumption')
                run=workflow('start',requirement='Recover original MCP result',definition={
                    'id':'mcp-recovery','name':'MCP recovery','schemaVersion':1,'revision':0,
                    'workspace':str(workspace),'branch':'main',
                    'steps':[step('first','text',source_id,[]),step('next','text',target_id,['first'])],
                    'limits':{'maxReworks':0,'stepTimeoutMs':45000,'runTimeoutMs':120000}})
                payload=bridge_read('resolveChecked')
                assert payload['requestId']=='crash-after-mcp-consumption'
                original={'page':'source','text':payload['text']}
                dispatch=re.search(r'^Dispatch: (.+)$',payload['text'],re.MULTILINE)[1]
                attempt=workflow('get',runId=run['id'])['run']['attempts'][-1]
                intent=attempt.get('antigravityDeliveryId',dispatch)
                def assert_pending():
                    if stop_only:
                        assert not ledger(source_id)
                        turn=saved(source_id)['antigravityWorkflowTurn']
                        assert turn['dispatch']==dispatch and turn['delivery']==intent and turn['thread']==source
                        mcp=turn['origin']['Mcp']
                        assert mcp['request']==payload['requestId'] and mcp['consumed'] is False
                    else:
                        assert ledger(source_id)[intent]['status']=='mcp'
                assert_pending()
                assert not any(message.get('workflowDispatchId')==dispatch for message in saved(source_id)['messages'])
                def native_finishes_during_restart():
                    # The fixture bridge consumed the reply. Its acknowledgement
                    # never reached the host, so its native scope stays pending.
                    if replay:
                        append_input(source,payload['text'])
                        finish(original)
                    else:
                        finish({'page':'source','text':'Dispatch: unrelated-dispatch'})
                restart(native_finishes_during_restart)
                time.sleep(2.5)
                current=workflow('get',runId=run['id'])['run']
                assert current['currentStep']==0 and not current['artifacts'],current
                assert_pending()
                if not stop_only:
                    assert receipt(intent,source_id)[1]['deliveryUnknown'] is True
                if replay:
                    assert not [entry for entry in evidence() if entry['kind']=='send']
                    report['checks']['replayedMcpResultCannotConfirmOriginalDelivery']=True
                else:
                    report['checks']['foreignMcpResultLeavesOriginalReceiptPending']=True
                    finish(original)
                    second=click(0)
                    assert second['page']=='target',second
                    second_dispatch=finish(second)
                    wait_for(lambda:workflow('get',runId=run['id'])['run']['status']=='succeeded')
                    current=workflow('get',runId=run['id'])['run']
                    if stop_only:
                        assert not ledger(source_id)
                        turn=saved(source_id)['antigravityWorkflowTurn']
                        assert turn['dispatch']==dispatch and turn['origin']['Mcp']['consumed'] is True
                    else:
                        assert receipt(intent,source_id)[1]['accepted'] is True
                    waits=json.loads((profile/'waits.json').read_text(encoding='utf-8'))['waits']
                    assert not any(wait['requestId']==payload['requestId'] for wait in waits),waits
                    assert [artifact['dispatchId'] for artifact in current['artifacts']]==[dispatch,second_dispatch]
                    assert len([entry for entry in evidence() if entry['kind']=='send'])==1
                    assert len([message for message in saved(source_id)['messages'] if message.get('workflowDispatchId')==dispatch])==1
                    report['checks']['mcpConsumptionRecoversTerminalDispatchOnceWithoutResend']=True
                assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
                host.wait(timeout=10)
                report['passed']=True
                return
            if args.case in ('recovery-order','replayed-unknown',*workflow_identity_cases):
                configure(sourceIdle=True,deferLog=True)
                run=workflow('start',requirement='Preserve message order',definition={
                    'id':'legacy-order-fixture','name':'Legacy order fixture','schemaVersion':1,'revision':0,
                    'workspace':str(workspace),'branch':'main',
                    'steps':[step('first','text',source_id,[]),step('next','text',target_id,['first'])],
                    'limits':{'maxReworks':0,'stepTimeoutMs':45000,'runTimeoutMs':120000}})
                original=click(0)
                wait_for(lambda: any(row['status']=='witnessed' for row in ledger(source_id).values()))
                attempt=workflow('get',runId=run['id'])['run']['attempts'][-1]
                intent=attempt.get('antigravityDeliveryId',attempt['dispatchId'])
                host.kill()
                host.wait(timeout=10)
                children.remove(host)
                saved_path=profile/'sessions.json'
                if args.case=='recovery-order':
                    persisted=json.loads(saved_path.read_text(encoding='utf-8'))
                    row=next(row for row in persisted['sessions'] if row['id']==source_id)
                    del row['antigravityDeliveries'][intent]['attempt']['history']
                    row['messages'].append({
                        'id':'manual-input','role':'user','ts':attempt['startedAt']+1,'body':'new manual input'})
                    saved_path.write_text(json.dumps(persisted),encoding='utf-8')
                logged=original['nativeInput'].copy()
                if args.case=='workflow-receipt-other-trajectory':
                    logged['trajectoryId']+='-other'
                elif args.case=='workflow-receipt-other-nanos':
                    logged['nanos']=(logged['nanos']+1)%1_000_000_000
                append_input(source,original['text'],logged)
                if args.case=='replayed-unknown':
                    append_input(source,original['text'])
                if args.case in workflow_identity_cases:
                    inputs=[json.loads(line) for line in transcript(source).read_text(encoding='utf-8').splitlines()]
                    assert sum(row.get('content')==original['text'] for row in inputs)==1
                    assert logged['position']==original['nativeInput']['position'] and logged!=original['nativeInput']
                finish(original)
                env['LINGER_TEST_RESUME_TOKEN']=ready['token']
                host=launch([str(args.binary.resolve()),'--workflow-host',str(profile)],'reopened.log',env)
                ready=wait_for(lambda:(lambda value:value if value.get('pid')==host.pid else None)(json.loads((profile/'control.json').read_text())))
                origin='http://127.0.0.1:'+str(ready['port'])
                if args.case in ('replayed-unknown',*workflow_identity_cases):
                    current=workflow('get',runId=run['id'])['run']
                    _, updated=helpers.api(origin,'/workflows',{'action':'reconcile','runId':run['id'],'revision':current['revision']},ready['token'])
                    time.sleep(2.5)  # More than the three native terminal samples.
                    current=workflow('get',runId=run['id'])['run']
                    assert receipt(intent,source_id)[1]['deliveryUnknown'] is True
                    record=ledger(source_id)[intent]
                    assert record['status']=='witnessed' and record['attempt']['input_witness']['input']==original['nativeInput']
                    assert not saved(source_id)['messages']
                    assert current['attempts'][-1]['outbox']!='accepted' and not current['artifacts'],(updated,current)
                    assert current['currentStep']==0 and click(0)==original
                    assert len([row for row in evidence() if row['kind']=='send'])==1
                    assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
                    host.wait(timeout=10)
                    check={
                        'replayed-unknown':'replayedPromptWithUnresolvedReceiptCannotAdvanceWorkflow',
                        'workflow-receipt-other-trajectory':'sameSecondDifferentTrajectoryCannotAcceptOrAdvanceWorkflow',
                        'workflow-receipt-other-nanos':'sameTrajectoryDifferentNanosecondCannotAcceptOrAdvanceWorkflow',
                    }[args.case]
                    report['checks'][check]=True
                    report['passed']=True
                    return
                wait_for(lambda: receipt(intent,source_id)[1].get('accepted') is True)
                def intervention():
                    current=workflow('get',runId=run['id'])['run']
                    return current if current.get('reason')=='client_user_intervention' else None
                current=wait_for(intervention)
                messages=next(row['messages'] for row in json.loads(saved_path.read_text(encoding='utf-8'))['sessions']
                    if row['id']==source_id)
                users=[message for message in messages if message['role']=='user']
                assert [message['id'] for message in users][-1]=='manual-input' and len(users)==2,users
                assert users[0]['workflowDispatchId']==attempt['dispatchId']
                assert current['currentStep']==0 and not current['artifacts']
                assert len([row for row in evidence() if row['kind']=='send'])==1
                assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
                host.wait(timeout=10)
                report['checks']['legacyReceiptKeepsNewerManualInputAndBlocksOldCompletion']=True
                report['passed']=True
                return
            if args.case in ('stop-only','delivery-only',*mcp_cases):
                if args.case in mcp_cases:
                    if args.case=='mcp-fail':
                        with transcript(source).open('a',encoding='utf-8') as out:
                            out.write(json.dumps({'type':'PLANNER_RESPONSE','status':'FAILED'})+'\n')
                    else:
                        configure(sourceHidden=True)
                    bridge_write,bridge_read=open_wait(source_id,'workflow-mcp')
                else:
                    configure(sourceIdle=True,requireWorkflowFence=args.case=='stop-only')
                    if args.case=='stop-only':
                        held_log=transcript(source).with_suffix('.held')
                        transcript(source).rename(held_log)
                run=workflow('start',requirement='Stop the original turn',definition={
                    'id':'independent-pilot','name':'Independent pilot','schemaVersion':1,'revision':0,
                    'workspace':str(workspace),'branch':'main',
                    'steps':[step('first','text',source_id,[])],
                    'limits':{'maxReworks':0,'stepTimeoutMs':45000,'runTimeoutMs':120000}})
                if args.case in mcp_cases:
                    if args.case!='mcp-fail':
                        def busy_retries(minimum):
                            attempt=workflow('get',runId=run['id'])['run']['attempts'][-1]
                            return attempt if attempt.get('busyCount',0)>=minimum else None
                        wait_for(lambda:busy_retries(1))
                        assert phone('/api/state?view='+source_id)[1]['waitSnapshot']['sessionRuntimeStatuses'][source_id]['status']=='waitingUser'
                        held_log=transcript(source).with_suffix('.held')
                        transcript(source).rename(held_log)
                        configure()
                        wait_for(lambda:busy_retries(2))
                        assert phone('/api/state?view='+source_id)[1]['waitSnapshot']['sessionRuntimeStatuses'][source_id]['status']=='waitingUser'
                        held_log.rename(transcript(source))
                    payload=bridge_read('resolveChecked')
                    assert payload['requestId']=='workflow-mcp'
                    row=saved(source_id)
                    if args.case=='mcp-stop':
                        mcp=row['antigravityWorkflowTurn']['origin']['Mcp']
                        assert mcp['request']=='workflow-mcp' and mcp['consumed'] is False,mcp
                    else:
                        staged=next(item for item in row['antigravityDeliveries'].values() if item['status']=='mcp')
                        assert staged['request']=='workflow-mcp' and staged['turn']['thread']==source
                        assert staged['turn']['cursor'] and staged['turn']['continued_after'] and staged['turn']['account']
                    bridge_write('resolveReceipt',{**payload,'accepted':True})
                else:
                    if args.case=='stop-only':
                        wait_for(lambda:workflow('get',runId=run['id'])['run']['attempts'][-1].get('busyCount',0)>=2)
                        assert not [entry for entry in evidence() if entry['kind'] in ('send','insert')]
                        held_log.rename(transcript(source))
                    first=click(0)
                    if args.case=='stop-only':
                        assert [entry for entry in evidence() if entry['kind']=='workflow-fence-before-click']
                        assert len([entry for entry in evidence() if entry['kind']=='send'])==1
                        report['checks']['stopOnlyWaitsForLogAndPersistsScopeBeforeFirstClick']=True
                def running():
                    current=workflow('get',runId=run['id'])['run']
                    return current if current['attempts'][-1]['outbox']=='accepted' else None
                current=wait_for(running)
                if args.case not in mcp_cases:
                    configure(sourceHistory=first['text'])
                row=saved(source_id)
                if args.case in ('delivery-only','mcp-delivery-stop','mcp-fail'):
                    assert row['antigravityDeliveries'] and 'antigravityWorkflowTurn' not in row
                else:
                    assert 'antigravityDeliveries' not in row and row['antigravityWorkflowTurn']['dispatch']==current['attempts'][-1]['dispatchId']
                if args.case=='mcp-fail':
                    set_native_status(source,'CASCADE_RUN_STATUS_IDLE','idle-after-continuation')
                    time.sleep(2.5)
                    current=workflow('get',runId=run['id'])['run']
                    assert current['status']=='running' and not current['artifacts'],current
                    with transcript(source).open('a',encoding='utf-8') as out:
                        out.write(json.dumps({'type':'PLANNER_RESPONSE','status':'ERROR'})+'\n')
                    def failed():
                        current=workflow('get',runId=run['id'])['run']
                        return current if current.get('reason')=='client_turn_failed:antigravity_native_turn_failed' else None
                    assert not wait_for(failed)['artifacts']
                    report['checks']['onlyPostMcpFailureEndsAttemptWithoutAssistantBody']=True
                else:
                    workflow('stop',runId=run['id'],revision=current['revision'])
                    wait_for(lambda:workflow('get',runId=run['id'])['run']['status']=='stopped')
                    assert len([entry for entry in evidence() if entry['kind']=='stop'])==1
                    scoped=any(entry.get('method')=='stopArmed' for entry in evidence())
                    assert scoped==(args.case!='delivery-only')
                if args.case in mcp_cases:
                    assert not [entry for entry in evidence() if entry['kind']=='send']
                    assert len([message for message in saved(source_id)['messages'] if message.get('workflowDispatchId')])==1
                if args.case in ('mcp-stop','mcp-delivery-stop'):
                    report['checks']['mcpWaitSurvivesMissingPageAndLogAndDispatchesOnce']=True
                assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
                host.wait(timeout=10)
                report['checks'][args.case]=True
                report['passed']=True
                return
            configure(sourceIdle=True)
            run=workflow('start',requirement='Fix fixture title',definition={
                'id':'repair-fixture','name':'Repair fixture','schemaVersion':1,'revision':0,
                'workspace':str(workspace),'branch':'main','steps':[
                    step('implement','execute',source_id,[]),
                    step('review','review',target_id,['implement'],'implement')],
                'limits':{'maxReworks':1,'stepTimeoutMs':45000,'runTimeoutMs':120000}})
            def attempt():
                return workflow('get',runId=run['id'])['run']['attempts'][-1]
            first=click(0)
            assert first['page']=='source'
            wait_for(lambda: any(row['status']=='accepted' for row in ledger(source_id).values()))
            (workspace/'title.txt').write_text('reviewed',encoding='utf-8')
            configure(sourceHistory=first['text'])
            finish(first,large_metadata=True)
            review=click(1)
            assert review['page']=='target'
            wait_for(lambda: any(row['status']=='accepted' for row in ledger(target_id).values()))
            finish(review,{'verdict':'changes_requested','findings':[{'severity':'P2','file':'title.txt','line':1,
                'description':'Fixture change requested','impact':'The title remains incomplete','suggestion':'Update title'}]})
            busy=wait_for(lambda: (lambda a: a if a['stepIndex']==0 and a.get('busyCount',0)>0 else None)(attempt()))
            old_intent=busy.get('antigravityDeliveryId',busy['dispatchId'])
            assert ledger(source_id)[old_intent]['status']=='busy'
            assert len([row for row in evidence() if row['kind']=='send'])==2
            (workspace/'parallel.txt').write_text('preserve this edit',encoding='utf-8')
            configure(sourceIdle=True,sourceHistory=first['text'],targetHistory=review['text'])
            repair=click(2)
            assert repair['page']=='source' and 'repairSourceTree' in repair['text']
            assert re.search(r'^Dispatch: (.+)$',repair['text'],re.MULTILINE)[1]==busy['dispatchId']
            accepted_attempt=wait_for(lambda: (lambda a: a if a['outbox']=='accepted' else None)(attempt()))
            new_intent=accepted_attempt['antigravityDeliveryId']
            assert new_intent!=old_intent and ledger(source_id)[new_intent]['status']=='accepted'
            assert ledger(source_id)[old_intent]['status']=='busy'
            assert len([row for row in evidence() if row['kind']=='send'])==3
            saved=json.loads((profile/'sessions.json').read_text(encoding='utf-8'))['sessions']
            source_row=next(row for row in saved if row['id']==source_id)
            assert source_row['messages'][-1]['workflowDispatchId']==busy['dispatchId']
            report['checks']['oversizedPlannerMetadataStillHandsOffVisibleResult']=True

            append_input(source,repair['text'])
            configure(sourceHistory=repair['text'],targetHistory=review['text'])
            current=workflow('get',runId=run['id'])['run']
            stopping=workflow('stop',runId=run['id'],revision=current['revision'])
            assert stopping['status']=='stopping'
            wait_for(lambda: 'stop requires verification' in (root/'host.log').read_text(encoding='utf-8'))
            assert not [row for row in evidence() if row['kind']=='stop']
            assert workflow('get',runId=run['id'])['run']['status']=='stopping'
            report['checks']['workflowStopUsesActualRepairReceiptAndRejectsReplayedDispatch']=True
            assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
            host.wait(timeout=10)
            report['checks']['busyRepairUsesNewLedgerIdForChangedPromptAndClicksOnce']=True
            report['passed']=True
            return
        if args.case in receipt_order_cases:
            configure(sourceIdle=True,pauseBeforeWitness=True)
            for intent,text in [('ordered-A','first native input'),('ordered-B','second native input')]:
                status,result=desktop('send',source_id,text=text,deliveryId=intent)
                assert status==409 and 'delivery_unknown' in result['error'],(status,result)
            waiting=saved(source_id)
            for intent in ('ordered-A','ordered-B'):
                attempt=waiting['antigravityDeliveries'][intent]
                assert attempt['status']=='sending' and attempt['attempt']['history']['tail']=='shared-tail',attempt
            assert [message['id'] for message in waiting['messages']]==['shared-tail']
            (root/'resume-witness').touch()
            order=['ordered-A','ordered-B'] if args.case=='receipt-order-ab' else ['ordered-B','ordered-A']
            for intent in order:
                assert receipt(intent,source_id)[1]['accepted'] is True
            assert [message['body'] for message in saved(source_id)['messages']]==[
                'existing history','first native input','second native input']
            assert len([entry for entry in evidence() if entry['kind']=='send'])==2
            assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
            host.wait(timeout=10)
            report['checks']['sharedHistoryAnchorFollowsNativeOrder']=True
            report['passed']=True
            return
        if args.case=='late-summary':
            def check_batch_stop(session, thread):
                set_native_status(thread,'CASCADE_RUN_STATUS_RUNNING','summary-catches-up')
                wait_for(lambda:phone('/api/state?view='+session)[1]['waitSnapshot']
                    ['sessionRuntimeStatuses'].get(session,{}).get('status')=='replying')
                wait_for(lambda: saved(session)['antigravityRunObservation']['pending'] is False)
                status,result=phone('/api/stop',{'sessionIds':[session],
                    'antigravityStopTargets':{session:current_turn(session)}})
                assert status==200 and [entry['sessionId'] for entry in result['stopped']]==[session],(status,result)
            configure(sourceIdle=True,deferRunStatus=True)
            set_native_status(source,'CASCADE_RUN_STATUS_IDLE','stale-source-idle')
            assert desktop('send',source_id,text='running after old observation limit',deliveryId='slow-summary')==(200,True)
            assert saved(source_id)['antigravityRunObservation']['pending'] is True
            time.sleep(31)
            check_batch_stop(source_id,source)
            report['checks']['acceptedRunRemainsObservableAfterFormerThirtySecondLimit']=True

            configure(deferRunStatus=True)
            set_native_status(target,'CASCADE_RUN_STATUS_IDLE','stale-target-idle')
            assert desktop('send',target_id,text='running after host restart',deliveryId='restart-summary')==(200,True)
            assert saved(target_id)['antigravityRunObservation']['pending'] is True
            restart()
            assert saved(target_id)['antigravityRunObservation']['pending'] is True
            check_batch_stop(target_id,target)
            report['checks']['acceptedRunObservationSurvivesRestartWithoutReceiptQuery']=True
            assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
            host.wait(timeout=10)
            report['passed']=True
            return
        if args.case=='terminal-failure':
            set_native_status(target,'CASCADE_RUN_STATUS_IDLE','idle-throughout')
            configure(deferRunStatus=True)
            assert desktop('send',target_id,text='fails between observations',deliveryId='terminal-failure')==(200,True)
            assert saved(target_id)['antigravityRunObservation']['pending'] is True
            status,result=desktop('recycle',target_id)
            assert status==409 and '待核对' in result['error'],(status,result)
            configure(account='wrong-owner',targetHistory='fails between observations')
            with transcript(target).open('a',encoding='utf-8') as out:
                out.write(json.dumps({'type':'PLANNER_RESPONSE','status':'FAILED'})+'\n')
            time.sleep(1.7)
            assert saved(target_id)['antigravityRunObservation']['pending'] is True
            configure(targetHistory='fails between observations')
            wait_for(lambda: saved(target_id)['antigravityRunObservation']['pending'] is False)
            status,result=desktop('recycle',target_id)
            assert status==200 and result['removed'] is True,(status,result)
            assert [entry['kind'] for entry in evidence() if entry['kind'] in ('send','stop')]==['send']
            assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
            host.wait(timeout=10)
            report['checks']['terminalFailureWithNoRunningSampleSettlesAndPermitsRecycle']=True
            report['checks']['terminalFailureRequiresOriginalAccount']=True
            report['passed']=True
            return
        if args.case in ('ordinary-stop-failed','ordinary-stop-failed-stop-only'):
            stop_only=args.case in stop_only_cases
            configure(sourceIdle=True,requireOrdinaryStopFence=stop_only)
            runs=[(source_id,source,'ordinary failure from desktop'),(target_id,target,'ordinary failure from phone')]
            if stop_only:
                original_log=transcript(source)
                held=original_log.with_suffix('.held')
                original_log.rename(held)
                try:
                    assert desktop('send',source_id,text=runs[0][2],deliveryId='ordinary-failed-run')==(200,False)
                    assert not [row for row in evidence() if row['kind'] in ('insert','send')]
                finally:
                    held.rename(original_log)
                report['checks']['stopOnlyOrdinarySendWaitsForOriginalLog']=True
            for sid,thread,text in runs:
                if stop_only and sid==target_id:
                    status,result=phone('/api/reply',{'sessionId':sid,'requestId':'ordinary-failed-run','text':text,'queue':False})
                    assert status in (200,202) and result['ok'] is True,(status,result)
                    wait_for(lambda:receipt('ordinary-failed-run',sid)[1].get('accepted') is True)
                else:
                    assert desktop('send',sid,text=text,deliveryId='ordinary-failed-run')==(200,True)
                wait_for(lambda:phone('/api/state?view='+sid)[1]['waitSnapshot']['sessionRuntimeStatuses']
                    .get(sid,{}).get('status')=='replying')
                if stop_only:
                    row=saved(sid)
                    proof=row['antigravityStopRun']
                    assert 'antigravityDeliveries' not in row and proof['thread']==thread and proof['account'] and proof['input'],row
                    with sqlite3.connect(db) as connection:
                        assert connection.execute('SELECT not_fully_idle FROM conversation_summaries WHERE conversation_id=?',(thread,)).fetchone()==(1,)
                else:
                    wait_for(lambda: saved(sid)['antigravityRunObservation']['pending'] is False)
            canceled={}
            for sid,thread,text in runs:
                _,canceled[sid]=open_wait(sid,'waiting-'+sid)
                with transcript(thread).open('a',encoding='utf-8') as out:
                    out.write(json.dumps({'type':'PLANNER_RESPONSE','status':'FAILED'})+'\n')
                set_native_status(thread,'CASCADE_RUN_STATUS_IDLE','failed-after-running')
            history={'sourceIdle':True,'sourceHistory':runs[0][2],'targetHistory':runs[1][2]}
            configure(**history,account='unrelated-owner')
            status,result=desktop('stop',source_id,antigravityStopTarget=current_turn(source_id))
            assert status==409 and '待核对' in result['error'],(status,result)
            configure(**history)
            status,result=desktop('stop',source_id,antigravityStopTarget=current_turn(source_id))
            assert status==200 and result['stopOutcome']=='ended' and result['aborted']==1,(status,result)
            status,result=phone('/api/stop',{'sessionIds':[target_id],
                'antigravityStopTargets':{target_id:current_turn(target_id)}})
            assert status==200 and not result['failed'] and len(result['stopped'])==1,(status,result)
            stopped=result['stopped'][0]
            assert stopped['sessionId']==target_id and stopped['result']['stopOutcome']=='ended' and stopped['result']['aborted']==1,stopped
            for sid,_,_ in runs:
                assert canceled[sid]('waitCancel')['requestId']=='waiting-'+sid
            assert not [row for row in evidence() if row['kind']=='stop']
            assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
            host.wait(timeout=10)
            report['checks']['desktopAndPhoneBatchClearOrdinaryFailedTurnsWithoutClick']=True
            report['checks']['ordinaryTerminalFailureRequiresReceiptAccount']=True
            report['passed']=True
            return
        if args.case=='stop-first-stale-page':
            configure(targetBusy=True)
            source_projection=current_turn(source_id)
            target_projection=current_turn(target_id)
            assert '.' in source_projection and '.' in target_projection
            # The DOM gets the next identical bubble before the native log.
            (root/'new-stop-bubble').touch()
            status,result=desktop('stop',source_id,antigravityStopTarget=source_projection)
            assert status==409 and '待核对' in result['error'],(status,result)
            assert 'antigravityStopAttempt' not in saved(source_id)
            assert '.' not in current_turn(source_id,False)
            # Also model a renderer replacing a bubble without changing its text or count.
            (root/'replace-stop-bubble').touch()
            status,result=phone('/api/stop',{'sessionId':target_id,'antigravityStopTarget':target_projection})
            assert status==502 and '待核对' in result['error'],(status,result)
            assert '.' not in current_turn(target_id,False)
            assert not [row for row in evidence() if row['kind']=='stop']
            report['checks']['firstStopRejectsIdenticalReplacementBeforeTranscriptAdvances']=True
            append_input(source,'继续',next(row['nativeInput'] for row in evidence() if row['kind']=='new-stop-bubble'))
            current=current_turn(source_id)
            assert current!=source_projection and '.' in current
            status,result=desktop('stop',source_id,antigravityStopTarget=current)
            assert status==200 and result['stopOutcome']=='ended',(status,result)
            append_input(target,'继续',next(row['nativeInput'] for row in evidence() if row['kind']=='replacement-bubble'))
            current=current_turn(target_id)
            assert current!=target_projection
            status,result=phone('/api/stop',{'sessionId':target_id,'antigravityStopTarget':current})
            assert status==200 and result['stopOutcome']=='ended',(status,result)
            assert [row['thread'] for row in evidence() if row['kind']=='stop']==[source,target]
            report['checks']['newLoggedInputCanReceiveItsOwnStop']=True
            assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
            host.wait(timeout=10)
            report['passed']=True
            return
        if args.case=='stop-cold-replacement':
            current_turn(target_id,False)
            first_probe=wait_for(lambda:next((row for row in evidence() if row['kind']=='cold-projection-result'),None))
            assert first_probe['issued'] is False,first_probe
            first_replacement=next(i for i,row in enumerate(evidence()) if row['kind']=='cold-replacement')
            first_capture=next(i for i,row in enumerate(evidence()) if row.get('method')=='captureStopTarget' and row['page']=='target')
            assert first_replacement<first_capture
            previous=current_turn(target_id,False)
            assert '.' not in previous,previous
            assert desktop('stop',target_id,antigravityStopTarget=previous)[0]==409
            assert phone('/api/stop',{'sessionId':target_id,'antigravityStopTarget':previous})[0]==502
            assert not [row for row in evidence() if row['kind']=='stop']
            append_input(target,'继续',cold_input)
            current=current_turn(target_id)
            assert current!=previous
            status,result=phone('/api/stop',{'sessionId':target_id,'antigravityStopTarget':current})
            assert status==200 and result['stopOutcome']=='ended',(status,result)
            assert [row['nativeInput'] for row in evidence() if row['kind']=='stop']==[cold_input]
            report['checks']['coldProjectionRefusesIdenticalReplacementUntilNativeIdentityMatches']=True
            assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
            host.wait(timeout=10)
            report['passed']=True
            return
        if args.case=='stop-cold-compact-log':
            intent='replacement-with-original-log-position'
            request={'sessionId':target_id,'requestId':intent,'text':'继续','queue':False}
            assert phone('/api/reply',request)[0]==202
            def witnessed():
                return saved(target_id).get('antigravityDeliveries',{}).get(intent,{}).get('status')=='witnessed'
            wait_for(witnessed)
            assert [row['nativeInput'] for row in evidence() if row['kind']=='send']==[cold_input]
            previous=current_turn(target_id,False)
            assert '.' not in previous
            assert desktop('stop',target_id,antigravityStopTarget=previous)[0]==409
            assert phone('/api/stop',{'sessionId':target_id,'antigravityStopTarget':previous})[0]==502
            assert not [row for row in evidence() if row['kind']=='stop']
            append_input(target,request['text'],cold_input,compact=True)
            assert len(set(transcript(target).read_text(encoding='utf-8').splitlines()))==1
            wait_for(lambda:receipt(intent)[1].get('accepted') is True)
            current=current_turn(target_id)
            assert current!=previous
            assert phone('/api/stop',{'sessionId':target_id,'antigravityStopTarget':previous})[0]==502
            status,result=phone('/api/stop',{'sessionId':target_id,'antigravityStopTarget':current})
            assert status==200 and result['stopOutcome']=='ended',(status,result)
            assert [row['nativeInput'] for row in evidence() if row['kind']=='stop']==[cold_input]
            report['checks']['compactCollisionNeedsOriginalDeliveryWitnessBeforeIssuingStop']=True
            assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
            host.wait(timeout=10)
            report['passed']=True
            return
        if args.case in replacement_delivery_cases:
            reuse=args.case in reused_delivery_cases
            configure(replaceDeliveryTail=True,reuseDeliveryTail=reuse,deferLog=True,pauseBeforeWitness=True)
            intent='replace-tail-original-intent'
            request={'sessionId':target_id,'requestId':intent,'text':'继续','queue':False}
            status,result=phone('/api/reply',request)
            assert status==202 and result['pending'] is True,(status,result)
            wait_for(lambda:any(row['kind']=='witness-paused' for row in evidence()))
            original=next(row for row in evidence() if row['kind']=='send-replaced-tail')
            assert original['reused']==reuse,original
            row=saved(target_id)
            assert row['antigravityDeliveries'][intent]['status']=='sending' and not row['messages'],row
            restart()
            assert receipt(intent)[1]['deliveryUnknown'] is True
            mismatch=args.case=='replace-delivery-tail-mismatched-id'
            ambiguous=args.case.endswith('-ambiguous')
            logged=original['nativeInput']
            if mismatch:
                position=logged['position']
                logged={'position':{**position,'createdAtSeconds':position['createdAtSeconds']+1}}
            append_input(target,request['text'],logged)
            if ambiguous:
                append_input(target,request['text'])
            (root/'resume-witness').touch()
            if mismatch or ambiguous:
                status,result=receipt(intent)
                assert status==200 and result['deliveryUnknown'] is True and not saved(target_id)['messages'],(status,result)
                record=saved(target_id)['antigravityDeliveries'][intent]
                assert record['status']=='witnessed' and record['attempt']['input_witness']['input']==original['nativeInput'],record
                assert desktop('send',target_id,text=request['text'],deliveryId=intent)[0]==409
            else:
                wait_for(lambda:receipt(intent)[1].get('accepted') is True)
                assert desktop('send',target_id,text=request['text'],deliveryId=intent)==(200,True)
                assert [row['body'] for row in saved(target_id)['messages']]==[request['text']]
            assert [row['nativeInput'] for row in evidence() if row['kind']=='send']==[original['nativeInput']]
            check='tailReplacementWithLoggedIdentityRecoversExactlyOnce'
            if mismatch:
                check='tailReplacementWithDifferentNativeIdentityStaysUnknown'
            elif ambiguous:
                check='tailReplacementWithTwoMatchingInputsStaysUnknown'
            if reuse:
                check='reusedBubbleWithTwoMatchingInputsStaysUnknown' if ambiguous else 'reusedBubbleRecoversExactlyOnce'
            report['checks'][check]=True
            assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
            host.wait(timeout=10)
            report['passed']=True
            return
        if args.case in ('send-before-click','send-before-click-same-page'):
            configure(pauseBeforeSendClick=True)
            intent='phone-interrupted-before-click'
            request={'sessionId':target_id,'requestId':intent,'text':'resume the original intent','queue':False}
            status,result=phone('/api/reply',request)
            assert status==202 and result['pending'] is True,(status,result)
            wait_for(lambda:any(row['kind']=='send-click-paused' for row in evidence()),timeout=10)
            original=saved(target_id)['antigravityDeliveries'][intent]
            assert original['status']=='sending' and original['attempt']['token'],original
            assert not [row for row in evidence() if row['kind']=='send']
            restart()
            expected=[]
            if args.case=='send-before-click-same-page':
                (root/'clear-preclick-draft').touch()
                second='second intent in the same page'
                assert desktop('send',target_id,text=second,deliveryId='second-on-original-page')==(200,True)
                expected.append(second)
                assert saved(target_id)['antigravityDeliveries'][intent]['status']=='sending'
            for _ in range(2):
                status,result=receipt(intent)
                assert status==200 and result['confirmedUnsent'] is True and result['requestId']==intent,(status,result)
                assert [row['text'] for row in evidence() if row['kind']=='send']==expected
            assert len([row for row in evidence() if row['kind']=='late-send-blocked'])==1
            assert saved(target_id)['antigravityDeliveries'][intent]['status']=='unsent'
            (root/'resume-send').touch()
            status,result=phone('/api/reply?retryOriginal=1',request)
            assert status in (200,202) and result['ok'] is True,(status,result)
            wait_for(lambda:receipt(intent)[1].get('accepted') is True)
            for _ in range(2):
                assert phone('/api/reply',request)[1]['accepted'] is True
            assert [row['text'] for row in evidence() if row['kind']=='send']==expected+[request['text']]
            assert sorted(row['body'] for row in saved(target_id)['messages'] if row['role']=='user')==sorted(expected+[request['text']])
            assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
            host.wait(timeout=10)
            report['checks']['statusProvesUnclickedAndInvalidatesDelayedNativeClick']=True
            report['checks']['explicitSameIdPhoneRetrySendsExactlyOnce']=True
            report['passed']=True
            return
        if args.case=='stop-projection-latency':
            configure(targetBusy=True,slowStopPage='source')
            open_wait(source_id,'slow-stop-projection')
            open_wait(target_id,'fast-stop-projection')
            target_ticket=current_turn(target_id)
            def captures(page):
                return sum(row.get('method')=='captureStopTarget' and row['page']==page for row in evidence())
            assert captures('source')>=1
            before=captures('target')
            samples=[]
            saw_slow_pending=False
            for _ in range(8):
                start=time.monotonic()
                status,frame=phone('/api/state?view='+target_id)
                samples.append(round((time.monotonic()-start)*1000,2))
                assert status==200,(status,frame)
                snapshot=frame['waitSnapshot']
                assert snapshot['sessionRuntimeStatuses'][source_id]['status']=='waitingUser'
                assert snapshot['antigravityStopTargets'][target_id]==target_ticket
                saw_slow_pending |= '.' not in snapshot['antigravityStopTargets'][source_id]
            assert saw_slow_pending
            assert max(samples)<250,samples
            assert captures('target')==before,(before,captures('target'))
            report['stateFrameMs']=samples
            source_ticket=current_turn(source_id)
            status,result=phone('/api/stop',{'sessionId':source_id,'antigravityStopTarget':source_ticket})
            assert status==200 and result['stopOutcome']=='ended',(status,result)
            assert [row['thread'] for row in evidence() if row['kind']=='stop']==[source]
            report['captureCalls']={'source':captures('source'),'target':captures('target')}
            report['checks']['slowPageDoesNotBlockStateFramesOrFastPage']=True
            report['checks']['repeatedStateFramesReuseFastPageTicket']=True
            report['checks']['continuouslySlowPageReceivesTicketAndStopsOnce']=True
            assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
            host.wait(timeout=10)
            report['passed']=True
            return
        if args.case in stop_retry_cases:
            configure(pauseBeforeStopClick=True,sourceStopMode='no-ack-running')
            original=current_turn(source_id)
            request={'sessionId':source_id,'antigravityStopTarget':original}
            interrupted=http.client.HTTPConnection('127.0.0.1',ready['port'],timeout=5)
            links.append(interrupted)
            interrupted.request('POST','/chatgpt',json.dumps({'op':'stop',**request}),{
                'Authorization':'Bearer '+ready['token'],'Content-Type':'application/json'})
            wait_for(lambda: any(row['kind']=='stop-click-paused' for row in evidence()),timeout=10)
            attempt=saved(source_id)['antigravityStopAttempt']
            assert not attempt['settled'] and attempt['target']==original and attempt['token'],attempt
            assert not [row for row in evidence() if row['kind']=='stop']
            restart(LINGER_ANTIGRAVITY_CONFIRMED_STOP='0')
            (root/'resume-stop').touch()
            status,result=phone('/api/stop',request)
            assert status==502 and '待核对' in result['error'] and not [row for row in evidence() if row['kind']=='stop'],(status,result)
            restart(LINGER_ANTIGRAVITY_CONFIRMED_STOP='1')
            if args.case=='stop-before-click-new-turn':
                # A new bubble can appear before its matching log entry.
                (root/'new-stop-bubble').touch()
                status,result=phone('/api/stop',request)
                assert status==502 and '待核对' in result['error'],(status,result)
                assert not [row for row in evidence() if row['kind']=='stop']
                append_input(source,'继续')
                assert current_turn(source_id,False)!=original
                status,result=phone('/api/stop',request)
                assert status==502 and '待核对' in result['error'],(status,result)
                assert not [row for row in evidence() if row['kind']=='stop']
                report['checks']['replacementBubbleBlocksStopBeforeItsLogIsWritten']=True
                report['checks']['unexecutedStopCannotClickReplacementTurnWithSameText']=True
            else:
                request['antigravityStopTarget']=current_turn(source_id)
                for _ in range(2):
                    status,result=phone('/api/stop',request)
                    assert status==502 and '待核对' in result['error'],(status,result)
                    stops=[row for row in evidence() if row['kind']=='stop']
                    assert len(stops)==1 and stops[0]['thread']==source,stops
                configure(sourceIdle=True)
                set_native_status(source,'CASCADE_RUN_STATUS_IDLE','late-confirmation-after-resume')
                status,result=phone('/api/stop',request)
                assert status==200 and result['stopOutcome']=='ended' and saved(source_id)['antigravityStopAttempt']['settled'],(status,result)
                assert len([row for row in evidence() if row['kind']=='stop'])==1
                report['checks']['explicitStopResumesPreclickCrashAndDoesNotRepeatClick']=True
            assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
            host.wait(timeout=10)
            report['passed']=True
            return
        if args.case=='tool-step-failure':
            message='tool fails and the original turn continues'
            set_native_status(target,'CASCADE_RUN_STATUS_IDLE','stale-idle')
            configure(deferRunStatus=True)
            assert desktop('send',target_id,text=message,deliveryId='tool-step-failure')==(200,True)
            with transcript(target).open('a',encoding='utf-8') as out:
                out.write(json.dumps({'type':'TOOL_RESULT','status':'FAILED'})+'\n')
            time.sleep(1.7)
            assert saved(target_id)['antigravityRunObservation']['pending'] is True
            status,result=desktop('recycle',target_id)
            assert status==409 and '待核对' in result['error'],(status,result)
            assert not [row for row in evidence() if row['kind']=='stop']
            with transcript(target).open('a',encoding='utf-8') as out:
                out.write(json.dumps({'type':'TOOL_CALL','status':'RUNNING'})+'\n')
            set_native_status(target,'CASCADE_RUN_STATUS_RUNNING','same-turn-resumed')
            wait_for(lambda:phone('/api/state?view='+target_id)[1]['waitSnapshot']
                ['sessionRuntimeStatuses'].get(target_id,{}).get('status')=='replying')
            wait_for(lambda: saved(target_id)['antigravityRunObservation']['pending'] is False)
            assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
            host.wait(timeout=10)
            report['checks']['toolFailureWithStaleIdleRetainsObservationAndBlocksRecycle']=True
            report['checks']['toolContinuesOnSameNativeTurn']=True
            report['passed']=True
            return
        if args.case in recovery_cases:
            def clicks(kind):
                return [row for row in evidence() if row['kind']==kind]
            if args.case in ('same-page-recovery','ordinary-history'):
                configure(sourceIdle=True,pauseBeforeWitness=True,pauseOnlyFirst=True)
                status,result=phone('/api/reply',{'sessionId':source_id,'requestId':'original-A','text':'first native input','queue':False})
                assert status==202,(status,result)
                wait_for(lambda: any(entry['kind']=='witness-paused' for entry in evidence()))
                assert saved(source_id)['antigravityDeliveries']['original-A']['status']=='sending'
                def legacy_history():
                    path=profile/'sessions.json'
                    data=json.loads(path.read_text(encoding='utf-8'))
                    row=next(row for row in data['sessions'] if row['id']==source_id)
                    del row['antigravityDeliveries']['original-A']['attempt']['history']
                    row['messages'].append({'id':'new-manual','role':'user','ts':int(time.time()*1000),'body':'new manual input'})
                    path.write_text(json.dumps(data),encoding='utf-8')
                restart(legacy_history if args.case=='ordinary-history' else None)
                if args.case=='same-page-recovery':
                    assert desktop('send',source_id,text='second native input',deliveryId='original-B')==(200,True)
                    assert receipt('original-B',source_id)[1]['accepted'] is True
                    assert saved(source_id)['antigravityDeliveries']['original-A']['status']=='sending'
                else:
                    (root/'resume-witness').touch()
                assert receipt('original-A',source_id)[1]['accepted'] is True
                messages=[entry['body'] for entry in saved(source_id)['messages'] if entry['role']=='user']
                if args.case=='same-page-recovery':
                    assert messages==['first native input','second native input'] and len(clicks('send'))==2,messages
                    report['checks']['samePageKeepsBothWitnessTokensAcrossHostRestart']=True
                else:
                    assert messages==['new manual input'] and len(clicks('send'))==1,messages
                    assert receipt('original-A',source_id)[1]['historyOrderPending'] is True
                    report['checks']['ordinaryLegacyReceiptPreservesManualInputAndDefersUnplacedHistory']=True
            else:
                configure(sourceStopMode='no-ack')
                original=current_turn(source_id)
                status,result=desktop('stop',source_id,antigravityStopTarget=original)
                assert status==409 and len(clicks('stop'))==1,(status,result)
                if args.case=='stop-rollback':
                    restart(LINGER_ANTIGRAVITY_CONFIRMED_STOP='0',LINGER_ANTIGRAVITY_CONFIRMED_DELIVERY='0')
                    set_native_status(source,'CASCADE_RUN_STATUS_IDLE','late-stop-after-rollback')
                    status,result=phone('/api/stop',{'sessionId':source_id})
                    assert status==200 and result['stopOutcome']=='ended',(status,result)
                    assert len(clicks('stop'))==1
                    report['checks']['historicSessionUsesReadOnlyStopReceiptAfterRollback']=True
                else:
                    _,bridge_read=open_wait(source_id,'new-wait-between-stops')
                    set_native_status(source,'CASCADE_RUN_STATUS_IDLE','late-ack-before-new-scope')
                    status,result=desktop('stop',source_id,antigravityStopTarget=original)
                    assert status==409 and len(clicks('stop'))==1,(status,result)
                    current=current_turn(source_id)
                    assert current!=original
                    status,result=desktop('stop',source_id,antigravityStopTarget=current)
                    assert status==200 and result['stopOutcome']=='ended' and result['aborted']==1,(status,result)
                    assert bridge_read('waitCancel')['requestId']=='new-wait-between-stops'
                    assert len(clicks('stop'))==1
                    report['checks']['explicitNewScopeClearsOnlyTheNewWaitWithoutAnotherClick']=True
            assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
            host.wait(timeout=10)
            report['passed']=True
            return
        if args.case=='legacy-modern-stop':
            def stop_desktop():
                return helpers.api(origin,'/chatgpt',{'op':'stop','sessionId':source_id},ready['token'])
            def stop_phone(session):
                endpoint='http://127.0.0.1:'+str(ready['mobilePort'])
                return helpers.api(endpoint,'/api/stop?k='+ready['token'],{'sessionId':session},ready['token'])
            def stops():
                return [event['thread'] for event in evidence() if event['kind']=='stop']
            def status_of(thread):
                with sqlite3.connect(db) as connection:
                    return connection.execute('SELECT status FROM conversation_summaries WHERE conversation_id=?',(thread,)).fetchone()[0]
            configure(modernStop=True,sourceIdle=False,sidebarOnly=True)
            status,result=stop_desktop()
            assert status==409 and '中止按钮' in result['error'] and not stops(),(status,result)
            assert status_of(source)=='CASCADE_RUN_STATUS_RUNNING'
            configure(modernStop=True,sourceIdle=False,stopMode='no-ack')
            status,result=stop_desktop()
            assert status==409 and '待核对' in result['error'] and stops()==[source],(status,result)
            assert status_of(source)=='CASCADE_RUN_STATUS_RUNNING'
            configure(modernStop=True,sourceIdle=False)
            status,result=stop_desktop()
            assert status==200 and result['stopOutcome']=='ended' and stops()==[source,source],(status,result)
            assert status_of(source)=='CASCADE_RUN_STATUS_IDLE'
            assert status_of(target)=='CASCADE_RUN_STATUS_RUNNING'
            configure(modernStop=True,sourceIdle=True,targetBusy=True)
            status,result=stop_phone(target_id)
            assert status==200 and result['stopOutcome']=='ended' and stops()==[source,source,target],(status,result)
            assert status_of(target)=='CASCADE_RUN_STATUS_IDLE'
            report['checks']['modernCancelRequiresNativeAcknowledgementAndPreservesOtherConversation']=True
            assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
            host.wait(timeout=10)
            report['passed']=True
            return
        if args.case=='confirmed':
            def desktop(op,session,**payload):
                return helpers.api(origin,'/chatgpt',{'op':op,'sessionId':session,**payload},ready['token'])
            def phone(path,payload=None):
                endpoint='http://127.0.0.1:'+str(ready['mobilePort'])
                return helpers.api(endpoint,path+('&' if '?' in path else '?')+'k='+ready['token'],payload,ready['token'])
            def receipt(intent, session=target_id):
                return phone('/api/reply-status?sessionId='+session+'&requestId='+intent)
            def saved(sid):
                return next(row for row in json.loads((profile/'sessions.json').read_text(encoding='utf-8'))['sessions'] if row['id']==sid)
            def native_status(thread):
                with sqlite3.connect(db) as connection:
                    return connection.execute('SELECT status FROM conversation_summaries WHERE conversation_id=?',(thread,)).fetchone()[0]
            def set_native_status(thread, status, revision):
                with sqlite3.connect(db) as connection:
                    connection.execute('UPDATE conversation_summaries SET status=?,last_modified_time=?,not_fully_idle=? WHERE conversation_id=?',
                        (status,revision,int(status=='CASCADE_RUN_STATUS_RUNNING'),thread))
            def clicks(kind):
                return [entry for entry in evidence() if entry['kind']==kind]
            def grow_log(thread):
                with transcript(thread).open('a',encoding='utf-8') as out:
                    out.write(json.dumps({'type':'TOOL_RESULT','content':'x'*(5*1024*1024)})+'\n')
            def stop(session):
                return desktop('stop',session,antigravityStopTarget=current_turn(session))
            def phone_reply(session, intent, text='', images=None):
                return phone('/api/reply',{'sessionId':session,'requestId':intent,'text':text,
                    'images':images or [],'queue':False})
            def accepted(intent, session=target_id):
                return wait_for(lambda: receipt(intent,session)[1].get('accepted') is True)

            configure(targetBusy=True)
            stale=current_turn(target_id)
            append_input(target,'继续')
            grow_log(target)
            assert stale!=current_turn(target_id,False)
            status,result=phone('/api/stop',{'sessionId':target_id,'antigravityStopTarget':stale})
            assert status==502 and '待核对' in result['error'] and not clicks('stop'),(status,result)
            status,result=desktop('stop',target_id)
            assert status==409 and '待核对' in result['error'] and not clicks('stop'),(status,result)
            report['checks']['stopForFormerIdenticalTurnCannotClickNextTurn']=True
            configure(targetBusy=True,sidebarOnly=True)
            status,result=stop(target_id)
            assert status==409 and '待核对' in result['error'] and not clicks('stop'),(status,result)
            configure(targetBusy=True,stopMode='no-ack')
            original_stop=current_turn(target_id)
            status,result=desktop('stop',target_id,antigravityStopTarget=original_stop)
            assert status==409 and '待核对' in result['error'] and len(clicks('stop'))==1,(status,result)
            set_native_status(target,'CASCADE_RUN_STATUS_IDLE','late-original-stop')
            status,result=desktop('stop',target_id,antigravityStopTarget=original_stop)
            assert status==200 and result['stopOutcome']=='ended' and len(clicks('stop'))==1,(status,result)
            report['checks']['lateStopAcknowledgementConfirmsWithoutFinalAssistantOrAnotherClick']=True

            append_input(target,'manually resumed')
            set_native_status(target,'CASCADE_RUN_STATUS_RUNNING','next-turn')
            configure(targetBusy=True,targetHistory='manually resumed',stopMode='advance')
            status,result=stop(target_id)
            assert status==409 and '待核对' in result['error'] and len(clicks('stop'))==2,(status,result)
            configure(targetBusy=True,targetHistory='new native turn')
            status,result=phone('/api/stop',{'sessionId':target_id,'antigravityStopTarget':current_turn(target_id)})
            assert status==200 and result['stopOutcome']=='ended',(status,result)
            assert all(entry['thread']==target and entry['page']=='target' for entry in clicks('stop'))
            assert native_status(source)=='CASCADE_RUN_STATUS_RUNNING'
            report['checks']['onlyExactWindowStopsAndOnlyWithNativeTerminalEvidence']=True
            report['checks']['stopFindsUserInputBeforeLargeToolLog']=True

            configure(targetHistory='new native turn')
            before=len(clicks('send'))
            for intent in ('repeat-1','repeat-1','repeat-2'):
                status,result=phone_reply(target_id,intent,'继续')
                assert status in (200,202) and result['ok'] is True,(status,result)
            accepted('repeat-1')
            accepted('repeat-2')
            assert len(clicks('send'))==before+2 and len(saved(target_id)['messages'])==2
            assert receipt('repeat-2')[1]['accepted'] is True
            status,result=desktop('send',target_id,text='changed',deliveryId='repeat-2')
            assert status==409 and '另一条消息' in result['error'] and len(clicks('send'))==before+2
            report['checks']['mobileSameTextTwoIntentsAndRetryExactlyOnce']=True

            configure(targetHistory='继续',concurrentSend=True)
            status,result=desktop('send',target_id,text='same text from both windows',deliveryId='ambiguous')
            assert status==409 and 'delivery_unknown' in result['error'],(status,result)
            assert receipt('ambiguous')[1]['deliveryUnknown'] is True
            assert len(saved(target_id)['messages'])==2 and len(clicks('send'))==before+3
            report['checks']['concurrentNativeIdenticalTextRemainsUnknown']=True

            prefix='x'*160
            configure(recordText=prefix+' other')
            status,result=desktop('send',target_id,text=prefix+' expected',deliveryId='partial-match')
            assert status==409 and 'delivery_unknown' in result['error'],(status,result)
            assert len(saved(target_id)['messages'])==2
            report['checks']['nativeLogRequiresFullText']=True

            image={'name':'confirmed.png','mimeType':'image/png','data':'QUJD'}
            configure(rejectQuota=True)
            status,result=desktop('send',target_id,text='',images=[image],deliveryId='image')
            assert status==409 and '额度不足' in result['error'],(status,result)
            preserved=clicks('send')[-1]['text']
            attachments=list(root.rglob('img*confirmed*'))
            assert len(attachments)==1 and attachments[0].read_bytes()==b'ABC'
            configure(targetDraft=preserved)
            response=desktop('send',target_id,text='',images=[image],deliveryId='image')
            assert response==(200,True),response
            assert clicks('send')[-1]['text']==preserved and list(root.rglob('img*confirmed*'))==attachments
            image_body=saved(target_id)['messages'][-1]['body']
            assert image_body=='![confirmed.png](data:image/png;base64,QUJD)\n\n', image_body
            report['checks']['quotaRejectPreservesPureImageAndRetryReusesAttachment']=True

            configure(sectionless=True,deferRunStatus=True)
            response=desktop('send',draft_id,text='new in the original project',deliveryId='project-draft')
            assert response==(200,True),response
            assert saved(draft_id)['antigravityConversationId']==created
            report['checks']['newThreadUsesNativeProjectBinding']=True
            assert native_status(created)=='CASCADE_RUN_STATUS_IDLE'
            before_recycle=len(clicks('stop'))
            status,result=desktop('recycle',draft_id)
            assert status==409 and '待核对' in result['error'] and saved(draft_id)['id']==draft_id,(status,result)
            assert len(clicks('stop'))==before_recycle
            set_native_status(created,'CASCADE_RUN_STATUS_RUNNING','summary-catches-up')
            report['checks']['justAcceptedInputWithStaleIdleSummaryIsNotRecycled']=True
            wait_for(lambda: phone('/api/state?view='+draft_id)[1]['waitSnapshot']
                ['sessionRuntimeStatuses'].get(draft_id,{}).get('status')=='replying')
            turn=current_turn(draft_id)
            status,result=phone('/api/stop',{'sessionIds':[draft_id],'antigravityStopTargets':{draft_id:turn}})
            assert status==200 and [entry['sessionId'] for entry in result['stopped']]==[draft_id],(status,result)
            report['checks']['delayedRunningSummaryRecoversBatchStopWithoutReceiptQuery']=True

            configure(sourceIdle=True)
            response=desktop('send',source_id,text='background running',deliveryId='seed-batch')
            assert response==(200,True),response
            configure(sourceHistory='background running',targetHistory=preserved,targetBusy=True,sourceStopMode='no-ack')
            turns={sid:current_turn(sid) for sid in (source_id,target_id)}
            status,result=desktop('stop_sessions',target_id,sessionIds=[source_id,target_id],antigravityStopTargets=turns)
            assert status==200 and [entry['sessionId'] for entry in result['stopped']]==[target_id],(status,result)
            assert [entry['sessionId'] for entry in result['failed'] if entry['pending']]==[source_id],(status,result)
            report['checks']['mixedBatchKeepsUnconfirmedTarget']=True
            configure(sourceHistory='background running',sourceStopMode='no-ack')
            status,result=desktop('recycle',source_id)
            assert status==409 and '待核对' in result['error'] and saved(source_id)['id']==source_id,(status,result)
            report['checks']['recyclePreservesSessionWithUnconfirmedStop']=True
            sent_stops=len(clicks('stop'))
            set_native_status(source,'CASCADE_RUN_STATUS_IDLE','late-source-stop')
            configure(sourceIdle=True,sourceHistory='background running')
            assert receipt('legacy-mcp',source_id)[1]['deliveryUnknown'] is True
            status,result=desktop('recycle',source_id)
            assert status==200 and result['removed'] and len(clicks('stop'))==sent_stops,(status,result)
            recycled=next(row for row in json.loads((profile/'sessions.json').read_text(encoding='utf-8'))['deletedSessions']
                if row['id']==source_id)
            assert recycled['antigravityDeliveries']['legacy-mcp']['status']=='mcp'
            report['checks']['verifiedNativeStopAllowsRecycleWhileLegacyMcpReceiptRemainsUnknown']=True

            old_log=transcript(target).with_suffix('.saved')
            transcript(target).rename(old_log)
            before_missing=len(clicks('send'))
            status,result=desktop('send',target_id,text='need native checkpoint',deliveryId='no-checkpoint')
            assert status==409 and '日志' in result['error'] and len(clicks('send'))==before_missing,(status,result)
            old_log.rename(transcript(target))
            report['checks']['boundConversationRequiresCheckpointBeforeClick']=True

            local_count=len(saved(target_id)['messages'])
            sent_count=len(clicks('send'))
            configure(targetHistory='继续',deferLog=True)
            status,result=desktop('send',target_id,text='delayed native record')
            assert status==409 and 'delivery_unknown' in result['error'],(status,result)
            legacy_intent=re.search(r'\[requestId=([^\]]+)\]',result['error']).group(1)
            assert receipt(legacy_intent)[1]['deliveryUnknown'] is True
            assert len(saved(target_id)['messages'])==local_count
            report['checks']['legacyUnknownResponseCarriesQueryableId']=True

            crash_thread=str(uuid.uuid4())
            crash_draft=draft_id+'-preserve'
            configure(sectionless=True,created=crash_thread,pauseBeforeWitness=True,createdBusy=True)
            status,result=phone_reply(crash_draft,'phone-draft-crash',images=[image])
            assert status==202 and result['requestId']=='phone-draft-crash',(status,result)
            wait_for(lambda: any(entry['kind']=='witness-paused' for entry in evidence()))
            draft=saved(crash_draft)
            assert draft['antigravityDeliveries']['phone-draft-crash']['status']=='sending' and not draft['messages']
            assert 'antigravityConversationId' not in draft
            host.kill()
            host.wait(timeout=10)
            children.remove(host)
            for attachment in attachments:
                attachment.unlink()
            if args.legacy_image_display:
                saved_file=profile/'sessions.json'
                value=json.loads(saved_file.read_text(encoding='utf-8'))
                draft=next(row for row in value['sessions'] if row['id']==crash_draft)
                for staged in draft['antigravityDeliveries']['phone-draft-crash']['attempt']['display']['images']:
                    del staged['data']
                saved_file.write_text(json.dumps(value),encoding='utf-8')
            env.update(LINGER_TEST_RESUME_TOKEN=ready['token'],LINGER_ANTIGRAVITY_CONFIRMED_DELIVERY='0')
            host=launch([str(args.binary.resolve()),'--workflow-host',str(profile)],'reopened.log',env)
            ready=wait_for(lambda:(lambda value:value if value.get('pid')==host.pid else None)(json.loads((profile/'control.json').read_text())))
            origin='http://127.0.0.1:'+str(ready['port'])
            status,result=desktop('recycle',crash_draft)
            assert status==409 and '待核对' in result['error'] and not saved(crash_draft)['messages'],(status,result)
            report['checks']['recycleBeforeFirstStatusQueryPreservesUnconfirmedDraft']=True
            (root/'resume-witness').touch()
            delayed=next(row['nativeInput'] for row in clicks('send') if row['text']=='delayed native record')
            append_input(target,'delayed native record',delayed)
            grow_log(target)
            append_input(target,'different manual follow-up')
            accepted(legacy_intent)
            response=desktop('send',target_id,text='delayed native record',deliveryId=legacy_intent)
            assert response==(200,True),response
            accepted('phone-draft-crash',crash_draft)
            initial_image_receipt=receipt('phone-draft-crash',crash_draft)[1]
            assert initial_image_receipt['imagePreviewPending']==args.legacy_image_display,initial_image_receipt
            status,result=phone_reply(crash_draft,'phone-draft-crash',images=[image])
            assert status in (200,202) and result['ok'] is True,(status,result)
            accepted('phone-draft-crash',crash_draft)
            assert saved(crash_draft)['antigravityConversationId']==crash_thread
            assert [message['body'] for message in saved(crash_draft)['messages']]==[image_body]
            assert len(saved(target_id)['messages'])==local_count+1 and len(clicks('send'))==sent_count+2
            _,frame=phone('/api/state?view='+crash_draft)
            assert frame['waitSnapshot']['sessionRuntimeStatuses'][crash_draft]['status']=='replying'
            turn=current_turn(crash_draft)
            status,result=phone('/api/stop',{'sessionIds':[crash_draft],'antigravityStopTargets':{crash_draft:turn}})
            assert status==200 and [entry['sessionId'] for entry in result['stopped']]==[crash_draft],(status,result)
            assert native_status(crash_thread)=='CASCADE_RUN_STATUS_IDLE'
            report['checks']['readOnlyRecoveryAcrossRestartAndPilotRollback']=True
            report['checks']['mobileDraftRecoversImageAfterStagedFileWasDeleted']=True
            if args.legacy_image_display:
                assert receipt('phone-draft-crash',crash_draft)[1]['imagePreviewPending'] is False
                report['checks']['samePhoneIntentRepairsLegacyPreviewWithoutAnotherSend']=True
            report['checks']['delayedDeliveryCanBeConfirmedAfterLargeToolLog']=True
            report['checks']['witnessedDeliverySurvivesLaterDifferentNativeInput']=True
            report['checks']['recoveredRunningDraftIsEligibleForPhoneBatchStop']=True

            assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
            host.wait(timeout=10)
            report['passed']=True
            return
        if args.case=='sectionless':
            db=fixture_home/'.gemini/antigravity/conversation_summaries.db'
            db.parent.mkdir(parents=True)
            # Match the native summary fields read by the Rust host.
            connection=sqlite3.connect(db)
            with connection:
                connection.execute('''CREATE TABLE conversation_summaries (
                    conversation_id TEXT PRIMARY KEY, title TEXT, workspace_uris TEXT, status TEXT,
                    last_modified_time TEXT, not_fully_idle INTEGER, project_id TEXT)''')
            connection.close()

            new_thread=dict(sectionless=True,summariesDb=str(db))
            configure(**new_thread)
            assert send(draft_id,'new message on a bare thread route')==(200,True)
            saved=lambda sid:next(r for r in json.loads((profile/'sessions.json').read_text(encoding='utf-8'))['sessions'] if r['id']==sid)
            row=saved(draft_id)
            assert row['antigravityConversationId']==created and row['antigravityDraft'] is False
            assert len(row['messages'])==1
            report['checks']['bareRouteBindsOnlyAfterNativeProjectConfirmation']=True

            wrong_draft=draft_id+'-preserve'
            configure(sectionless=True)
            status,value=send(wrong_draft,'matching text in an existing thread')
            assert status==409 and '未能确认' in value['error'],(status,value)
            report['checks']['knownThreadCannotBindToAnotherDraft']=True

            for wrong in ({'recordProject':'other-project'},{'recordWorkspace':str(root/'other-workspace')}):
                configure(**new_thread,created=str(uuid.uuid4()),**wrong)
                status,value=send(wrong_draft,'unrelated same-text user message')
                assert status==409 and '未能确认' in value['error'],(status,value)
                row=saved(wrong_draft)
                assert row['antigravityDraft'] is True and 'antigravityConversationId' not in row and not row['messages']
            assert len([e for e in evidence() if e['kind']=='send'])==4
            report['checks']['wrongProjectOrWorkspaceCannotBindEvenWithMatchingUserText']=True
            helpers.api(origin,'/shutdown',{},ready['token']);host.wait(timeout=10);report['passed']=True
            return
        if args.case=='retry-image':
            image={'name':'retry.png','mimeType':'image/png','data':'QUJD'}
            payload={'op':'send','sessionId':target_id,'text':'same image prompt','images':[image]}
            configure(rejectQuota=True,failureContextOnce=True)
            status,value=helpers.api(origin,'/chatgpt',payload,ready['token'])
            assert status==409 and '额度不足' in value['error'],(status,value)
            sent=[e for e in evidence() if e['kind']=='send']
            preserved=sent[-1]['text']
            staged=list(fixture_home.rglob('img*retry*.png'))
            assert len(staged)==1,staged
            attachment_dir=staged[0].parent
            files=list(attachment_dir.iterdir());assert files==staged
            report['checks']['quotaRejectionReportsRealReason']=True
            assert any(e['kind']=='transient-failure-context' for e in evidence())
            report['checks']['transientContextDuringRejectionProbeIsRetried']=True
            configure(targetDraft=preserved,rejectQuota=True)
            before=len([e for e in evidence() if e['kind']=='insert'])
            status,value=helpers.api(origin,'/chatgpt',payload,ready['token'])
            assert status==409 and '额度不足' in value['error'],(status,value)
            assert len([e for e in evidence() if e['kind']=='insert'])==before
            assert list(attachment_dir.iterdir())==files
            assert [e for e in evidence() if e['kind']=='send'][-1]['text']==preserved
            report['checks']['identicalImageRetryReusesDraftWithoutTypingOrNewFiles']=True
            legacy=attachment_dir/'img123-legacy.png';legacy.write_bytes(b'ABC')
            legacy_prompt=preserved.replace(str(files[0]).replace('\\','/'),str(legacy).replace('\\','/'))
            configure(targetDraft=legacy_prompt)
            phone='http://127.0.0.1:'+str(ready['mobilePort'])
            status,value=helpers.api(phone,'/api/reply?k='+ready['token'],
                {'sessionId':target_id,'text':'same image prompt','images':[image],'queue':False},ready['token'])
            assert status==200 and value['ok'] is True and not value.get('queued'),(status,value)
            assert [e for e in evidence() if e['kind']=='send'][-1]['text']==legacy_prompt
            assert len([e for e in evidence() if e['kind']=='insert'])==before
            assert len(list(attachment_dir.iterdir()))==2
            report['checks']['phoneRecoversLegacyTimestampDraftWithVerifiedBytes']=True
            configure(targetDraft=legacy_prompt)
            legacy.write_bytes(b'XYZ')
            status,value=helpers.api(origin,'/chatgpt',payload,ready['token'])
            assert status==409 and '未发送内容' in value['error'],(status,value)
            assert len([e for e in evidence() if e['kind']=='send'])==3
            report['checks']['differentImageBytesStillProtectDraft']=True
            helpers.api(origin,'/shutdown',{},ready['token']);host.wait(timeout=10);report['passed']=True
            return
        if args.case=='busy-image':
            image={'name':'busy-fixture.png','mimeType':'image/png','data':'QUJD'}
            assert helpers.api(origin,'/chatgpt',{'op':'send','sessionId':source_id,'text':'busy image','images':[image]},ready['token'])==(200,False)
            assert not list(root.rglob('img*busy-fixture*')),'busy retry must not materialize a new attachment'
            assert not [e for e in evidence() if e['kind'] in ('insert','send')]
            report['checks']['busyImageDoesNotMaterializeOrType']=True
            helpers.api(origin,'/shutdown',{},ready['token']);host.wait(timeout=10);report['passed']=True
            return
        if args.case=='all':
            response=send(source_id,'must queue')
            assert response==(200,False),response
            assert not [e for e in evidence() if e['kind'] in ('insert','send')]
            report['checks']['sameBusyTargetQueuesWithoutInput']=True
            assert send(target_id,'independent existing')==(200,True)
            sent=[e for e in evidence() if e['kind']=='send']
            assert len(sent)==1 and sent[0]['page']=='target' and target in sent[0]['href']
            report['checks']['exactIdleWindowSendsWhileAnotherRuns']=True
            configure()
            assert send(draft_id,'independent draft')==(200,True)
            sent=[e for e in evidence() if e['kind']=='send']
            assert len(sent)==2 and sent[-1]['page']=='source' and sent[-1]['href'].endswith('/?section=project')
            rows=json.loads((profile/'sessions.json').read_text(encoding='utf-8'))['sessions']
            assert next(r for r in rows if r['id']==draft_id)['antigravityConversationId']==created
            assert not next(r for r in rows if r['id']==source_id)['messages']
            report['checks']['newDraftSendsAndBindsDespiteBusySourceAndPageReordering']=True
            configure(targetBusy=True)
            assert send(target_id,'busy destination')==(200,False)
            assert len([e for e in evidence() if e['kind']=='send'])==2
            report['checks']['busyDestinationStillQueues']=True
            configure(draft='unrelated preserved source draft')
            # Target is in its own page, so the unrelated source draft stays untouched.
            assert send(target_id,'target owns its input')==(200,True)
            assert len([e for e in evidence() if e['kind']=='send'])==3
            report['checks']['unrelatedDraftDoesNotMoveToTargetWindow']=True
            status,value=send(draft_id+'-preserve','must preserve source input')
            assert status==409 and '未发送内容' in value['error']
            assert len([e for e in evidence() if e['kind']=='send'])==3
            report['checks']['sourceDraftProtectedBeforeNavigation']=True
            configure(targetHidden=True,busyAfterNavigate=True)
            assert send(target_id,'destination starts running during navigation')==(200,False)
            assert len([e for e in evidence() if e['kind']=='insert'])==3
            report['checks']['destinationBusyRaceQueuesWithoutTyping']=True
            if args.desktop_only:
                assert helpers.api(origin,'/shutdown',{},ready['token'])[0]==200
                host.wait(timeout=10);report['passed']=True
                return
        configure()
        phone='http://127.0.0.1:'+str(ready['mobilePort'])
        before_phone=len([e for e in evidence() if e['kind']=='send'])
        status,value=helpers.api(phone,'/api/reply?k='+ready['token'],{'sessionId':target_id,'text':'independent phone input','queue':False},ready['token'])
        assert status==200 and value['ok'] is True,(status,value)
        assert len([e for e in evidence() if e['kind']=='send'])==before_phone+1
        report['checks']['phoneUsesSameIndependentTargetRoute']=True
        status,value=helpers.api(phone,'/api/reply?k='+ready['token'],{'sessionId':draft_id+'-preserve','text':'fresh phone draft despite sidebar activity','queue':False},ready['token'])
        assert status==200 and value['ok'] is True and not value.get('queued'),(status,value)
        assert len([e for e in evidence() if e['kind']=='send'])==before_phone+2
        report['checks']['freshPhoneDraftIgnoresOtherSidebarStops']=True
        status,value=helpers.api(origin,'/shutdown',{},ready['token']);assert status==200
        host.wait(timeout=10);report['passed']=True
    finally:
        for link in reversed(links):
            link.close()
        for child in reversed(children):
            if child.poll() is None:
                child.terminate()
                try:child.wait(timeout=10)
                except subprocess.TimeoutExpired:child.kill();child.wait()
        for log in logs:log.close()
        (root/'result.json').write_text(json.dumps(report,indent=2),encoding='utf-8')
        print(json.dumps({'output':str(root),**report}))


if __name__=='__main__':main()
