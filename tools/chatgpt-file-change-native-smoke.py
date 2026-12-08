"""Zero-model file approvals and durable mirror supplement through a private host."""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import shutil
import sys
import time
import traceback
import urllib.request
import uuid


def load(name,filename):
    spec=importlib.util.spec_from_file_location(name,Path(__file__).with_name(filename))
    module=importlib.util.module_from_spec(spec);spec.loader.exec_module(module);return module


FILE_EXTENSION=r'''
// This file is the test driver's control plane, not native conversation input.
// A new SDK process must not replay commands acknowledged by its predecessor.
let fileTurn=null,fileChanges=[],lastFileControl=(()=>{try{return JSON.parse(fs.readFileSync(path.join(cwd,"fixture-control.json"),"utf8")).nonce||""}catch{return ""}})();
const fileItem="file-main";
function fileEvent(method,status,changes,scope={}){
  event(method,{turnId:fileTurn.id,item:{id:fileItem,type:"fileChange",status,changes},...scope});
}
function beginFile(turn){
  fileTurn=turn;fileChanges=config.changes||[{path:"fixture.txt",kind:{type:"update",move_path:null},diff:"@@ -1 +1 @@\n-INITIAL\n+V1_MARKER"}];
  if(config.initial!=="missing")fileEvent("item/started","inProgress",fileChanges);
  pending={id:701,turn};emit({id:701,method:"item/fileChange/requestApproval",params:{threadId:state.thread,turnId:turn.id,itemId:fileItem,reason:"Fixture approval; no external tool or model"}});
}
if(config.mode==="file-preview")setInterval(()=>{
  const source=path.join(cwd,"fixture-control.json");if(!fs.existsSync(source))return;
  try{
    const c=JSON.parse(fs.readFileSync(source,"utf8"));if(!c.nonce||c.nonce===lastFileControl)return;lastFileControl=c.nonce;
    if(c.op==="patch"){
      const scope=c.scope||{};event("item/fileChange/patchUpdated",{turnId:fileTurn.id,itemId:fileItem,changes:c.changes,...scope});
      if((!scope.threadId||scope.threadId===state.thread)&&(!scope.turnId||scope.turnId===fileTurn.id)&&(!scope.itemId||scope.itemId===fileItem))fileChanges=c.changes;
    }else if(c.op==="complete"){
      const status=c.status||"completed";fileEvent("item/completed",status,fileChanges);
      if(status==="completed"&&typeof config.finalContent==="string")fs.writeFileSync(path.join(cwd,"fixture.txt"),config.finalContent);
      finish(fileTurn);
    }else if(c.op==="started")fileEvent("item/started","inProgress",c.changes,c.scope||{});
    log({event:"file-control",nonce:c.nonce,op:c.op});
  }catch(e){log({event:"file-fixture-error",error:String(e.stack||e)});}
},25);
'''


def sdk(base):
    old='function mcpWait(turn){';assert base.count(old)==1;base=base.replace(old,FILE_EXTENSION+'\n'+old)
    old='if(pending&&r.id===pending.id)finish(pending.turn)';assert base.count(old)==1
    base=base.replace(old,'if(pending&&r.id===pending.id){if(config.mode==="file-preview")pending=null;else finish(pending.turn)}')
    old='}else if(config.mode==="approval"){';assert base.count(old)==1
    return base.replace(old,'}else if(config.mode==="file-preview"){beginFile(turn);}else if(config.mode==="approval"){')


def run(args):
    h=load('file_host_helpers','chatgpt-dual-transport-live-check.py');fault=load('file_sdk_helpers','chatgpt-dual-transport-fault-smoke.py')
    h.stripped_environment();binary=Path(args.binary).resolve();assert binary.is_file()
    os.environ['LINGER_TEST_NATIVE_EXECUTABLE']=str(Path(args.node or shutil.which('node')).resolve())
    out=Path(args.output).resolve()/('run-'+uuid.uuid4().hex[:10]);out.mkdir(parents=True)
    report={'passed':False,'checks':[],'modelTurnsStarted':0,'productionConnections':0};host=None;stream=None;active_session=None
    def passed(name,**details):report['checks'].append({'name':name,'passed':True,**details});print('PASS: '+name,flush=True)
    def fixture(name,**config):
        cwd=out/name;cwd.mkdir();(cwd/'app-server').write_text(sdk(fault.FAKE_SDK),encoding='utf-8')
        (cwd/'case.json').write_text(json.dumps({'mode':'file-preview',**config}),encoding='utf-8');(cwd/'fixture.txt').write_text('INITIAL\n',encoding='utf-8')
        session=host.call('create',cwd=str(cwd),transport='silent')['sessionId']
        assert host.call('send',sessionId=session,text='file-specimen-'+name,deliveryId='file-specimen-'+name) is True
        return cwd,session
    def state(session):return host.state(session)
    def card(session):return state(session).get('composerLive',{}).get(session,{}).get('pendingDecision')
    def wait_card(session,check=lambda c:True):return h.wait_until(lambda:(lambda c:c if c and check(c) else False)(card(session)),timeout=15,label='file approval card')
    def control(cwd,**body):
        nonce=uuid.uuid4().hex;temporary=cwd/'fixture-control.tmp';temporary.write_text(json.dumps({'nonce':nonce,**body}),encoding='utf-8');os.replace(temporary,cwd/'fixture-control.json')
        h.wait_until(lambda:any(row.get('nonce')==nonce for row in fault.logs(cwd,'file-control')),timeout=10,label='file SDK control')
    def decision(session,shown,action):return h.api(host.origin,'/chatgpt',{'op':'decision','sessionId':session,'bubbleId':shown['bubbleId'],'kind':'file_change','action':action},host.control['token'])
    def archive(session,**body):return host.mobile('/api/mirror/archive',{'composerId':session,**body})
    def native(session):
        status,value=archive(session,kind='native',since=0);assert status==200,(status,value);return value
    def step(session,turn,item='file-main',predicate=lambda row:True):
        return h.wait_until(lambda:next((row for row in native(session).get('steps',[]) if row.get('facet',{}).get('sourceTurnId')==turn and row.get('facet',{}).get('sourceItemId')==item and predicate(row)),False),timeout=15,label='exact scoped native file step')
    def submit_file(session,shown,action):
        status,value=decision(session,shown,action);assert status==200,(status,value)
    def terminal(session):h.wait_until(lambda:state(session)['activeSession'].get('chatgptNativeReceipt',{}).get('status')=='completed',timeout=15,label='file native turn terminal')
    def preview_checks(session,row,marker):
        common={'bubbleId':row['bubbleId'],'revision':row['revision']}
        status,body=archive(session,kind='body',offset=0,**common);assert status==200 and marker in body['text'],(status,body)
        status,body=archive(session,kind='file',path='fixture.txt',**common);assert status==200 and marker in json.dumps(body),(status,body)
        for request in [{'kind':'file','path':'unrelated.txt',**common},{'kind':'file','path':'fixture.txt',**common,'revision':'stale'},{'kind':'body','offset':0,**common,'revision':'stale'},{'kind':'preview','path':'unrelated.txt','bubbleId':row['bubbleId']}]:
            status,value=archive(session,**request);assert status==400,(status,value)
        return common
    try:
        host=h.Host(binary,out/'profile',out/'host.log')
        cwd,session=fixture('scoped-patch',finalContent='V2_MARKER\n');active_session=session
        original=wait_card(session,lambda c:c.get('previewComplete') is True)
        assert original['allowAccept'] is True and 'V1_MARKER' in original['command'];turn=original['turnId'];thread=original['threadId']
        assert original['itemId']=='file-main'
        for scope in [{'threadId':'unrelated-thread'},{'turnId':'unrelated-turn'}]:
            control(cwd,op='patch',changes=[{'path':'leak.txt','kind':{'type':'add'},'diff':'UNRELATED_SCOPE_LEAK'}],scope=scope)
        control(cwd,op='patch',changes=[{'path':'other.txt','kind':{'type':'add'},'diff':'OTHER_ITEM_ONLY'}],scope={'itemId':'other-item'})
        step(session,turn,'other-item');assert card(session)['bubbleId']==original['bubbleId'],'a different key cannot replace the pending preview'
        assert not any(row['facet'].get('sourceThreadId')=='unrelated-thread' or row['facet'].get('sourceTurnId')=='unrelated-turn' for row in native(session)['steps'])
        passed('file cache and approval use exact thread/turn/item keys')
        patch=[{'path':'fixture.txt','kind':{'type':'update','move_path':None},'diff':'@@ -1 +1 @@\n-INITIAL\n+V2_MARKER'}]
        control(cwd,op='patch',changes=patch);updated=wait_card(session,lambda c:c.get('previewRevision')!=original['previewRevision'])
        assert 'V2_MARKER' in updated['command'] and updated['changes']==patch
        for action in ['accept','reject']:
            status,value=decision(session,original,action);assert status==409,(status,value)
        assert not fault.logs(cwd,'decision-response')
        row=step(session,turn);old_revision=row['revision'];preview_checks(session,row,'V2_MARKER')
        submit_file(session,updated,'accept');h.wait_until(lambda:fault.logs(cwd,'decision-response'),timeout=10,label='one native file acceptance')
        assert len(fault.logs(cwd,'decision-response'))==1 and fault.logs(cwd,'decision-response')[0]['result']['decision']=='accept'
        assert step(session,turn)['status']=='loading','acceptance cannot claim an applied file change'
        assert (cwd/'fixture.txt').read_text(encoding='utf-8')=='INITIAL\n'
        passed('patchUpdated invalidates old approval and acceptance preserves in-progress status')
        control(cwd,op='complete');terminal(session);row=step(session,turn,predicate=lambda r:r.get('status')=='completed');request=preview_checks(session,row,'V2_MARKER')
        status,value=archive(session,kind='file',path='fixture.txt',bubbleId=row['bubbleId'],revision=old_revision);assert status==400,(status,value)
        status,value=archive(session,kind='preview',path='fixture.txt',bubbleId=row['bubbleId'])
        if status==400 and '文件预览缓存尚未就绪' in value.get('error',''):
            report['checks'].append({'name':'bound full-file artifact preview','passed':None,'status':'harness-blocked','reason':value['error']})
            print('BLOCKED: full-file artifact preview: private harness artifact cache is uninitialized',flush=True)
        else:
            assert status==200,(status,value);passed('bound full-file artifact preview')
        public=state(session);assert 'chatgptNativeFileChanges' not in json.dumps(public),'public phone frames cannot leak the private archive'
        persisted=json.loads((host.profile/'sessions.json').read_text(encoding='utf-8'));stored=next(r for r in persisted['sessions'] if r['id']==session)
        assert stored.get('chatgptNativeFileChanges')
        passed('only completed SDK event settles status; bound body/file preview and public projection remain isolated')
        previous=host.control['token'];host.close();host=None
        host=h.Host(binary,out/'profile',out/'host-restart.log',previous)
        restored=step(session,turn,predicate=lambda r:r.get('status')=='completed');assert restored['revision']==row['revision'];preview_checks(session,restored,'V2_MARKER')
        assert host.call('send',sessionId=session,text='next-file-turn',deliveryId='next-file-turn') is True
        second=wait_card(session,lambda c:c['turnId']!=turn);submit_file(session,second,'reject');control(cwd,op='complete',status='declined');terminal(session)
        cancelled=step(session,second['turnId'],predicate=lambda r:r.get('status')=='cancelled');assert cancelled['facet']['sourceThreadId']==thread
        assert len([r for r in native(session)['steps'] if r.get('facet',{}).get('sourceItemId')=='file-main'])==2
        assert step(session,turn)['status']=='completed';assert len(fault.logs(cwd,'turn/start'))==2
        passed('Store restart and next native turn preserve scoped history without duplicate file rows')
        missing_cwd,missing_session=fixture('missing-preview',initial='missing');active_session=missing_session
        missing=wait_card(missing_session);assert missing['previewComplete'] is False and missing['allowAccept'] is False
        status,value=decision(missing_session,missing,'accept');assert status==409,(status,value)
        assert not fault.logs(missing_cwd,'decision-response');submit_file(missing_session,missing,'reject')
        assert h.wait_until(lambda:fault.logs(missing_cwd,'decision-response'),timeout=10,label='reject missing preview')[0]['result']['decision']=='decline'
        control(missing_cwd,op='complete',status='declined');terminal(missing_session)
        passed('missing file details reject approval but retain native rejection')
        if not args.update_only:
            for kind,raw in [('add','RAW_ADD_MARKER\n\n  whitespace  \n'),('delete','RAW_DELETE_MARKER\n\n  whitespace  '),('add',''),('delete',' \n\t')]:
                name='raw-'+kind+'-'+uuid.uuid4().hex[:5];changes=[{'path':'fixture.txt','kind':{'type':kind},'diff':raw}]
                rcwd,rsid=fixture(name,changes=changes);active_session=rsid;shown=wait_card(rsid)
                assert shown['previewComplete'] is True and shown['allowAccept'] is True and shown['changes']==changes
                raw_step=step(rsid,shown['turnId']);status,body=archive(rsid,kind='file',bubbleId=raw_step['bubbleId'],path='fixture.txt',revision=raw_step['revision'])
                assert status==200 and body['partial'] is False,(status,body)
                assert [line['s'] for line in body['lines']]==raw.splitlines(),body
                assert all(line['t']==('+' if kind=='add' else '-') for line in body['lines'])
                submit_file(rsid,shown,'reject');control(rcwd,op='complete',status='declined');terminal(rsid)
            passed('raw add/delete empty/whitespace file content is complete and keeps real line semantics')
        report['corePassed']=True
        report['passed']=not any(check.get('status')=='harness-blocked' for check in report['checks'])
    except Exception as error:
        report['error']=type(error).__name__+':'+str(error);report['traceback']=traceback.format_exc();raise
    finally:
        if stream:stream.close()
        if host:
            if active_session:
                try:report['lastState']=h.redact(host.state(active_session))
                except Exception:pass
            host.close();report['hostExited']=host.process.poll() is not None
        (out/'result.json').write_text(json.dumps(h.redact(report),ensure_ascii=False,indent=2),encoding='utf-8')
        print(json.dumps({'passed':report['passed'],'corePassed':report.get('corePassed',False),'checks':len(report['checks']),'output':str(out)}),flush=True)
    return 0 if report['passed'] else 2


if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__);parser.add_argument('--binary',required=True);parser.add_argument('--node');parser.add_argument('--update-only',action='store_true')
    parser.add_argument('--output',default='.linger-recon/dual-transport-implementation/file-change-native-tests')
    try:sys.exit(run(parser.parse_args()))
    except Exception as error:
        print(type(error).__name__+': '+str(error),file=sys.stderr);sys.exit(1)
