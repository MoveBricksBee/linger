// Exercise the embedded native adapter without real approvals or prompts.
const fs = require('node:fs'), vm = require('node:vm'), assert = require('node:assert/strict');
const fixtureWindow={};
const factory = vm.runInNewContext(fs.readFileSync('src-tauri/src/platforms/chatgpt_decisions_ui.js', 'utf8'), { window: fixtureWindow,crypto:require('node:crypto').webcrypto,TextEncoder,URL });
let requests = [], calls = [], turns = [], history;
const manager = {
  getConversation: id => id === 'thread-a' ? { requests, turns, turnHistory: history } : null,
  submitAsyncQuestion: async (thread, replies) => { calls.push(['async',thread,replies]); },
  ...Object.fromEntries(['UserInputResponse','CommandExecutionApprovalDecision','FileChangeApprovalDecision','PermissionsRequestApprovalResponse','McpServerElicitationResponse']
    .map(name => ['replyWith' + name, async (...args) => { calls.push([name, ...args]); requests = requests.filter(r => r.id !== args[1]); }]))
};
const run = args => factory(args, manager);
const request = (method, params = {}, id = 42) => { requests = [{ id, method: 'item/' + method, params: { threadId: 'thread-a', ...params } }]; };
(async () => {
  request('tool/requestUserInput', { questions: [
    { id: 'q1', question: 'Choose', options: [{ label: 'A', description: 'First' }, { label: 'B' }] },
    { id: 'q2', question: 'Details', options: [] }
  ] });
  let state = await run({ threadIds: ['thread-a', 'thread-b'] });
  assert.equal(state.threads[0].decision.bubbleId, '42');
  assert.equal(state.threads[1].decision, null);
  assert.equal(state.threads[1].available,false);
  const unknown=await run({op:'inspect',threadId:'thread-b',requestId:'42'});
  assert.equal(unknown.state,'unknown');assert.equal(unknown.authoritative,false);
  await assert.rejects(run({op:'resolve',threadId:'thread-b',requestId:'42',kind:'ask_question',action:'accept'}),/decision_not_sent/);
  assert.equal(calls.length,0,'Unloaded native thread must never be interpreted as ended or writable');
  assert.equal(state.threads[0].decision.questions[0].options[0].description, 'First');
  const captured=state.threads[0].decision;
  requests[0].params.questions[0].question='Changed question with the same ID';
  await assert.rejects(run({op:'resolve',threadId:'thread-a',requestId:'42',kind:'ask_question',action:'reject',expectedOwner:captured.ownerId,expectedRevision:captured.sourceRevision}),/已改变/);
  await assert.rejects(run({op:'resolve',threadId:'thread-a',requestId:'42',kind:'ask_question',action:'reject',expectedOwner:'retired-owner'}),/已改变/);
  assert.equal(calls.length,0,'A same-ID content change must never invoke a callback');
  const resolve = { op: 'resolve', threadId: 'thread-a', requestId: '42', kind: 'ask_question', action: 'accept' };
  await assert.rejects(run({ ...resolve, answers: [] }), /全部问题/);
  await assert.rejects(run({ ...resolve, answers: [{questionId:'q1', selectedOptionIds:['invalid']}] }), /无效答案/);
  assert.equal(calls.length, 0);
  await run({ ...resolve, answers: [{questionId:'q1', selectedOptionIds:['B']}, {questionId:'q2', text:'custom'}] });
  assert.equal(calls[0][2], 42, 'Native numeric ID preserved');
  assert.equal(JSON.stringify(calls[0][3]), JSON.stringify({answers:{q1:{answers:['B']},q2:{answers:['custom']}}}));
  await assert.rejects(run(resolve), /过期/);
  for (const [method, kind, callback] of [
    ['commandExecution/requestApproval', 'run_terminal', 'CommandExecutionApprovalDecision'],
    ['fileChange/requestApproval', 'file_change', 'FileChangeApprovalDecision'],
    ['permissions/requestApproval', 'permissions', 'PermissionsRequestApprovalResponse']
  ]) for (const action of ['accept', 'reject']) {
    request(method, { command: 'echo test', permissions: { network: { enabled: true } } });
    await assert.rejects(run({...resolve,kind,action,threadId:'thread-b'}), /decision_not_sent/);
    await assert.rejects(run({...resolve,kind:'wrong',action}), /类型/);
    await run({ ...resolve, kind, action });
    assert.equal(calls.at(-1)[0], callback);
    if (kind !== 'permissions') assert.equal(calls.at(-1)[3], action === 'accept' ? 'accept' : 'decline');
    else assert.equal(calls.at(-1)[3].scope, 'turn');
  }
  request('tool/requestUserInput', {questions:[{id:'q',question:'Skip?'}]});
  await run({...resolve,action:'reject'});
  assert.equal(JSON.stringify(calls.at(-1)[3]), '{"answers":{}}');
  requests = [];
  const qid = JSON.stringify(['request_user_input_async','async-item',0]);
  const turn = {turnId:'turn-async',status:'inProgress',items:[{type:'agentMessage',id:'async-item',questions:[{title:'Continue?',options:['Yes','No']}]}]};
  history = {kind:'canonical',history:{entitiesByKey:{entity:turn},islands:[{entries:[{value:'entity'}]}]}};
  state = await run({threadIds:['thread-a']});
  const asyncCard = state.threads[0].decision;
  assert.equal(asyncCard.questions[0].id,qid);assert.equal(asyncCard.blocking,false);
  turn.status='completed';
  assert.equal((await run({threadIds:['thread-a']})).threads[0].decision,null,'Completed reply/history with question options is not a live decision');
  turn.status='inProgress';
  requests=[{id:'native-approval',method:'item/commandExecution/requestApproval',params:{threadId:'thread-a',command:'fixture'}}];
  const silent=await run({threadIds:['thread-a'],asyncOnlyThreadIds:['thread-a']});
  assert.equal(silent.threads[0].decisions.length,1);assert.equal(silent.threads[0].decision.bubbleId,asyncCard.bubbleId);assert.equal(silent.threads[0].decision.chatIndependent,true);
  requests=[];
  await run({...resolve,requestId:asyncCard.bubbleId,answers:[{questionId:qid,selectedOptionIds:['Yes']}]});
  assert.equal(calls.at(-1)[0],'async');assert.equal(calls.at(-1)[2][0].answer,'Yes');
  assert.equal((await run({threadIds:['thread-a']})).threads[0].decision,null,'Accepted async responses stay hidden until native acknowledgement');
  turn.items[0].id = 'already-answered';
  const answeredId = JSON.stringify(['request_user_input_async','already-answered',0]);
  turn.items.push({type:'userMessage',content:[{type:'text',text:'<send_user_message_question_reply>\n'+JSON.stringify([{questionItemId:answeredId,question:'Continue?',answer:'No'}])+'\n</send_user_message_question_reply>'}]});
  assert.equal((await run({threadIds:['thread-a']})).threads[0].decision,null,'Native answers do not reappear');
  request('commandExecution/requestApproval',{availableDecisions:['decline']});
  assert.equal((await run({threadIds:['thread-a']})).threads[0].decision.allowAccept,false);
  await assert.rejects(run({...resolve,kind:'run_terminal'}),/不允许/);
  request('commandExecution/requestApproval', {
    networkApprovalContext: {host:'fixture.example',protocol:'https',port:8443},
    additionalPermissions: {fileSystem:{read:['/fixture']}},
    availableDecisions: ['accept','cancel']
  });
  const network = (await run({threadIds:['thread-a']})).threads[0].decision;
  assert.equal(network.kind, 'network_access');
  assert.match(network.command, /fixture\.example/);
  assert.match(network.command, /8443/);
  assert.match(network.command, /\/fixture/);
  assert.equal(network.allowReject,false);
  const beforeNetwork = calls.length;
  await assert.rejects(run({...resolve,kind:network.kind,action:'reject'}),/不允许/);
  assert.equal(calls.length,beforeNetwork);
  await run({...resolve,kind:network.kind,expectedRevision:network.sourceRevision});
  assert.deepEqual(calls.at(-1),['CommandExecutionApprovalDecision','thread-a',42,'accept']);
  request('commandExecution/requestApproval',{command:'fixture'});
  const ignored = {...manager, replyWithCommandExecutionApprovalDecision: async () => {}};
  await assert.rejects(factory({...resolve,kind:'run_terminal'},ignored),/delivery_unknown/);
  assert.equal((await run({threadIds:['thread-a']})).threads[0].decision.kind,'run_terminal');
  request('fileChange/requestApproval',{turnId:'file-turn',itemId:'file-item'});
  const change={path:'review.md',kind:{type:'update',move_path:'reviewed.md'},diff:'+first'};
  history={islands:[{entries:[{value:'row'}]}],entitiesByKey:{row:{turnId:'file-turn',items:[{id:'file-item',changes:[change]}]}}};
  const file=(await run({threadIds:['thread-a']})).threads[0].decision;
  assert.match(file.command,/\+first/);
  assert.match(file.command,/review\.md → reviewed\.md/);
  change.diff='+updated';
  const oldFile={...resolve,kind:file.kind,expectedRevision:file.sourceRevision};
  assert.equal((await run({...oldFile,op:'inspect'})).state,'changed');
  await assert.rejects(run(oldFile),/已改变/);
  change.diff='x'.repeat(32001);
  assert.equal((await run({threadIds:['thread-a']})).threads[0].decision.allowAccept,false);
  requests[0].completed=true;
  assert.equal((await run({threadIds:['thread-a']})).threads[0].decision,null);
  await assert.rejects(run({...oldFile,action:'reject'}),/过期/);
  history=null;
  request('ignored'); // Native MCP requests use a different method namespace.
  requests=[{id:91,method:'mcpServer/elicitation/request',params:{threadId:'thread-a',mode:'form',message:'Configure',requestedSchema:{type:'object',required:['count','enabled'],properties:{count:{type:'integer',minimum:1,maximum:5},enabled:{type:'boolean'},tags:{type:'array',items:{type:'string',enum:['A','B']}},private:{type:'string',format:'password'}}}}}];
  const form=(await run({threadIds:['thread-a']})).threads[0].decision;
  assert.equal(form.allowAccept,true);assert.equal(form.questions[2].selectionMode,'multiple');assert.equal(form.questions[3].secret,true);
  const formResolve={...resolve,requestId:'91',expectedRevision:form.sourceRevision};
  await assert.rejects(run({...formResolve,answers:[{questionId:'count',text:'10'},{questionId:'enabled',selectedOptionIds:['false']}]}),/数值/);
  await run({...formResolve,answers:[{questionId:'count',text:'3'},{questionId:'enabled',selectedOptionIds:['false']},{questionId:'tags',selectedOptionIds:['"A"','"B"']},{questionId:'private',text:'isolated-secret'}]});
  assert.equal(calls.at(-1)[0],'McpServerElicitationResponse');assert.equal(JSON.stringify(calls.at(-1)[3]),JSON.stringify({action:'accept',content:{count:3,enabled:false,tags:['A','B'],private:'isolated-secret'},_meta:null}));
  requests=[{id:92,method:'mcpServer/elicitation/request',params:{threadId:'thread-a',mode:'url',url:'https://example.invalid',message:'Open original'}}];
  assert.equal((await run({threadIds:['thread-a']})).threads[0].decision.allowAccept,false);
  await assert.rejects(run({...resolve,requestId:'92'}),/不允许/);
  await run({...resolve,requestId:'92',action:'reject'});assert.equal(calls.at(-1)[3].action,'decline');
  console.log('Native decisions passed: choices/free text/skip, async questions and canonical history, command/file/permissions approvals, native restrictions, stale IDs and thread isolation.');
  fixtureWindow.__lingerChatgptDecisionContext=Promise.resolve({manager:{getConversation(){throw Error('disposed manager');}}});
  await assert.rejects(factory({threadIds:['thread-a']}),/disposed/);assert.equal(fixtureWindow.__lingerChatgptDecisionContext,undefined);assert.equal(fixtureWindow.__lingerChatgptDecisionEpoch,undefined,'Retired manager cannot keep its callback generation alive');
  fixtureWindow.__lingerChatgptDecisionContext=Promise.resolve({manager});await factory({threadIds:['thread-a']});
  const here = 'aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee', other = '11111111-2222-3333-4444-555555555555';
  const readIds = [];
  const shared = {getConversation(id) {
    readIds.push(id);
    return {requests:[{id:7,method:'item/commandExecution/requestApproval',params:{threadId:id,command:'fixture'}}]};
  }};
  for (const href of ['app://-/local/' + here, 'app://-/index.html?initialRoute=%2Flocal%2F' + here]) {
    fixtureWindow.location = {href};
    readIds.length = 0;
    const {threads} = await factory({threadIds:[here, other]}, shared);
    assert.deepEqual(readIds, [here], 'a deep-link window only reads its own conversation');
    assert.equal(threads[0].decision.kind, 'run_terminal');
    assert.equal(threads[1].decision, null);
    assert.equal(threads[1].available, true, 'clear any earlier claims on unrelated conversations');
    await assert.rejects(factory({op:'resolve',threadId:other,requestId:'7',kind:'run_terminal',action:'accept'}, shared), /decision_not_sent/);
    assert.deepEqual(readIds, [here], 'window changes are checked before accessing a callback');
  }
  fixtureWindow.location = {href:'app://-/index.html'};
  readIds.length = 0;
  const ordinary = await factory({threadIds:[here, other]}, shared);
  assert.deepEqual(readIds, [here, other]);
  assert.ok(ordinary.threads.every(thread => thread.decision));
})().catch(error => { console.error(error); process.exitCode = 1; });
