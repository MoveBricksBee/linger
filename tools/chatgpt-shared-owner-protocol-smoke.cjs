// Pure protocol regression. No production IPC, renderer, credentials or model.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path'),vm=require('node:vm');
const source=fs.readFileSync(path.join(__dirname,'../src-tauri/src/platforms/chatgpt_native/shared_owner.cjs'),'utf8');
const sandbox={require(name){return name==='node:readline'?{createInterface(){return{on(){return this;}}}}:require(name);},
  process:{argv:['node','fixture'],platform:process.platform,env:{},stdin:{},stdout:{write(){throw Error('Unexpected protocol output');}}},
  Buffer,setTimeout,clearTimeout,setInterval,clearInterval,performance};
vm.runInNewContext(source+'\nglobalThis.fixture={normalizedInput,ownerTurn,currentTurn,openSocket,setSnapshot(value){snapshot=value;}};',sandbox);
const api=sandbox.fixture,plain=value=>JSON.parse(JSON.stringify(value));
const elements=[{byteRange:{start:0,end:3},placeholder:'tag'}];
const input=[{type:'text',text:'plain'},{type:'text',text:'tag',text_elements:elements},{type:'image',url:'data:image/png;base64,fixture'}];
const normalized=api.normalizedInput(input);
assert.deepEqual(plain(normalized[0]),{type:'text',text:'plain',text_elements:[]});
assert.equal(input[0].text_elements,undefined,'caller input stays unchanged');
assert.equal(normalized[1],input[1],'existing annotations are preserved');
assert.equal(normalized[2],input[2],'images keep their representation');
assert.deepEqual(plain(api.normalizedInput([{type:'text',text:'null',text_elements:null}]))[0].text_elements,[]);
for(const input of [null,{},[null],[{type:'text',text:3}],[{type:'text',text:'x',text_elements:{}}],[{type:'text',text:'x',text_elements:[null]}]]){
  assert.throws(()=>api.normalizedInput(input),error=>error.notSent===true,'invalid optimistic input must be rejected before any send');
}
const turn={turnId:'exact-turn',status:'inProgress',params:{clientUserMessageId:'exact-client'},items:[
  {type:'userMessage',id:'user',clientId:'exact-client',content:[{type:'text',text:'private'}]},
  {type:'reasoning',id:'reasoning',rawContent:['private']},
  {type:'commandExecution',id:'command',aggregatedOutput:'private'},
  {type:'agentMessage',id:'answer',phase:'final_answer',text:'FINAL'},
  {type:'mcpToolCall',id:'foreign',server:'other',tool:'query',result:'private'},
  {type:'mcpToolCall',id:'wait',server:'linger',tool:'wait_for_user_input',arguments:{sessionId:'exact-session',message:'WAIT ANSWER'},status:'inProgress'},
  {type:'fileChange',id:'change',status:'completed',changes:[]}
]};
api.setSnapshot({turns:[],turnHistory:{history:{entitiesByKey:{canonical:turn}}}});
assert.equal(api.currentTurn(),'exact-turn','canonical history can carry the live turn');
let observed=plain(api.ownerTurn({turnId:'exact-turn'}));
assert.equal(observed.status,'inProgress');
assert.deepEqual(observed.items.map(i=>i.id),['user','answer','wait','change']);
assert.equal(observed.items[0].content,undefined,'only identity crosses the user boundary');
assert.equal(api.ownerTurn({turnId:'foreign-turn'}),null,'another turn never supplies status');
assert.equal(api.ownerTurn({clientUserMessageId:'foreign-client'}),null);
assert.equal(api.ownerTurn({clientUserMessageId:'exact-client'}).id,'exact-turn');
assert.equal(api.ownerTurn({turnId:'exact-turn',clientUserMessageId:'foreign-client'}),null,'a known turn id cannot replace the exact delivery client identity');
api.setSnapshot({turns:[turn,{turnId:'another-active-turn',status:'inProgress',items:[]}]});
assert.equal(api.currentTurn(),null,'ambiguous active turns cannot identify a stop target or confirm that another one stopped');
api.setSnapshot({turns:[{...turn,turnId:undefined,id:'exact-turn',status:'completed'}],turnHistory:{history:{entitiesByKey:{canonical:turn}}}});
assert.equal(api.currentTurn(),null,'live turn updates take priority over old canonical entries');
assert.equal(api.ownerTurn({turnId:'exact-turn'}).status,'completed');
for(const platform of ['win32','darwin','linux'])for(const custom of [false,true]){
 const env=custom?{CODEX_HOME:platform==='win32'?'C:\\Codex home':'/Users/海鸥/Codex home'}:{};
 const expected=platform==='win32'?String.raw`\\.\pipe\codex-ipc`:(custom?'/Users/海鸥/Codex home':'/Users/repair user/.codex')+'/ipc/ipc.sock';
 const matrix={...sandbox,require(name){if(name==='node:os')return{homedir:()=>'/Users/repair user'};if(name==='node:path')return platform==='win32'?path.win32:path.posix;return sandbox.require(name);},process:{...sandbox.process,platform,env}};
 vm.runInNewContext(source+'\nglobalThis.fixture={endpoint,normalizedInput};',matrix);
 assert.equal(matrix.fixture.endpoint,expected,'platform IPC identity must follow the current user/profile');
 assert.deepEqual(plain(matrix.fixture.normalizedInput([{type:'text',text:'跨端输入'}])),[{type:'text',text:'跨端输入',text_elements:[]}]);
}
console.log('PASS: text annotations, invalid-input rejection, canonical history, exact identities, status updates, private-field filtering; Windows/macOS/Linux IPC matrix (zero connections)');

(async()=>{
 const {EventEmitter}=require('node:events');
 function transport(){const s=new EventEmitter();s.destroy=()=>{s.destroyed=true;};return s;}
 const ready=transport(),connected=api.openSocket('isolated-endpoint',100,()=>ready);queueMicrotask(()=>ready.emit('connect'));assert.equal(await connected,ready);assert.equal(ready.listenerCount('error'),0);
 const stalled=transport();await assert.rejects(api.openSocket('isolated-endpoint',15,()=>stalled),error=>error.notSent===true&&error.message.includes('native_connect_timeout'));assert.equal(stalled.destroyed,true);
 const broken=transport(),failed=api.openSocket('isolated-endpoint',100,()=>broken);queueMicrotask(()=>broken.emit('error',Error('fixture refused')));await assert.rejects(failed,error=>error.notSent===true);assert.equal(broken.destroyed,true);
 const context={...sandbox};
 vm.runInNewContext(source+`
 globalThis.decisionFixture={calls:[],events:[],reject:false,
   setup(){thread='fixture-thread';owner='fixture-owner';snapshot={};seen.clear();seen.set(JSON.stringify('r'),{id:'r',method:'item/tool/requestUserInput',params:{threadId:thread,turnId:'t'}});
     freshSnapshot=async()=>snapshot;
     request=async(method,params)=>{globalThis.decisionFixture.calls.push({method,params});if(globalThis.decisionFixture.reject)throw Error('native refused');return {result:{ok:true}};};},
   publish(params){process.stdout.write=line=>globalThis.decisionFixture.events.push(JSON.parse(line));onSnapshot({sourceClientId:owner,params:{conversationId:thread,hostId:'local',change:{type:'snapshot',conversationState:{id:thread,hostId:'local',modelProvider:'openai',turns:[{turnId:'t',status:'inProgress'}],requests:[{id:'r',method:'item/tool/requestUserInput',params:JSON.parse(JSON.stringify(params))}]}}}});},
   control(method,params){return control(method,JSON.parse(JSON.stringify(params)));},changeOwner(){owner='different-native-owner';},clear(){seen.clear();}};`,context);
 const f=context.decisionFixture;f.setup();
 const args={threadId:'fixture-thread',requestId:'r',requestMethod:'item/tool/requestUserInput',requestParams:{threadId:'fixture-thread',turnId:'t'},response:{answers:{q:{answers:['Alpha']}}}};
 f.reject=true;await assert.rejects(()=>f.control('linger/answerDecision',args),/native refused/);
 f.reject=false;const ack=await f.control('linger/answerDecision',args);assert.equal(ack.accepted,true);assert.equal(ack.requestId,'r');
 assert.equal(f.calls.at(-1).method,'thread-follower-submit-user-input');
 const acknowledged=await f.control('linger/decisionStatus',args);assert.equal(acknowledged.state,'accepted');assert.equal(acknowledged.authoritative,true);
 assert.equal(f.calls.at(-1).method,'thread-follower-submit-user-input','Status query does not resend an answer');
 f.changeOwner();assert.equal((await f.control('linger/decisionStatus',args)).state,'pending','An old owner ACK cannot settle the next owner request with identical native IDs');
 const count=f.calls.length;await assert.rejects(()=>f.control('linger/answerDecision',{...args,requestParams:{threadId:'fixture-thread',turnId:'other'}}),/expired or changed/);assert.equal(f.calls.length,count);
 f.clear();await assert.rejects(()=>f.control('linger/answerDecision',args),/expired or changed/);
 f.setup();f.publish({threadId:'fixture-thread',turnId:'t',questions:[{id:'changed',question:'New content'}]});
 const before=f.calls.length;await assert.rejects(()=>f.control('linger/answerDecision',args),/expired or changed/);assert.equal(f.calls.length,before,'Same request ID with revised params must invalidate the old answer');
 assert.ok(f.events.some(event=>event.method==='serverRequest/resolved'),'Old generation is retired before revised request publication');
 console.log('PASS: shared decision ACK waits for native owner; refusal, changed request and resolved request never report success.');
})().catch(error=>{console.error(error);process.exitCode=1});
