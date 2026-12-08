'use strict';
const fs=require('node:fs'),path=require('node:path'),vm=require('node:vm'),assert=require('node:assert/strict');
const source=fs.readFileSync(path.join(__dirname,'../frontend/assets/AppShell-BD2qs8dX.js'),'utf8');
function extract(name){const start=source.indexOf('function '+name+'(');assert.ok(start>=0);const end=source.indexOf('\n}',start);return source.slice(start,end+2);}
const context=vm.createContext({lingerMirrorEchoMemo:{key:'',set:new Set()},
  lingerMirrorEchoPrint:text=>String(text||'').replace(/\s/g,''),lingerMirrorUserPlain:text=>String(text||'').trim()});
vm.runInContext(fs.readFileSync(path.join(__dirname,'../frontend/assets/linger-chatgpt-mirror.js'),'utf8'),context);
vm.runInContext(['lingerMirrorChatEchoes','lingerMirrorEchoesFor','lingerMirrorDropEchoes'].map(extract).join('\n'),context);
const message={id:'one',role:'assistant',body:'wait reply',chatgptAssistantItemId:'native-final'};
const session={id:'chat-one',messages:[message]};
const step={bubbleId:'codex-item-native-final',kind:'text',detail:'The desktop rewrote the wording and Markdown.'};
let echoes=context.lingerMirrorEchoesFor(session);
assert.equal(context.lingerMirrorDropEchoes([step],echoes).length,0,'Native item identity deduplicates different wording');
const other={id:'chat-two',messages:[{...message,body:'other text',chatgptAssistantItemId:'other-final'}]};
assert.equal(context.lingerMirrorDropEchoes([step],context.lingerMirrorEchoesFor(other)).length,1,'Another chat cannot inherit the first chat echo cache');
const older={id:'old',role:'assistant',body:'old text'};
session.messages.unshift(older);
context.lingerMirrorEchoesFor(session);
older.body='new text';
echoes=context.lingerMirrorEchoesFor(session);
assert.ok(echoes.has('a:newtext')&&!echoes.has('a:oldtext'),'Same-length historical corrections invalidate echoes even when the last message is unchanged');
assert.equal(context.lingerMirrorDropEchoes([{...step,bubbleId:'codex-item-commentary',detail:'Additional progress'}],echoes).length,1,'Progress with another identity remains visible');
console.log('PASS: exact native final identity, cross-chat isolation, same-length old-row edits and independent progress messages.');

const dispatch = 'dispatch-123-1';
const question = { id: 'workflow-question', role: 'user', body: '检查分支', ts: 10, workflowDispatchId: dispatch,
  chatgptNativeTurnId: 'native-workflow-turn' };
const workflow = { id: 'workflow-chat', messages: [question] };
const prompt = 'Linger workflow step: 执行\nDispatch: ' + dispatch + '\nTask:\n内部任务';
const marker = { kind: 'user', detail: '<user_query>' + prompt + '</user_query>',
  facet: { sourceTurnId: question.chatgptNativeTurnId } };
const contract = JSON.stringify({version:1, dispatchId:dispatch, status:'completed', summary:'验证通过', review:null});
const reply = { kind:'text', _ts:11, detail:'验证通过\n```linger-workflow-result\n' + contract + '\n```' };
function present(rows) {
  return Array.from(context.lingerMirrorDropEchoes(rows, context.lingerMirrorEchoesFor(workflow), workflow.messages));
}
assert.deepEqual(present([marker, reply]).map(row => row.detail), ['验证通过'], 'The native echo stays in its stamped question and the live reply hides its result footer');
const correction = { ...marker, detail:'Formatting correction ONLY. Return the previous deliverable. Current dispatchId: "' + dispatch + '". Error: schema' };
assert.equal(present([correction]).length, 0, 'A formatting retry may echo a different dispatcher envelope');
assert.equal(present([{ ...marker, facet: { sourceUserId: question.id } }]).length, 0, 'The stored user item also identifies its echo');
assert.equal(present([{...reply, detail:'```linger-workflow-result\n' + contract + '\n```'}])[0].detail, '验证通过');
assert.equal(present([{...reply, live:true, detail:'验证通过\n```linger-workflow-result\n{'}])[0].detail, '验证通过');
workflow.messages.push({ id:'completed', role:'assistant', ts:12, body:'验证通过' });
assert.deepEqual(present([reply]), [], 'The displayed reply appears once after history catches up');
workflow.messages.push({ id:'ordinary', role:'user', ts:14, body:'请解释协议', chatgptNativeTurnId: 'native-human-turn' });
const quotation = { ...reply, _ts:15 };
assert.equal(present([quotation])[0], quotation, 'A subsequent human turn keeps quoted workflow results');
const lateReply = { ...quotation, facet: { sourceTurnId: question.chatgptNativeTurnId } };
assert.deepEqual(present([lateReply]), [], 'A late reply deduplicates against its original turn after a later question');
const continuation = { ...question, id: 'workflow-continued', ts: 13, workflowDispatchId: 'dispatch-123-2' };
workflow.messages.splice(2, 0, continuation);
assert.deepEqual(present([lateReply]), [], 'Dispatch disambiguates two requests inside the same native turn');
const lateProgress = { ...lateReply, detail: reply.detail.replace('验证通过\n', '额外结论\n') };
assert.equal(present([lateProgress])[0].detail, '额外结论', 'Unstored late text stays visible without its footer');
const humanQuote = { ...quotation, facet: { sourceTurnId: 'native-human-turn' } };
assert.equal(present([humanQuote])[0], humanQuote, 'An explicit human turn keeps a footer quoted from a previous workflow');

delete continuation.chatgptNativeTurnId;
const continuationResult = { ...lateReply, detail: '第二步完成\n```linger-workflow-result\n' + JSON.stringify({
  version: 1, dispatchId: continuation.workflowDispatchId, status: 'completed', summary: '第二步完成', review: null,
}) + '\n```' };
assert.equal(present([continuationResult])[0].detail, '第二步完成', 'An unstamped native turn ID on a recorded continuation still matches its dispatch');
workflow.messages.splice(3, 0, { id: 'second-answer', role: 'assistant', ts: 13, body: '第二步完成' });
assert.deepEqual(present([continuationResult]), [], 'The stored continuation receives its own late reply exactly once');

const pastedPrompt = { ...marker, bubbleId: 'unrecorded-paste', _ts: 16, facet: { sourceTurnId: 'native-paste-turn' } };
assert.equal(present([pastedPrompt])[0], pastedPrompt, 'A copied envelope in a different native turn remains visible');
workflow.messages.push({ id: 'earlier-paste', role: 'user', body: marker.detail, ts: 15, chatgptNativeTurnId: 'native-earlier-paste' });
assert.equal(present([pastedPrompt])[0], pastedPrompt, 'A matching text fingerprint from another turn cannot hide this paste');
console.log('PASS: partial native metadata binds continuations, late replies deduplicate, and pasted prompts in other turns stay visible.');

const firstQuestion = { ...question, ts: 100_000 };
const secondQuestion = { ...question, id: 'workflow-question-2', ts: 110_000,
  workflowDispatchId: 'dispatch-123-2', chatgptNativeTurnId: 'native-workflow-turn-2' };
workflow.messages = [firstQuestion, { id: 'first-answer', role: 'assistant', ts: 101_000, body: '验证通过' }, secondQuestion];
const secondReply = { ...reply, _ts: 111_000, bubbleId: 'codex-item-native-answer-2',
  detail: reply.detail.replace(dispatch, secondQuestion.workflowDispatchId) };
assert.equal(present([secondReply])[0]?.detail, '验证通过', 'The first turn cannot hide a second turn with the same answer');
const storedSecondReply = { id: 'second-answer', role: 'assistant', ts: 111_001, body: '验证通过' };
workflow.messages.push(storedSecondReply);
assert.deepEqual(present([secondReply]), [], 'The second reply is shown once after its history arrives');
storedSecondReply.body = '验证通过，含补充信息';
storedSecondReply.chatgptAssistantItemId = 'native-answer-2';
assert.deepEqual(present([secondReply]), [], 'Exact native identity still deduplicates a reworded stored answer');

const oldMarker = { kind: 'user', detail: marker.detail, createdAt: new Date(firstQuestion.ts + 38).toISOString() };
assert.deepEqual(present([oldMarker]), [], 'A legacy echo with one matching timed dispatch is hidden');
for (const distinct of [
  { ...oldMarker, createdAt: new Date(firstQuestion.ts - 1).toISOString() },
  { ...oldMarker, createdAt: new Date(firstQuestion.ts + 5000).toISOString() },
  { ...oldMarker, createdAt: new Date(secondQuestion.ts + 38).toISOString() },
  { ...oldMarker, facet: { sourceUserId: 'some-other-item' } },
  { ...oldMarker, facet: { sourceTurnId: 'some-other-turn' } },
]) {
  assert.equal(present([distinct])[0], distinct, 'A paste or a conflicting native identity stays visible');
}
workflow.messages.push({ ...firstQuestion, id: 'duplicate-dispatch', ts: 120_000 });
assert.equal(present([oldMarker])[0], oldMarker, 'An ambiguous dispatch cannot identify a legacy echo');
console.log('PASS: repeating workflow answers stay visible per turn and legacy echoes require a unique timed dispatch.');
