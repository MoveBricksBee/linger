"""Zero-model, two-step workflow continuation through one real private MCP wait."""
import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import sys
import traceback
import uuid


def load(name,filename):
    spec=importlib.util.spec_from_file_location(name,Path(__file__).with_name(filename))
    module=importlib.util.module_from_spec(spec);spec.loader.exec_module(module)
    return module


def workflow_sdk(base):
    changes=[
        ('case "thread/start":case "thread/resume":reply(r,threadResult());break;',
         '''case "model/list":
        reply(r,{data:[{id:"fixture-model",displayName:"Fixture model",
          supportedReasoningEfforts:[{reasoningEffort:"low"},{reasoningEffort:"high"}],
          defaultReasoningEffort:"low",serviceTiers:[{id:"priority",name:"Fast",speedMultiplier:1.5}]}],nextCursor:null});break;
      case "thread/start":case "thread/resume":reply(r,threadResult());break;'''),
        ('log({event:"turn/start",turnId:turn.id,', 'log({event:"turn/start",settings:state.options,turnId:turn.id,'),
        ('case "thread/settings/update":reply(r,{});event("thread/settings/updated",{threadSettings:{model:p.model||"fixture-model",effort:p.effort||"low",serviceTier:p.serviceTier||null}});break;',
         '''case "thread/settings/update":
        state.options={model:p.model||"fixture-model",effort:p.effort||"low",serviceTier:p.serviceTier||null};save();
        log({event:"workflow-model-settings",...state.options});
        reply(r,{});event("thread/settings/updated",{threadSettings:state.options});break;'''),
        ('function mcpWait(turn){',r'''function workflowResult(text,summary){
  const dispatch=/^Dispatch: (.+)$/m.exec(text)?.[1];
  if(!dispatch)throw Error("fixture_prompt_dispatch_missing");
  return summary+"\n```linger-workflow-result\n"+JSON.stringify({version:1,dispatchId:dispatch,status:"completed",summary,review:null})+"\n```";
}
function mcpWait(turn){'''),
        ('const text="fixture-answer:"+turn.text;', 'const text=config.mode==="workflow"?workflowResult(turn.text,"FIXTURE_WORKFLOW_TWO"):"fixture-answer:"+turn.text;'),
        ('if(config.mode==="hold"&&state.turns.length===1){', 'if(config.mode==="workflow"){mcpWait(turn);}else if(config.mode==="hold"&&state.turns.length===1){'),
        ('message:"fixture-mcp-wait:"+turn.text', 'message:config.mode==="workflow"?workflowResult(turn.text,"FIXTURE_WORKFLOW_ONE"):"fixture-mcp-wait:"+turn.text'),
        ('isError:r.result?.isError});finish(turn);', '''isError:r.result?.isError});
        if(config.mode==="workflow"){
          turn.text=r.result?.structuredContent?.text||r.result?.content?.[0]?.text||"";
          event("item/completed",{turnId:turn.id,item:{type:"mcpToolCall",id:"fixture-workflow-wait",server:"linger",tool:"wait_for_user_input"}});
        }
        finish(turn);'''),
    ]
    for old,new in changes:
        assert base.count(old)==1,'fixture extension anchor changed: '+old
        base=base.replace(old,new)
    return base


def run(args):
    helper=load('workflow_host_helpers','chatgpt-dual-transport-live-check.py')
    faults=load('workflow_fault_fixture','chatgpt-dual-transport-fault-smoke.py')
    removed=helper.stripped_environment()
    binary=Path(args.binary).resolve();assert binary.is_file()
    node=Path(args.node or shutil.which('node') or '').resolve();assert node.is_file()
    os.environ['LINGER_TEST_NATIVE_EXECUTABLE']=str(node)
    output=Path(args.output).resolve()/('run-'+uuid.uuid4().hex[:10]);output.mkdir(parents=True)
    cwd=output/'workspace';cwd.mkdir()
    (cwd/'app-server').write_text(workflow_sdk(faults.FAKE_SDK),encoding='utf-8')
    (cwd/'case.json').write_text(json.dumps({'mode':'workflow'}),encoding='utf-8')
    report={'passed':False,'modelTurnsStarted':0,'productionConnections':0,
        'binarySha256':hashlib.sha256(binary.read_bytes()).hexdigest(),'removedCallerEnvironmentNames':removed}
    host=None;session=None;run_id=None
    try:
        if args.model_options:
            # The normal read-only catalog launches the executable in this local
            # install layout. Both catalog and turn RPCs stay inside the fixture.
            install=output/'fixture-install'
            (install/'resources').mkdir(parents=True)
            desktop=install/'ChatGPT.exe'
            desktop.touch()
            shutil.copyfile(node,install/'resources/codex.exe')
            os.environ['LINGER_CHATGPT_EXE']=str(desktop)
            previous_cwd=Path.cwd()
            try:
                os.chdir(cwd)
                host=helper.Host(binary,output/'profile',output/'host.log')
            finally:
                os.chdir(previous_cwd)
        else:
            host=helper.Host(binary,output/'profile',output/'host.log')
        session=host.call('create',cwd=str(cwd),transport='silent')['sessionId']
        target={'engine':'chatgpt','transport':'silent','sessionId':session}
        if args.model_options:
            status,catalog=helper.api(host.origin,'/workflows',{
                'action':'models','engine':'chatgpt','transport':'silent','sessionId':session},host.control['token'])
            assert status==200,(status,catalog)
            model=catalog['models'][0]
            assert model['id']=='fixture-model' and any(row['id']=='high' for row in model['efforts'])
            assert any(row['value']=='priority' for row in model['params'][0]['values'])
            target.update(model='fixture-model',effort='high',modelParams=[{'id':'serviceTier','value':'priority'}])
        definition={'schemaVersion':1,'id':'fixture-private-mcp-workflow','revision':0,
            'name':'Single native turn two-step MCP fixture','workspace':str(cwd),
            'runtimeFiles':[],'verificationCommands':[],
            'limits':{'maxReworks':0,'stepTimeoutMs':40000,'runTimeoutMs':80000},
            'steps':[
                {'id':'one','name':'First text','role':'text','target':target,'instruction':'Return FIXTURE_WORKFLOW_ONE.','inputs':[],'confirmAfter':False},
                {'id':'two','name':'Second text','role':'text','target':target,'instruction':'Use prior result and return FIXTURE_WORKFLOW_TWO.','inputs':['one'],'confirmAfter':False},
            ]}
        requirement='请验证工作流的会话显示'
        status,value=helper.api(host.origin,'/workflows',{'action':'start','definition':definition,'requirement':requirement},host.control['token'])
        assert status==200,(status,value)
        run_id=value['id'];report['runId']=run_id
        def terminal():
            status,value=helper.api(host.origin,'/workflows',{'action':'get','runId':run_id},host.control['token'])
            assert status==200,(status,value)
            state=value['run'];report['lastRun']=helper.redact(value)
            return state if state['status'] in ('succeeded','failed','stopped','needs_reconcile','needs_input','paused') else False
        final=helper.wait_until(terminal,timeout=45,label='two-step private MCP workflow completion')
        assert final['status']=='succeeded',final
        turns=faults.logs(cwd,'turn/start');replies=faults.logs(cwd,'private-mcp-reply')
        assert len(turns)==1,'two logical steps must share exactly one native turn'
        assert len(replies)==1,'only the second step should resolve the first step MCP wait'
        if args.model_options:
            expected={'model':'fixture-model','effort':'high','serviceTier':'priority'}
            assert turns[0]['settings']==expected,turns[0]
            settings=faults.logs(cwd,'workflow-model-settings')
            assert len(settings)==1,settings
            assert not any(row['method']=='turn/interrupt' for row in faults.logs(cwd,'request'))
            report['appliedModelOptions']=expected
        assert 'Second text' in replies[0]['text'] and 'FIXTURE_WORKFLOW_ONE' in replies[0]['text'],replies
        state=host.state(session);report['session']=helper.redact(state['activeSession'])
        users=[m for m in state['activeSession']['messages'] if m['role']=='user']
        dispatches=[m.get('workflowDispatchId') for m in users if m.get('workflowDispatchId')]
        assert len(dispatches)==2 and len(set(dispatches))==2,'both deliveries must preserve their distinct workflow outgoing stamps'
        expected_questions=[f"{step['name']}\n{step['instruction']}" for step in definition['steps']]
        assert [m['body'] for m in users]==expected_questions,users
        assert [m.get('workflowQuestion') for m in users]==expected_questions,users
        assert all(m.get('workflowRequirement')==requirement for m in users),users
        assert state['activeSession']['title']==requirement,state['activeSession']['title']
        entry=next(row for row in state['sessions'] if row['id']==session)
        assert entry['title']==requirement,entry
        answers=[m['body'] for m in state['activeSession']['messages'] if m['role']=='assistant']
        assert answers==['FIXTURE_WORKFLOW_ONE','FIXTURE_WORKFLOW_TWO'],answers
        if 'lastMessage' in entry:
            assert entry['lastMessage']['body']==answers[-1],entry
        artifacts=final.get('artifacts',[])
        assert any('FIXTURE_WORKFLOW_ONE' in a.get('body','') for a in artifacts)
        assert any('FIXTURE_WORKFLOW_TWO' in a.get('body','') for a in artifacts)
        assert all('```linger-workflow-result' in a['body'] for a in artifacts)
        assert not state.get('composerLive',{}).get(session,{}).get('generating')
        report.update(passed=True,nativeTurnSubmissions=1,realPrivateMcpReplies=1,workflowDispatchCount=2)
        print('PASS: two Text steps use one native turn and a real private MCP continuation',flush=True)
    except Exception as error:
        report['error']=type(error).__name__+':'+str(error)
        report['traceback']=traceback.format_exc()
        raise
    finally:
        if host:
            if session:
                try:report['lastState']=helper.redact(host.state(session))
                except Exception:pass
            host.close();report['hostExited']=host.process.poll() is not None
        (output/'result.json').write_text(json.dumps(report,ensure_ascii=False,indent=2),encoding='utf-8')
        print(json.dumps({'passed':report['passed'],'output':str(output)}),flush=True)


if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary',required=True);parser.add_argument('--node')
    parser.add_argument('--model-options',action='store_true')
    parser.add_argument('--output',default='.linger-recon/dual-transport-implementation/workflow-mcp-tests')
    try:run(parser.parse_args())
    except Exception as error:
        print(type(error).__name__+': '+str(error),file=sys.stderr);sys.exit(1)
