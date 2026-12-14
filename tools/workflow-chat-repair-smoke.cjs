// Shared assertions for the shipped desktop and phone composers, using isolated workflow receipts.
'use strict';
const assert = require('node:assert/strict');

module.exports = async function checkChatRepair(page, { sessionId, reviewSessionId, editor, send, publishRuns, finding, ordinaryCount }) {
  const panel = '.wf-chat-repair[data-run-id="test-repair"]';
  const publish = (...rows) => publishRuns(rows);
  await page.evaluate(({ sessionId, reviewSessionId, finding }) => {
    const fixture = window.__chatRepairFixture = {
      calls: [], restored:[], otherRuns:{}, stage: 'ready', rejectOnce: true,
      run: { id: 'test-repair', revision: 10, requirement: '验证会话重试', currentStep: 1, status: 'stopped',
        sessions: { execute: sessionId, review: reviewSessionId }, writerCheck: 'confirmed', runWorkspace: '/fixture',
        definition: { name: '评审', branch: 'main', steps: [{ id: 'execute', name:'编码', role: 'execute' }, { id: 'review', role: 'review', repairTarget: 'execute' }] },
        artifacts: [], attempts: [{stepIndex:0,ordinal:1,sessionId,status:'succeeded',outbox:'accepted'}], userAnswers:[],answerReceipts:{},repairReceipts:{} },
    };
    fixture.result = (ordinal, verdict, summary) => {
      const run = fixture.run, dispatchId = 'review-dispatch-' + ordinal, artifactId = 'review-' + ordinal;
      run.codeSnapshotId = 'snapshot-' + ordinal;
      run.lastReview = artifactId;
      run.artifacts.push({ id: artifactId, stepId: 'review', dispatchId, codeSnapshotId: run.codeSnapshotId,
        body: '正文提到行内标记 ```linger-workflow-result。\n\n```linger-workflow-result\n' +
          JSON.stringify({ version: 1, dispatchId, status: 'completed', summary,
            review: { verdict, findings: verdict === 'changes_requested' ? [finding] : [] } }) + '\n```' });
      run.attempts.push({ ordinal, dispatchId, artifactId, stepIndex: 1, sessionId: reviewSessionId, status: 'succeeded', outbox: 'accepted' });
    };
    fixture.result(4, 'changes_requested', '评审发现一次重复发送。');
    const findRun=id=>id===fixture.run.id?fixture.run:fixture.otherRuns[id];
    fixture.control = args => {
      fixture.calls.push(args);
      const run=findRun(args.runId);
      if(!run)throw Error('workflow_not_found');
      if(args.action==='answer_review'&&run.userAnswers[run.answerReceipts[args.revision]]===args.text)return run;
      if (args.runId !== run.id || args.revision !== run.revision) throw Error('workflow_revision_conflict');
      if (args.action === 'repair_and_review') {
        if (fixture.rejectOnce) { fixture.rejectOnce = false; throw Error('selected_session_busy'); }
        const { instruction, reviewId, sessionId: target, targetStep } = JSON.parse(args.text);
        if (target !== sessionId || reviewId !== fixture.run.lastReview) throw Error('review_snapshot_stale');
        const repair = { instruction, sourceReview: reviewId, sourceRevision: args.revision, reviewStep: 1, targetStep, sessionId:target };
        run.repairReceipts[args.revision] = repair;
        run.manualReview = { submittedAt: 1, snapshotPending: false, repair };
        run.status = 'running';
        run.revision++;
        if(fixture.loseRepairRead){
          fixture.loseRepairRead=false;
          fixture.loseRead=true;
        }
        throw Error('模拟受理后连接中断');
      } else if (args.action === 'answer_review') {
        if(fixture.dropAnswerBeforeAdmission){
          fixture.dropAnswerBeforeAdmission=false;
          throw Error('模拟提交前断线');
        }
        run.answerReceipts[args.revision]=run.userAnswers.length;
        run.userAnswers.push(args.text);
        run.status='running';
        run.revision++;
        if(fixture.loseAnswer){
          fixture.loseAnswer=false;
          fixture.loseRead=true;
          throw Error('模拟受理后手机断线');
        }
        return run;
      } else if(['takeover','finish_review_followup'].includes(args.action)){
        run.status='stopped';
        run.revision++;
        return run;
      } else if (args.action === 'submit_manual_review') {
        fixture.run.status = 'running';
        fixture.run.revision++;
        return fixture.run;
      }
      throw Error('unexpected action ' + args.action);
    };
    const getRun=id=>{
      if(fixture.loseRead){fixture.loseRead=false;throw Error('模拟断线期间无法核对回执');}
      return structuredClone(findRun(id));
    };
    const links=ids=>Object.fromEntries(ids.map(id=>[id,{id,status:id===sessionId?'trash':'active'}]));
    const restore=id=>{fixture.restored.push(id);return {restored:true};};
    if (window.__TAURI_INTERNALS__) {
      const prior = __TAURI_INTERNALS__.invoke;
      __TAURI_INTERNALS__.invoke = (command, args) => {
        if (command === 'workflow_get_run') return Promise.resolve().then(() => getRun(args.runId));
        if (command === 'workflow_control') return Promise.resolve().then(() => fixture.control(args));
        if (command === 'session_link_states') return Promise.resolve(links(args.ids));
        if (command === 'restore_deleted_session_exact') return Promise.resolve(restore(args.id));
        return prior(command, args);
      };
    } else {
      const prior = window.lingerMobileApi;
      window.lingerMobileApi = async (route, data, options) => {
        if (route === '/api/workflows' && data?.action === 'get') return { run: getRun(data.runId) };
        if (route === '/api/workflows' && data?.action) return fixture.control(data);
        if (route === '/api/sessions/links') return links(data.ids);
        if (route === '/api/sessions/restore') return restore(data.sessionId);
        return prior(route, data, options);
      };
    }
  }, { sessionId, reviewSessionId, finding });
  const stage = async (name, verdict, status) => {
    const summary = await page.evaluate(({ sessionId, reviewSessionId, name, verdict, status }) => {
      const fixture = window.__chatRepairFixture, run = fixture.run;
      if (verdict) fixture.result(run.attempts.at(-1).ordinal + 1, verdict, '已核实本轮快照修复了重复发送。');
      run.revision++;
      run.status = status || (['ready','passed','changes_requested','blocked','closed','choose_target'].includes(name)
        ? 'stopped' : ['needs_input','review_evidence'].includes(name) ? 'needs_input' : 'running');
      return { id: run.id, title: '会话重试', templateName: '评审', createdAt: 1, status: run.status,
        steps: [], dispatches: [], sessionIds: [sessionId, reviewSessionId], repairChat: {
          sessionId, reviewSessionId, stage: name, revision: run.revision, reviewId: run.lastReview, writerCheck: true,
          canClose: ['blocked','review_evidence','changes_requested','choose_target'].includes(name),
          reason: name === 'needs_input' ? '需要覆盖哪种重试？' : null,
        } };
    }, { sessionId, reviewSessionId, name, verdict, status });
    await publish(summary);
    await page.waitForSelector(panel + '[data-stage="' + name + '"][data-revision="' + summary.repairChat.revision + '"]', { visible: true });
    return summary;
  };
  const calls = () => page.evaluate(() => __chatRepairFixture.calls);
  const condition = fn => page.waitForFunction(fn);
  const readEditor = () => page.$eval(editor, el => el.value ?? el.innerText);
  const replaceEditor = async text => {
    await page.$eval(editor, el => {
      el.focus();
      if (el.select) el.select();
      else { const range = document.createRange(); range.selectNodeContents(el); getSelection().removeAllRanges(); getSelection().addRange(range); }
    });
    await page.keyboard.type(text);
  };
  const expectEditor = text => page.waitForFunction((selector,text) => {
    const el=document.querySelector(selector);
    return (el.value ?? el.innerText).trim() === text;
  }, {}, editor, text);
  const expectOrdinary = async (expected,message) => {
    const deadline = Date.now() + 3500;
    while (await ordinaryCount() < expected && Date.now() < deadline) await new Promise(resolve => setTimeout(resolve, 40));
    assert.equal(await ordinaryCount(),expected,message);
  };
  const originalCount = await ordinaryCount();
  await stage('ready');
  await page.click(panel + ' button');
  await page.waitForSelector('.wf-repair-context-mode', { visible: true });
  assert.match(await page.$eval('.wf-repair-context-mode', el => el.textContent), /自动复审/);
  await page.type(editor, ' 优先核对回执。');
  const instruction = await readEditor();
  assert.ok(instruction.includes('第 4 次评审') && !instruction.includes(finding.file));
  await stage('ready');
  await page.click(panel + ' button');
  await page.waitForFunction(selector => !document.querySelector(selector).disabled, {}, panel + ' button');
  assert.equal(await readEditor(), instruction, 'refreshing the same checklist keeps the edited instruction');
  assert.equal((await calls()).length, 0, 'opening the draft makes no admission');
  await page.click(send);
  await condition(() => __chatRepairFixture.calls.length === 1);
  await page.waitForFunction(selector => !document.querySelector(selector).disabled, {}, send);
  assert.equal(await readEditor(), instruction, 'rejection preserves the editable repair draft');
  await page.click(send);
  await page.waitForSelector('.wf-repair-context', { hidden: true });
  assert.deepEqual(JSON.parse((await calls())[1].text), { reviewId: 'review-4', sessionId, instruction: instruction.trim() });
  assert.equal(await ordinaryCount(), originalCount, 'one admitted cycle never also sends an ordinary message');
  await stage('repairing');
  await stage('needs_input');
  await page.type(editor, '请覆盖断线重试。');
  await page.click(send);
  await condition(() => __chatRepairFixture.calls.at(-1)?.action === 'answer_review');
  assert.equal((await calls()).at(-1).text, '请覆盖断线重试。');
  await page.waitForFunction(selector => { const el = document.querySelector(selector); return !(el.value ?? el.innerText).trim(); }, {}, editor);
  await stage('reviewing');
  await stage('changes_requested', 'changes_requested');
  await page.click(panel + ' .wf-chat-repair-result > summary');
  await page.waitForFunction(selector => document.querySelector(selector + ' .wf-chat-repair-result-body')?.textContent.includes('本轮快照'), {}, panel);
  await page.click(panel + ' button');
  await page.waitForSelector('.wf-repair-context-mode', { visible: true });
  assert.match(await readEditor(), /第 5 次评审/);
  assert.equal((await calls()).length, 3, 'another round requires an explicit send');
  await page.evaluate(() => {
    const file = document.querySelector('#attach-input, .linger-ui-composer input[type=file]');
    const canvas = document.createElement('canvas'); canvas.width = canvas.height = 1;
    return new Promise(resolve => canvas.toBlob(blob => {
      const files = new DataTransfer(); files.items.add(new File([blob], 'review.png', { type: 'image/png' }));
      file.files = files.files; file.dispatchEvent(new Event('change', { bubbles: true })); resolve();
    }, 'image/png'));
  });
  await page.waitForFunction(() => document.querySelector('.wf-repair-context-mode')?.textContent.includes('含图片'));
  await page.click(send);
  await page.waitForSelector('.wf-repair-context', { hidden: true });
  await expectOrdinary(originalCount + 1, 'a repair with an image uses the ordinary attachment delivery');
  assert.equal((await calls()).length, 3);
  const manual = panel + ' button:nth-of-type(2)';
  await page.$eval(manual, el => el.scrollIntoView({ block: 'nearest' }));
  await page.waitForFunction(selector => {
    const el = document.querySelector(selector), rect = el.getBoundingClientRect();
    return !el.disabled && el.contains(document.elementFromPoint(rect.x + rect.width / 2, rect.y + rect.height / 2));
  }, {}, manual).catch(async error => {
    const hit = await page.$eval(manual, el => {
      const rect = el.getBoundingClientRect();
      return { rect: rect.toJSON(), hit: document.elementFromPoint(rect.x + rect.width / 2, rect.y + rect.height / 2)?.outerHTML.slice(0, 160) };
    });
    throw Error('Inline re-review action is unreachable: ' + JSON.stringify(hit), { cause: error });
  });
  await page.click(manual);
  await condition(() => __chatRepairFixture.calls.at(-1)?.action === 'submit_manual_review');
  await stage('passed');
  assert.equal(await page.$(panel + ' button'), null);
  assert.equal(await page.evaluate(() => document.querySelector('#linger-workflows')?.hidden), true);
  assert.equal(await ordinaryCount(), originalCount + 1);
  await replaceEditor('ordinary follow-up');
  await page.click(send);
  await expectOrdinary(originalCount + 2,'after a verdict the same composer sends ordinary chat again');
  assert.equal((await calls()).length, 4);

  await page.evaluate(id => lingerOpenListSession(id), reviewSessionId);
  const reviewerCard = panel + '[data-session-id="' + reviewSessionId + '"]';
  const repairButton = reviewerCard + ' button';
  await page.waitForSelector(reviewerCard, { visible: true });
  const draftBefore = await readEditor();
  assert.equal(draftBefore, 'Existing draft in A');
  const pending = await stage('changes_requested', 'changes_requested');
  await publish({ ...pending, repairChat:{ ...pending.repairChat, sessionId:null, executorUnavailable:true } });
  await page.waitForFunction(selector=>document.querySelector(selector)?.textContent==='恢复关联会话',{},repairButton);
  await page.click(repairButton);
  await condition(() => __chatRepairFixture.restored.length===1);
  assert.deepEqual(await page.evaluate(() => __chatRepairFixture.restored),[sessionId]);
  await publish(pending);
  await page.waitForFunction(selector=>document.querySelector(selector)?.textContent==='修复并复审',{},repairButton);
  assert.equal(await page.$eval(repairButton, el => el.textContent), '修复并复审');
  await page.evaluate(() => { __chatRepairFixture.run.lastReview = 'newer-review'; });
  await page.click(repairButton);
  await page.waitForFunction(selector => document.querySelector(selector)?.textContent.includes('已更新'), {}, reviewerCard + ' .wf-chat-repair-feedback');
  assert.equal((await calls()).length, 4, 'a superseded finding cannot start a repair');
  await page.evaluate(() => { __chatRepairFixture.run.lastReview = __chatRepairFixture.run.artifacts.at(-1).id; });
  await page.click(reviewerCard + ' .wf-repair-instructions summary');
  await page.type(reviewerCard + ' .wf-repair-instructions textarea', '这次只修 P1。');
  await page.$eval(repairButton, button => { button.click(); button.click(); });
  await page.waitForFunction(selector => document.querySelector(selector)?.textContent.includes('已交给编码阶段'), {}, reviewerCard + ' .wf-chat-repair-feedback');
  const submitted = await calls();
  assert.equal(submitted.length, 5, 'double tap and a lost acknowledgement admit one repair');
  assert.equal(submitted[4].action, 'repair_and_review');
  const payload = JSON.parse(submitted[4].text);
  assert.equal(payload.sessionId, sessionId);
  assert.equal(payload.reviewId, 'review-6');
  assert.match(payload.instruction, /第 6 次评审/);
  assert.match(payload.instruction, /这次只修 P1/);
  await stage('repairing');
  assert.equal(await readEditor(), draftBefore, 'starting a repair from Review preserves its ordinary draft');
  await stage('needs_input');
  await replaceEditor('Use the original branch.');
  await page.evaluate(()=>{__chatRepairFixture.loseAnswer=true;});
  await page.click(send);
  await page.waitForFunction(selector=>document.querySelector(selector)?.textContent.includes('断线'),{},reviewerCard+' .wf-chat-repair-feedback');
  const answer = (await calls()).at(-1);
  assert.equal(answer.action,'answer_review');
  assert.equal(answer.text, 'Use the original branch.');
  await stage('reviewing');
  assert.equal(await readEditor(),answer.text);
  await page.click(send);
  await page.waitForFunction(selector=>!(document.querySelector(selector).value??document.querySelector(selector).innerText).trim(),{},editor);
  assert.deepEqual((await calls()).at(-1),answer,'retry retains the exact workflow question after the status changes');
  assert.equal(await page.evaluate(text=>__chatRepairFixture.run.userAnswers.filter(answer=>answer===text).length,answer.text),1);
  for(const name of ['review_evidence','blocked']){
    await stage(name,'blocked');
    const evidence = reviewerCard + ' .wf-review-evidence-input';
    await page.type(evidence + ' textarea','测试输出已补齐。');
    await page.click(evidence + ' button');
    await condition(() => __chatRepairFixture.run.userAnswers.at(-1) === '测试输出已补齐。');
    assert.equal((await calls()).at(-1).action,'answer_review');
  }
  await page.evaluate(()=>{__chatRepairFixture.run.definition.steps[1].repairTarget=null;});
  await stage('choose_target','changes_requested','needs_input');
  await page.click(repairButton);
  await condition(() => __chatRepairFixture.calls.at(-1)?.action==='takeover');
  await stage('choose_target');
  await page.click(repairButton);
  const targetPicker=reviewerCard+' .wf-chat-repair-target select';
  await page.waitForSelector(targetPicker,{visible:true});
  assert.ok(await page.$eval(targetPicker,n=>{
    const rect=n.getBoundingClientRect();
    return rect.height>=(n.closest('#workflow-chat-repair')?44:36) && rect.left>=0 && rect.right<=innerWidth && document.activeElement===n;
  }), 'The coding-step picker fits the viewport and receives focus when opened');
  await page.click(reviewerCard+' .wf-chat-repair-target button');
  await condition(() => __chatRepairFixture.calls.at(-1)?.action==='repair_and_review');
  assert.equal(JSON.parse((await calls()).at(-1).text).targetStep,'execute');
  await stage('changes_requested','changes_requested');
  await page.$$eval(reviewerCard+' button',buttons=>buttons.find(button=>button.textContent==='结束跟进').click());
  await condition(() => __chatRepairFixture.calls.at(-1)?.action==='finish_review_followup');
  await stage('closed');
  assert.equal(await page.$(repairButton),null);
  assert.ok(await page.$(reviewerCard+' .wf-chat-repair-result'), 'ending follow-up keeps the review result');
  const passed = await stage('passed', 'passed');
  assert.equal(await page.$(repairButton), null);
  assert.equal(await ordinaryCount(), originalCount + 2, 'the review request never sends an ordinary message');

  const older = { ...passed, createdAt:0, id:'older-review', title:'旧任务', repairChat:{ ...passed.repairChat,
    sessionId:null, stage:'blocked', revision:1, canClose:true } };
  await page.evaluate(row=>{
    const fixture=window.__chatRepairFixture;
    fixture.otherRuns[row.id]={id:row.id,revision:row.repairChat.revision,status:'stopped',userAnswers:[],answerReceipts:{}};
  },older);
  await publish(older,passed);
  const olderEvidence='.wf-chat-repair[data-run-id="older-review"] .wf-review-evidence-input';
  await page.waitForSelector(olderEvidence);
  const beforeOrdinary=(await calls()).length;
  await replaceEditor('Continue the regular conversation.');
  await page.click(send);
  await expectEditor('');
  await expectOrdinary(originalCount + 3,'a stopped review in the same session cannot consume ordinary chat');
  assert.equal((await calls()).length,beforeOrdinary);
  await page.type(olderEvidence+' textarea','Evidence for the older task.');
  await page.click(olderEvidence+' button');
  await condition(()=>__chatRepairFixture.otherRuns['older-review'].userAnswers.length===1);
  assert.equal((await calls()).at(-1).runId,older.id,'the evidence form submits only to its own task');

  const waiting=await stage('needs_input');
  await replaceEditor('First version.');
  await page.evaluate(()=>{__chatRepairFixture.dropAnswerBeforeAdmission=true;});
  await page.click(send);
  const feedback=reviewerCard+' .wf-chat-repair-feedback';
  await page.waitForFunction(selector=>document.querySelector(selector)?.textContent.includes('提交前断线'),{},feedback);
  await expectEditor('First version.');
  await replaceEditor('Revised after reconnecting.');
  await page.click(send);
  await expectEditor('');
  const corrected=(await calls()).at(-1);
  assert.deepEqual(corrected,{runId:waiting.id,revision:waiting.repairChat.revision,action:'answer_review',text:'Revised after reconnecting.'});
  assert.equal(await page.evaluate(()=>__chatRepairFixture.run.userAnswers.includes('First version.')),false);

  await stage('needs_input');
  await replaceEditor('Accepted before disconnect.');
  await page.evaluate(()=>{__chatRepairFixture.loseAnswer=true;});
  await page.click(send);
  await page.waitForFunction(selector=>document.querySelector(selector)?.textContent.includes('断线'),{},feedback);
  await replaceEditor('Keep this edit as a draft.');
  await page.click(send);
  await page.waitForFunction(selector=>document.querySelector(selector)?.textContent.includes('草稿已保留'),{},feedback);
  await expectEditor('Keep this edit as a draft.');
  assert.equal(await page.evaluate(()=>__chatRepairFixture.run.userAnswers.at(-1)),'Accepted before disconnect.');
  assert.equal(await ordinaryCount(), originalCount + 3);

  await page.evaluate(id=>lingerOpenListSession(id),sessionId);
  await page.evaluate(()=>{__chatRepairFixture.run.definition.steps[1].repairTarget='execute';});
  const nextRepair=await stage('changes_requested','changes_requested');
  await page.click(panel+' button');
  await page.waitForSelector('.wf-repair-context-mode',{visible:true});
  await page.evaluate(()=>{__chatRepairFixture.loseRepairRead=true;});
  await page.click(send);
  await page.waitForFunction(selector=>document.querySelector(selector)?.textContent.includes('受理后连接中断'),{},panel+' .wf-chat-repair-feedback');
  assert.ok(await page.$('.wf-repair-context'));
  const retried=(await calls()).at(-1);
  const receiptCount=await page.evaluate(()=>Object.keys(__chatRepairFixture.run.repairReceipts).length);
  await page.evaluate(()=>{
    const run=__chatRepairFixture.run;
    run.manualReview={submittedAt:2,snapshotPending:true};
  });
  await stage('reviewing');
  await page.click(send);
  await page.waitForSelector('.wf-repair-context',{hidden:true});
  await expectEditor('');
  assert.deepEqual((await calls()).at(-1),retried);
  assert.equal(retried.revision,nextRepair.repairChat.revision);
  assert.equal(await page.evaluate(()=>Object.keys(__chatRepairFixture.run.repairReceipts).length),receiptCount);
  assert.equal(await ordinaryCount(), originalCount + 3);
  await publish();
  await page.waitForSelector(panel, { hidden:true });
};
