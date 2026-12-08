const fs=require('node:fs'),vm=require('node:vm'),assert=require('node:assert/strict'),crypto=require('node:crypto').webcrypto;
const source=fs.readFileSync('src-tauri/src/platforms/desktop_decisions_ui.js','utf8');
function fixture(engine){
  const id='aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee';let text='Run echo fixture?\nAllow once\nReject',clicks=[],active=id;
  const root={get innerText(){return text},querySelectorAll:()=>buttons};
  const button=(name,index)=>({disabled:false,innerText:name,getAttribute:key=>key==='aria-label'?name:'',
    closest:selector=>selector.includes('inert')?null:root,getBoundingClientRect:()=>({width:30,height:30}),
    __reactFiberFixture:{memoizedProps:engine==='antigravity'?{sourceTrajectoryStepInfo:{cascadeId:'cascade',trajectoryId:'trajectory',stepIndex:0},step:{commandLine:'echo fixture'}}:{requestId:'native-request',threadId:id}},click:()=>clicks.push(index)});
  const buttons=[button('Allow once',0),button('Reject',1)];
  const row={getAttribute:key=>key==='data-agent-id'?active:key==='aria-selected'?'true':'',closest:()=>null,getBoundingClientRect:()=>({width:30,height:30})};
  const location={get pathname(){return '/c/'+active}};
  const context={crypto,TextEncoder,Uint8Array,location,document:{querySelectorAll:selector=>selector==='button'?buttons:[row]}};
  const run=vm.runInNewContext(source,context);
  return {run:args=>run({engine,...args}),id,buttons,clicks,change:()=>{text='Run DIFFERENT command?\nAllow once\nReject'},switch:()=>{active='other'}};
}
(async()=>{
  for(const engine of ['antigravity','grok-bot']){
    const f=fixture(engine),snapshot=await f.run({});assert.ok(snapshot.decision);assert.equal(snapshot.threadId,f.id);
    assert.equal(snapshot.decisions.length,1);assert.equal(snapshot.decisions[0].bubbleId,snapshot.decision.bubbleId);
    const args={op:'resolve',threadId:f.id,bubbleId:snapshot.decision.bubbleId,kind:'ask_question',action:'accept'};
    await assert.rejects(f.run({...args,expectedOwner:'old-window'}),/换代/);assert.equal(f.clicks.length,0);
    await assert.rejects(f.run(args),/请选择/);assert.equal(f.clicks.length,0);
    await f.run({...args,answers:[{questionId:'permission',selectedOptionIds:['0']}]});assert.equal(f.clicks.join(','),'0');
    await f.run({...args,action:'reject'});assert.equal(f.clicks.join(','),'0,1');
    f.change();await assert.rejects(f.run(args),/过期/);assert.equal(f.clicks.length,2);
    f.switch();await assert.rejects(f.run(args),/未激活/);
    const hidden=fixture(engine);hidden.buttons[0].disabled=true;assert.equal((await hidden.run({})).decision,null);
    const noIdentity=fixture(engine);delete noIdentity.buttons[0].__reactFiberFixture;
    assert.equal((await noIdentity.run({})).decision,null,'Unidentified global buttons never qualify');
    const mixed=fixture(engine);mixed.buttons[1].__reactFiberFixture={memoizedProps:{requestId:'other-request',threadId:mixed.id}};
    assert.equal((await mixed.run({})).decision,null,'A broad container may not combine controls from different requests');
  }
  console.log('Antigravity + Grok Bot desktop approvals passed: identity, exact thread, approve/reject, changed content, disabled and unidentified controls.');
})().catch(error=>{console.error(error);process.exitCode=1});
