// Real desktop and phone assets, isolated IPC and HTTP. No live account or execution.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const cp = require('node:child_process');
const spawn = cp.spawn;
cp.spawn = (program, args, options) => spawn(program, args, { ...options, windowsHide: true });
require('node:module').syncBuiltinESMExports();
const puppeteer = require(process.env.LINGER_PUPPETEER_PATH ||
  path.join(require('node:os').tmpdir(), 'linger-mobile-probe/node_modules/puppeteer-core'));
const root = path.join(__dirname, '..');
const lifecycleOnly = process.argv.includes('--lifecycle');
const taskTitlesOnly = process.argv.includes('--task-titles');
const reviewPendingOnly = process.argv.includes('--review-pending');
const screenshotArg = process.argv.slice(2).find(arg => !arg.startsWith('--'));
const screenshotDir = screenshotArg && path.resolve(screenshotArg);
const sessionId = key => 'chatgpt-mixed-' + key;
const now = Date.now();
const name = '会话列表回归';
const workflowId = 'fixture-workflow';
const narrowSidebarCss = '.linger-ui-sidebar{width:128px!important;min-width:128px!important;max-width:128px!important;flex-basis:128px!important}';
const steps = [
  { id:'plan', name:'整理方案', sessionId:sessionId('plan'), engine:'chatgpt', title:'专用计划会话' },
  { id:'implement', name:'调整界面', sessionId:sessionId('ordinary'), engine:'chatgpt', title:'讨论侧栏设计' },
  { id:'review', name:'检查效果', sessionId:sessionId('review'), engine:'chatgpt', title:'专用评审会话' },
];
const summary = {
  id:workflowId, title:name, status:'succeeded', stepCount:3, steps, revision:2,
  listEngine:'chatgpt', workspace:'C:/fixture/Linger',
  sessionIds:steps.map(step => step.sessionId),
};
const definition = {
  schemaVersion:1, id:'mixed-template', revision:1, name, limits:{ maxReworks:2 },
  steps:steps.map(step => ({ id:step.id, name:step.name, role:'text', target:{engine:'chatgpt'} })),
};
const firstReview = { id:sessionId('first-review'), title:'首次评审会话' };
const run = {
  id:workflowId, definition, revision:2, status:'succeeded', writerCheck:'confirmed',
  createdAt:now - 60_000, currentStep:3, attempts:[
    { dispatchId:'first-review', stepIndex:2, ordinal:1, sessionId:firstReview.id, status:'failed' },
    { dispatchId:'final-review', stepIndex:2, ordinal:2, sessionId:sessionId('review'), status:'succeeded' },
  ], artifacts:[], outputs:{}, requirement:'核对列表',
  sessions:Object.fromEntries(steps.map(step => [step.id, step.sessionId])),
};
const catalog = { templates:[], capabilities:[], unavailableClients:[] };
const rows = [
  ['ordinary', '讨论侧栏设计', { ordinary:true, workflow:true }],
  ['run', '整理测试结果', { ordinary:true, automation:true, automationLabel:'自动执行中' }],
  ['wait', '核对验收结果', { ordinary:true, automation:true, automationLabel:'等你验收' }],
  ['plan', '专用计划会话', { workflow:true, workflowOrigin:workflowId }],
  ['review', '专用评审会话', { workflow:true, workflowOrigin:workflowId }],
  ['unknown', '旧会话', { ordinary:false }],
].map(([key, title, sessionList], index) => {
  const at = now - index * 60_000;
  return {
    id:sessionId(key), platform:'chatgpt', workspace:'C:/fixture/Linger', workspace_source:'authoritative',
    title, sessionList, lastTs:at, messageCount:1,
    messages:[{ id:'msg-' + key, role:'assistant', body:'会话列表行为与跨端恢复 fixture', ts:at }],
  };
});
const statuses = { [sessionId('run')]:{status:'replying'}, [sessionId('wait')]:{status:'waitingUser'} };
const reviewStatuses = { [sessionId('run')]:{status:'replying'}, [sessionId('wait')]:{status:'replying'} };
const blocked = { sessionId:sessionId('run'), kind:'automation', executionId:'fixture-goal', title:'整理测试结果' };

const taskTitleDefinition = {
  ...definition, name: 'ChatGPT工作流',
  steps: definition.steps.slice(0, 2).map(step => ({ ...step, instruction:'完成此步骤', inputs:[] })),
};
const taskTitleCatalog = {
  ...catalog, optionalTimeouts:true, projectBranchExecution:true,
  capabilities:[{ engine:'chatgpt', liveValidated:true, supportedRoles:['text'] }],
};
const taskTitles = ['2026-12-03-desktop-operation-compatibility-plan', '恢复手机侧栏滚动'];
function taskTitleFixture() {
  const shared = { ...rows[0], lastPreview:'验收时核对登录记录', messages:[] };
  const sessions = [shared], runs = [], summaries = [];
  const tasks = [
    [taskTitles[0], '验收时核对登录记录'],
    [taskTitles[1], '验收时记录窄屏滚动位置'],
  ];
  for (const [index, [title, detail]] of tasks.entries()) {
    const id = 'task-title-' + index, dispatch = 'dispatch-title-' + index;
    const planSession = { ...rows[3], id: sessionId('task-title-' + index), title:'2026-12-03-desktop-operation-' + index,
      sessionList:{workflow:true, workflowOrigin:id}, lastTs: now - index * 7000 };
    const plan = index === 0 ? planSession : shared;
    const runSteps = steps.slice(0, 2).map(step => step.id === 'plan'
      ? { ...step, sessionId:plan.id, title:plan.title } : step);
    const requirement = title + '。\n' + detail;
    runs.push({ ...run, id, definition:taskTitleDefinition, status:'running', taskTitle:title, requirement,
      createdAt:now - index * 7000, currentStep:1, attempts:[], sessions:{plan:plan.id, implement:shared.id},
      chatReplies:[{id:id+'/plan',role:'assistant',stage:'整理方案',body:'已整理本次方案。'}] });
    summaries.push({
      id, title, requirement, templateName:taskTitleDefinition.name, status:'running', createdAt:runs.at(-1).createdAt,
      currentStep:{index:1, name:'调整界面'}, stepCount:2, steps:runSteps, sessionIds:[...new Set([plan.id, shared.id])],
      listEngine:'chatgpt', workspace:'C:/fixture/Linger', revision:2, dedicatedSessionIds:index === 0 ? [plan.id] : [],
      dispatches:[{id:dispatch, sessionId:shared.id, stepName:'调整界面'}],
    });
    if (index === 0) sessions.push(planSession);
    shared.messages.push({ id:'message-title-' + index, role:'user', body:'按计划完成编码。', workflowDispatchId:dispatch, ts:now + index });
  }
  shared.messages.push({ id:'message-normal', role:'user', body:'顺便记录一下。', ts:now + 2 });
  shared.messageCount = shared.messages.length;
  return { sessions, runs, summaries };
}

function mockWorkflowAction(runs, summaries, action, args) {
  if (action === 'conversation') {
    const record = runs.find(run => run.id === args.runId);
    return record ? { runId:record.id, revision:record.revision, messages:[
      { id:record.id, role:'user', body:record.requirement }, ...(record.chatReplies || []),
    ] } : { error:'workflow_conversation_unavailable' };
  }
  if (action === 'rename_run') {
    const record = runs.find(run => run.id === args.runId);
    if (record.taskTitle !== args.expectedTitle) return { error:'workflow_task_title_conflict' };
    record.taskTitle = args.title;
    summaries.find(run => run.id === args.runId).title = args.title;
    return record;
  }
  if (action === 'start') {
    const record = { ...runs[0], id:'task-title-started', currentStep:0, taskTitle:args.taskTitle,
      requirement:args.requirement, definition:args.definition };
    runs.unshift(record);
    return record;
  }
  if (action === 'sessions') return [];
}

function listFixture() {
  if (taskTitlesOnly) return taskTitleFixture();
  if (!reviewPendingOnly) return { sessions:rows, runs:[run], summaries:[summary] };
  const writer = { ...rows[3], id:sessionId('writer'), title:'编码阶段' };
  const pair = [writer, rows[4]].map(row => ({ ...row,
    sessionList:{ ...row.sessionList, repairStage:'changes_requested' } }));
  const reviewSteps = [steps[0], { ...steps[1], sessionId:writer.id, title:writer.title }, steps[2]];
  const pending = { ...summary, status:'stopped', stepCount:3, steps:reviewSteps,
    currentStep:{index:2,name:steps[2].name}, sessionIds:reviewSteps.map(step => step.sessionId),
    repairChat:{sessionId:pair[0].id,reviewSessionId:pair[1].id,stage:'changes_requested',revision:9,reviewId:'review-2',writerCheck:true} };
  const ordinary = [ ...rows.slice(0, 3), rows[5] ].map(row => ({ ...row, sessionList:{ordinary:true} }));
  return {sessions:[...ordinary, ...pair, rows[3]], runs:[run], summaries:[pending]};
}

function desktopServer() {
  const source = fs.readFileSync(path.join(__dirname, 'chatgpt-scroll-smoke.cjs'), 'utf8');
  const head = source.slice(0, source.indexOf('(async () =>'))
    .replace(/^const cp =.*\ncp.spawn =.*\nrequire\('node:module'\).syncBuiltinESMExports\(\);\r?\n/m, '')
    .replace(/^const puppeteer =.*$/m, '');
  const fixture = listFixture();
  const responses = {
    sessions:fixture.sessions, activeSessionId:sessionId('ordinary'), sessionWorkflowRuns:fixture.summaries, bridgeConnected:true,
  };
  const init = [
    'Object.assign(responses.get_state,' + JSON.stringify(responses) + ')',
    'responses.get_state.waitSnapshot.sessionRuntimeStatuses=' + JSON.stringify(reviewPendingOnly ? reviewStatuses : statuses),
    'responses.workflow_runs=' + JSON.stringify(fixture.runs),
    'responses.workflow_list=' + JSON.stringify(taskTitlesOnly ? [taskTitleDefinition] : [definition]),
    'responses.workflow_catalog=' + JSON.stringify(taskTitlesOnly ? taskTitleCatalog : catalog),
    'responses.session_autonomy_request={available:true,goals:[]}',
    'responses.list_deleted_sessions=[]',
    'responses.delete_sessions_batch=' + JSON.stringify({ blocked:reviewPendingOnly?[]:[blocked], deletedIds:[] }),
    'responses.submit_reply=true',
  ].join(';') + ';\n';
  let stub = head.replace('const stub =', init + 'const stub =');
  stub = stub.replace('window.__calls=[];', 'window.__calls=[];\nwindow.__TAURI_EVENT_PLUGIN_INTERNALS__={unregisterListener(){}};');
  stub = stub.replace('    return structuredClone(window.__responses[cmd]??null);', `
    const mocked = (${mockWorkflowAction})(window.__responses.workflow_runs,
      window.__responses.get_state.sessionWorkflowRuns, cmd.replace(/^workflow_/, ''), payload);
    if (mocked) {
      if (cmd !== 'workflow_conversation') window.__emitState();
      return structuredClone(mocked);
    }
    return structuredClone(window.__responses[cmd]??null);
  `);
  return new Function('require', '__dirname', stub + '\nreturn server;')(require, __dirname);
}

function phoneServer(sessionStatuses = statuses) {
  const web = path.join(root, 'src-tauri/src/mobile/web');
  const assets = path.join(root, 'frontend/assets');
  const streams = new Set();
  const fixture = listFixture();
  const live = new Map(fixture.sessions.map(row => [row.id, row]));
  const trash = new Map([[firstReview.id, firstReview]]);
  const deletes = [];
  const restores = [];
  const workflowActions = [];
  const frame = view => ({
    sessions:[...live.values()].map(({messages, ...row}) => row), sessionWorkflowRuns:fixture.summaries,
    activeSession:view ? live.get(view) : null, viewSessionId:view || null, bridgeConnected:true,
    waitSnapshot:{queueLength:0, sessionQueueCounts:{}, sessionFronts:{}, sessionRuntimeStatuses:sessionStatuses},
    busyAuto:{sessions:{},sent:{},pending:[],draftSessionIds:[]}, composerLive:{}, ts:Date.now(),
  });
  const push = () => { for (const stream of streams) stream.write('event: state\ndata: ' + JSON.stringify(frame()) + '\n\n'); };
  const server = http.createServer(async (req, res) => {
    try {
      const url = new URL(req.url, 'http://localhost');
      const route = url.pathname;
      const json = value => { res.setHeader('content-type', 'application/json'); res.end(JSON.stringify(value)); };
      let body = {};
      if (req.method === 'POST') {
        const chunks = [];
        for await (const data of req) chunks.push(data);
        if (chunks.length) body = JSON.parse(Buffer.concat(chunks).toString());
      }
      if (route === '/api/events') {
        res.writeHead(200, {'content-type':'text/event-stream'});
        streams.add(res);
        res.on('close', () => streams.delete(res));
        return push();
      }
      if (route === '/api/connection') return json({ ok:true, userId:'mixed', workspaceId:'fixture', generation:1, capabilities:['workspace-guard-v1'] });
      if (route === '/api/state') return json(frame(url.searchParams.get('view')));
      if (route === '/api/view') return json({ ok:true, ...(body.includeFrame ? {frame:frame(body.sessionId)} : {}) });
      if (route === '/api/workflows') {
        if (req.method === 'POST') {
          workflowActions.push(body);
          const result = mockWorkflowAction(fixture.runs, fixture.summaries, body.action, body);
          if (result) {
            json(result);
            if (body.action !== 'conversation') push();
            return;
          }
        }
        return json({ runs:fixture.runs, templates:taskTitlesOnly ? [taskTitleDefinition] : [definition],
          catalog:taskTitlesOnly ? taskTitleCatalog : catalog });
      }
      if (route === '/api/session-autonomy') return json({
        available:true, goals:[{
          sessionId:sessionId('wait'), goal:{id:'completed-goal', phase:'completed', requirement:'核对验收记录'},
          result:{summary:'已保留上次检查结果'},
        }],
      });
      if (route === '/api/chatgpt/lifecycle') {
        const row = live.get(body.sessionId);
        if (row?.chatgptLifecycle?.state === 'archived' && body.action === 'restore' &&
            row.chatgptLifecycle.revision === body.expectedRevision) {
          row.chatgptLifecycle = { state:'active', revision:body.expectedRevision };
        }
        json({ ok:true, lifecycle:row?.chatgptLifecycle });
        return push();
      }
      if (route === '/api/sessions/links') {
        return json(Object.fromEntries(body.ids.filter(id => live.has(id) || trash.has(id)).map(id =>
          [id, { id, status:live.has(id) ? 'active' : 'trash' }])));
      }
      if (route === '/api/sessions/trash') {
        return json({ ok:true, sessions:[...trash.values()].map(row => ({ id:row.id, title:row.title, deletedAt:now })) });
      }
      if (route === '/api/sessions/restore') {
        restores.push(body.sessionId);
        const row = trash.get(body.sessionId);
        if (row) { trash.delete(row.id); live.set(row.id, row); }
        json({ ok:true, restored:!!row });
        return push();
      }
      if (route === '/api/sessions/delete') {
        deletes.push(body);
        const blockers = [sessionId('run'), sessionId('wait')]
          .filter(id => body.sessionIds.includes(id))
          .map(sessionId => ({ sessionId, kind:'account', title:'其他账号的执行或规则' }));
        if (blockers.length && !body.skipProtected) return json({ok:true, deleted:0, deletedIds:[], blocked:blockers});
        const removed = body.sessionIds.filter(id => !blockers.some(block => block.sessionId === id) && live.has(id));
        for (const id of removed) { trash.set(id,live.get(id)); live.delete(id); }
        json({ok:true, deleted:removed.length, deletedIds:removed, blocked:blockers});
        return push();
      }
      if (route.startsWith('/api/')) return json({ok:true, commands:[], models:[], steps:[], order:[]});
      let file;
      if (route.startsWith('/format-assets/')) file = path.join(assets, path.basename(route));
      else if (route === '/icon.png') file = path.join(assets, 'linger-icon.png');
      else if (/^\/(workflows|automation|session-autonomy|artifacts|dev-teams|autonomous|instructions)\.(js|css)$/.test(route)) {
        file = path.join(assets, 'linger-' + route.slice(1));
      } else file = path.join(web, route === '/' ? 'index.html' : route.slice(1));
      const types = { '.js':'text/javascript', '.css':'text/css', '.html':'text/html', '.png':'image/png', '.svg':'image/svg+xml' };
      if ((!file.startsWith(web + path.sep) && !file.startsWith(assets + path.sep)) || !fs.existsSync(file)) {
        res.statusCode = 404;
        return res.end();
      }
      res.setHeader('content-type', types[path.extname(file)] || 'application/octet-stream');
      res.end(fs.readFileSync(file));
    } catch (error) {
      res.statusCode = 500;
      res.end(String(error));
    }
  });
  function reviewStatus(stage, runtime) {
    const summary=fixture.summaries[0];
    summary.status=stage==='passed'?'stopped':'running';
    summary.repairChat={ ...summary.repairChat, stage, revision:summary.repairChat.revision+1 };
    for(const id of [summary.repairChat.sessionId,summary.repairChat.reviewSessionId]){
      const row=live.get(id);
      row.sessionList.repairStage=stage==='passed'?null:stage;
    }
    sessionStatuses[sessionId('review')]={status:runtime,since:Date.now()};
    push();
  }
  return { server, streams, deletes, restores, live, trash, push, workflowActions, reviewStatus, ...fixture };
}

function waitRows(page, selector, ids) {
  return page.waitForFunction((rowSelector, expected) => {
    const actual = [...document.querySelectorAll(rowSelector)].map(row => row.dataset.sessionId).sort();
    return JSON.stringify(actual) === JSON.stringify(expected);
  }, {}, selector, ids.map(sessionId).sort());
}

function waitText(page, selector, text) {
  return page.waitForFunction((target, value) => document.querySelector(target)?.textContent.trim() === value, {}, selector, text);
}

async function checkTypeTrigger(page, selector, label, minSize) {
  const state = await page.$eval(selector, button => {
    const style = getComputedStyle(button);
    const { width, height } = button.getBoundingClientRect();
    return {
      label: button.getAttribute('aria-label'),
      text: button.textContent.trim(),
      children: [...button.children].map(child => child.className),
      border: style.borderWidth,
      background: style.backgroundColor,
      size: Math.min(width, height),
    };
  });
  assert.equal(state.label, '会话类型：' + label);
  assert.equal(state.text, '');
  assert.deepEqual(state.children, ['sl-filter-icon']);
  assert.equal(state.border, '0px');
  assert.equal(state.background, 'rgba(0, 0, 0, 0)');
  assert.ok(state.size >= minSize);
}

async function checkWaitingFilter(page, selector, labelSelector, countSelector) {
  const state = await page.$eval(selector, (button, labelSelector, countSelector) => {
    const label = button.querySelector(labelSelector);
    const style = getComputedStyle(button);
    return {
      label: label.textContent,
      labelSize: parseFloat(getComputedStyle(label).fontSize),
      count: button.querySelector(countSelector).textContent,
      accessibleName: button.getAttribute('aria-label'),
      selected: button.getAttribute('aria-checked'),
      border: style.borderWidth,
      background: style.backgroundColor,
    };
  }, labelSelector, countSelector);
  assert.ok(state.labelSize > 0);
  assert.equal(state.label, '等你');
  assert.equal(state.count, '1');
  assert.equal(state.accessibleName, '等你回复 1');
  assert.equal(state.selected, 'true');
  assert.equal(state.border, '0px');
  assert.equal(state.background, 'rgba(0, 0, 0, 0)');
}

async function clickButtonText(page, selector, text) {
  await page.waitForFunction((target, label) => [...document.querySelectorAll(target)]
    .some(el => el.offsetWidth && el.textContent.trim() === label), {}, selector, text);
  await page.$$eval(selector, (buttons, label) => buttons.find(el => el.offsetWidth && el.textContent.trim() === label).click(), text);
}

async function watch(page, fn) {
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  page.setDefaultTimeout(8500);
  try {
    await fn();
    assert.deepEqual(errors, []);
  } catch (error) {
    console.error('Page errors:', errors);
    console.error(await page.evaluate(() => document.body.innerText.slice(0, 2000)));
    if (lifecycleOnly) console.error(await page.$$eval('.linger-ui-sidebar-more-menu button', buttons =>
      buttons.map(button => [button.textContent, button.className, button.offsetWidth, getComputedStyle(button).display])));
    throw error;
  }
}

async function screenshot(page, file) {
  if (screenshotDir) await page.screenshot({path:path.join(screenshotDir, file)});
}

async function checkReviewPending(browser, server, phone) {
  const page = await browser.newPage();
  try {
    await watch(page, async () => {
      await page.setViewport(phone ? {width:390,height:844,isMobile:true,hasTouch:true} : {width:1280,height:850});
      if (phone) await page.evaluateOnNewDocument(() => {
        const scope = JSON.stringify([location.origin,'mixed','fixture']);
        for (const prefix of ['', 'linger.partition.' + scope + '.']) localStorage.setItem(prefix + 'linger.mobile.clientEngine.v1', 'chatgpt');
      });
      await page.goto('http://127.0.0.1:' + server.address().port + (phone ? '/#k=mock' : '/'));
      const chip = kind => phone ? '#status-filter [data-status="' + kind + '"]' : '.linger-ui-sidebar__status-chip[data-filter="' + kind + '"]';
      const chipCount = kind => chip(kind) + (phone ? ' .status-chip-count' : ' .linger-ui-sidebar__status-chip-count');
      const row = phone ? '#session-list .session-item' : '.linger-ui-sidebar__item[data-session-id]';
      const group = (phone ? '#session-list ' : '.linger-ui-sidebar__list ') + '[data-workflow-run="' + workflowId + '"]';
      const projectCount = phone ? '#session-list .group-count' : '.linger-ui-sidebar__group-count';
      const projectToggle = phone ? '#session-list .group-toggle' : '.linger-ui-sidebar__group-toggle';
      const openReview = async () => {
        await page.evaluate(id => window.lingerOpenListSession(id), sessionId('review'));
        await page.waitForFunction(selector => document.querySelector(selector)?.textContent.includes('检查效果'), {},
          phone ? '#chat-title' : '.linger-ui-main__session-title');
      };
      const checkReplyingCounts = async () => {
        await waitText(page, chipCount('replying'), '3');
        await page.click(chip('replying'));
        const ids = ['run','wait'];
        await waitRows(page, row, ids);
        await page.waitForSelector(group, {visible:true});
        await waitText(page, projectCount, '3');
        await page.click(projectToggle);
        await waitRows(page, row, []);
        await page.waitForSelector(group, {hidden:true});
        await waitText(page, projectCount, '3');
        await page.click(projectToggle);
        await waitRows(page, row, ids);
      };
      await waitText(page, chipCount('all'), '5');
      for (const [kind, count, ids] of [['offline','2',['ordinary','unknown']], ['waitingUser','1',[]]]) {
        await waitText(page, chipCount(kind), count);
        if (await page.$eval(chip(kind), el => el.getAttribute('aria-checked')) !== 'true') await page.click(chip(kind));
        await waitRows(page, row, ids);
        await waitText(page, projectCount, count);
        if (kind === 'offline') assert.equal(await page.$(group), null);
      }
      await page.waitForFunction(selector => document.querySelector(selector)?.textContent.includes('评审待修复'), {}, group + ' .sl-run-detail');
      if (phone) {
        const trigger = await page.waitForSelector('#engine-filter [aria-haspopup="menu"]', {visible:true});
        assert.match(await trigger.evaluate(el => el.getAttribute('aria-label')), /1 个会话等待回复/);
      }
      await openReview();
      const panel='.wf-chat-repair[data-session-id="' + sessionId('review') + '"]';
      await waitText(page, panel+' button', '修复并复审');
      if (!phone) {
        await page.click('button[aria-label="更多会话操作"]');
        await clickButtonText(page, '.linger-ui-sidebar-more-menu button', '清理离线会话');
        await page.waitForFunction(()=>document.body.innerText.includes('确定要清理左侧 2 个离线会话'));
        await page.evaluate(() => {
          const state=__responses.get_state;
          state.waitSnapshot.sessionRuntimeStatuses['chatgpt-mixed-ordinary']={status:'replying'};
          __emitState();
        });
        await waitText(page, chipCount('offline'), '1');
        await clickButtonText(page, 'button', '确认');
        await page.waitForFunction(() => __calls.some(([cmd])=>cmd==='delete_sessions_batch'));
        await page.waitForSelector('.linger-ui-session-confirm-overlay', {hidden:true});
        assert.deepEqual(await page.evaluate(()=>__calls.find(([cmd])=>cmd==='delete_sessions_batch')[1].ids),[sessionId('unknown')]);
        await page.evaluate(() => {
          const state = __responses.get_state;
          const run = state.sessionWorkflowRuns[0];
          run.status = 'running';
          run.repairChat.stage = 'reviewing';
          for (const session of state.sessions) {
            if (session.sessionList?.repairStage) session.sessionList.repairStage = 'reviewing';
          }
          delete state.waitSnapshot.sessionRuntimeStatuses['chatgpt-mixed-ordinary'];
          __emitState();
        });
        await checkReplyingCounts();
      } else {
        await page.click('#back-btn');
        await page.waitForSelector('#list-screen:not([hidden])',{visible:true});
        phone.reviewStatus('reviewing','replying');
        await checkReplyingCounts();
        await openReview();
        await page.waitForSelector(panel+'[data-stage="reviewing"]',{visible:true});
        phone.reviewStatus('passed','replying');
        await page.waitForSelector(panel+'[data-stage="passed"]',{visible:true});
        phone.reviewStatus('passed','waitingUser');
        await page.waitForSelector(chip('waitingUser')+'[aria-checked="true"]');
        assert.equal(await page.$eval('#chat-screen',el=>el.hidden),false);
        await page.click('#back-btn');
        await page.waitForSelector('#list-screen:not([hidden])',{visible:true});
        phone.reviewStatus('passed','replying');
        await waitText(page,chipCount('replying'),'2');
        await page.click(chip('replying'));
        await waitRows(page, row, ['run','wait']);
        await page.waitForSelector(group, {hidden:true});
      }
    });
  } finally { await page.close(); }
}

async function checkTaskTitles(browser, server, phoneFixture = null) {
  const phone = Boolean(phoneFixture);
  const context = await browser.createBrowserContext();
  try {
    const page = await context.newPage();
    const client = phone ? 'phone' : 'desktop';
    const heading = phone ? '#chat-title' : '.linger-ui-main__session-title';
    const search = phone ? '#search' : '.linger-ui-sidebar__search-input';
    const row = key => (phone ? '.session-item' : '.linger-ui-sidebar__item')
      + '[data-session-id="' + sessionId(key) + '"]' + (phone ? '' : ' .linger-ui-sidebar__item-info');
    const list = phone ? '#session-list' : '.linger-ui-sidebar__list';
    const group = index => list + ' [data-workflow-run="task-title-' + index + '"]';
    const initial = taskTitles;
    const clearSearch = () => page.$eval(search, el => {
      el.value = '';
      el.dispatchEvent(new Event('input', { bubbles:true }));
    });
    const waitGroups = expected => page.waitForFunction((selector, ids) =>
      JSON.stringify([...document.querySelectorAll(selector)].map(el => el.dataset.workflowRun).sort()) === JSON.stringify(ids),
    {}, list + ' [data-workflow-run]', expected.map(index => 'task-title-' + index));
    const openRunConversation = async index => {
      await page.waitForFunction(selector => {
        const button = document.querySelector(selector);
        if (!button?.getClientRects().length) return false;
        button.click();
        return true;
      }, {}, group(index));
    };
    const backToList = async () => {
      await page.click('#back-btn');
      await page.waitForSelector('#list-screen:not([hidden])', {visible:true});
    };

    await watch(page, async () => {
      await page.setViewport(phone ? {width:320,height:844,isMobile:true,hasTouch:true} : {width:1280,height:850});
      if (phone) await page.evaluateOnNewDocument(() => {
        const scope = JSON.stringify([location.origin,'mixed','fixture']);
        for (const prefix of ['', 'linger.partition.' + scope + '.']) localStorage.setItem(prefix + 'linger.mobile.clientEngine.v1', 'chatgpt');
      });
      await page.goto('http://127.0.0.1:' + server.address().port + (phone ? '/#k=mock' : '/'), {waitUntil:'domcontentloaded'});
      const all = phone ? '#status-filter [data-status="all"]' : '.linger-ui-sidebar__status-chip[data-filter="all"]';
      await page.waitForSelector(all, {visible:true});
      if (await page.$eval(all, el => el.getAttribute('aria-checked')) !== 'true') await page.click(all);
      await waitGroups([0,1]);
      for (const [index, title] of initial.entries()) {
        await waitText(page, group(index) + ' .sl-run-title', title);
        const card = await page.$eval(group(index), el => {
          const title = el.querySelector('.sl-run-title');
          const meta = el.querySelector('.sl-run-detail');
          return {
            titleTruncated: title.scrollWidth > title.clientWidth,
            meta: meta.textContent,
            expanded: el.hasAttribute('aria-expanded'),
            children: el.querySelectorAll('button').length,
            height: el.getBoundingClientRect().height,
          };
        });
        if (index === 0) assert.ok(card.titleTruncated);
        assert.equal(card.meta, '第 2/2 步 · 调整界面中');
        assert.equal(card.expanded, false);
        assert.equal(card.children, 0);
        if (phone) assert.ok(card.height >= 44);
      }
      assert.equal(await page.$$eval('.sl-run-date', els => els.length), 0);
      await screenshot(page, 'workflow-task-titles-' + client + '.png');
      if (screenshotDir) {
        const card = await page.$(group(0));
        await card.screenshot({ path:path.join(screenshotDir, 'workflow-card-' + client + '.png') });
      }
      if (!phone) {
        const narrow = await page.addStyleTag({content:narrowSidebarCss});
        assert.ok(await page.$eval(group(0) + ' .sl-run-detail', meta =>
          meta.innerText === '第 2/2 步 · 调整界面中' && meta.clientWidth > 50
        ), 'A 128px sidebar shows the phase on the task row');
        await narrow.evaluate(style => style.remove());
      }

      await page.type(search, '核对登录记录');
      await waitGroups([0]);
      await clearSearch();
      await page.type(search, initial[1]);
      await waitGroups([1]);
      await clearSearch();
      await waitGroups([0,1]);

      if (phone) await page.click(row('ordinary'));
      await waitText(page, heading, '讨论侧栏设计');
      await page.waitForFunction(titles => {
        const labels = [...document.querySelectorAll('.sl-message-workflow')].map(el => el.textContent);
        return JSON.stringify(labels) === JSON.stringify(titles.map(title => title + ' › 调整界面'));
      }, {}, initial);
      const editor = phone ? '#input' : '.linger-ui-composer__editable';
      await page.type(editor, '保留普通会话的草稿');
      if (phone) await backToList();
      if (await page.$eval(all, el => el.getAttribute('aria-checked')) !== 'true') await page.click(all);

      await openRunConversation(1);
      await page.waitForSelector('.sl-conversation[data-workflow-conversation="task-title-1"]', {visible:true});
      await page.click('.sl-conversation-details');
      await waitText(page, '.wf-run-task-name', initial[1]);
      await waitText(page, '.wf-run-overview .wf-run-name', 'ChatGPT工作流');
      await page.click('[data-wf-focus="rename-run"]');
      const dialog = '.wf-rename-run';
      await page.$eval(dialog + ' input', (input, value) => { input.value = value; }, initial[0]);
      await screenshot(page, 'workflow-rename-' + client + '.png');
      const save = dialog + ' button[type="submit"]';
      if (phone) {
        await page.waitForSelector('#app:not(.is-net)');
        const isRename = request => new URL(request.url()).pathname === '/api/workflows'
          && request.postData()?.includes('"action":"rename_run"');
        const holdRename = request => {
          if (!isRename(request)) void request.continue().catch(() => {});
        };
        await page.setRequestInterception(true);
        page.on('request', holdRename);
        try {
          const request = page.waitForRequest(isRename);
          await page.click(save);
          const rename = await request;
          assert.equal(await page.$eval(save, el => el.disabled && el.getAttribute('aria-busy') === 'true'), true);
          assert.equal(await page.$eval('#app', el => el.classList.contains('is-net')), false);
          assert.equal(await page.$eval('[data-wf-refresh]', el => el.dataset.state), 'idle');
          await rename.continue();
        } finally {
          await page.setRequestInterception(false);
          page.off('request', holdRename);
        }
      } else await page.click(save);
      await waitText(page, '.wf-run-task-name', initial[0]);
      assert.equal(await page.$eval('.wf-run-page', el => el.dataset.revision), '2');
      await page.click('[data-wf-close]');
      await waitText(page, group(1) + ' .sl-run-title', initial[0]);
      await page.waitForFunction(() => new Set([...document.querySelectorAll('.sl-run-date')].map(el => el.textContent)).size === 2);
      if (phone) await page.click('.sl-conversation-back');
      await page.click(row('ordinary'));
      await page.waitForFunction(selector => {
        const input = document.querySelector(selector);
        return (input?.value || input?.textContent || '').includes('保留普通会话的草稿');
      }, {}, editor);
      await page.waitForFunction(title => {
        const labels = [...document.querySelectorAll('.sl-message-workflow')].map(el => el.textContent);
        return labels.length === 2 && new Set(labels).size === 2 && labels.every(label => label.startsWith(title + ' › 调整界面 · '));
      }, {}, initial[0]);
      if (phone) await backToList();
      if (await page.$eval(all, el => el.getAttribute('aria-checked')) !== 'true') await page.click(all);

      await page.type(search, '记录窄屏滚动位置');
      await waitGroups([1]);
      await clearSearch();
      await waitGroups([0,1]);

      await page.type(search, '整理方案');
      await waitGroups([0,1]);
      await waitText(page, group(0) + ' .sl-run-match', '匹配步骤 整理方案');
      assert.equal(await page.$(row('task-title-0')), null);
      await clearSearch();

      await openRunConversation(0);
      const chat = '.sl-conversation[data-workflow-conversation="task-title-0"]';
      await waitText(page, chat + ' .sl-conversation-title', initial[0]);
      await waitText(page, chat + ' .sl-conversation-stage', '第 2/2 步 · 调整界面中');
      await waitText(page, chat + ' .sl-conversation-message.msg-assistant .bubble', '已整理本次方案。');
      assert.equal(await page.$(chat + ' :is(textarea,input,[contenteditable])'), null);
      assert.equal(await page.$eval(chat + ' .sl-conversation-feedback', el => getComputedStyle(el).display), 'none');
      const advance = (fixture, id) => {
        const summary = fixture.summaries.find(row => row.id === id);
        const run = fixture.runs.find(row => row.id === id);
        Object.assign(summary, { stepCount:3, currentStep:{ index:2, name:'评审', engine:'claude' }, revision:3,
          liveReplyVersion:'review-preview', replyId:'implemented', updatedAt:Date.now() });
        run.revision = 3;
        run.chatReplies.push(
          { id:'coding', role:'assistant', stage:'调整界面', body:'已完成调整。' },
          { id:'reviewing', role:'assistant', stage:'评审', body:'正在评审。' },
        );
      };
      if (phone) {
        advance(phoneFixture, 'task-title-0');
        phoneFixture.push();
      } else {
        await page.evaluate(fn => {
          const advance = new Function('return (' + fn + ')')();
          advance({ summaries:__responses.get_state.sessionWorkflowRuns, runs:__responses.workflow_runs }, 'task-title-0');
          __emitState();
        }, String(advance));
      }
      await waitText(page, chat + ' .sl-conversation-stage', '第 3/3 步 · 评审中');
      await page.waitForFunction(selector => [...document.querySelectorAll(selector + ' .sl-conversation-label')]
        .map(el => el.textContent).join('/') === '整理方案/调整界面/评审', {}, chat);
      assert.equal(await page.$$eval(group(0), rows => rows.length), 1);
      await screenshot(page, 'workflow-chat-header-' + client + '.png');

      const thread = chat + ' .sl-conversation-thread';
      const scrollTop = await page.$eval(thread, el => {
        el.style.maxHeight = '125px';
        el.scrollTop = 24;
        return el.scrollTop;
      });
      assert.ok(scrollTop > 0);
      await page.click(chat + ' .sl-conversation-details');
      await page.waitForSelector('.wf-run-page[data-revision="3"]', {visible:true});
      await page.click(phone ? '[data-wf-back]:not([hidden])' : '[data-wf-close]');
      await page.waitForSelector('#linger-workflows', {hidden:true});
      assert.equal(await page.$eval(thread, el => el.scrollTop), scrollTop);
      await page.$eval(thread, el => { el.style.maxHeight = ''; });

      if (phone) {
        await page.click('.sl-conversation-back');
        await page.waitForSelector('#list-screen:not([hidden])', {visible:true});
        await page.goForward();
        await waitText(page, chat + ' .sl-conversation-stage', '第 3/3 步 · 评审中');
        await page.click('.sl-conversation-back');
        await page.waitForSelector('#list-screen:not([hidden])', {visible:true});
      } else {
        await page.click('[aria-label="收起会话侧栏"]');
        await page.waitForSelector('.linger-ui-sidebar-mini [data-session-id="workflow:task-title-0"]');
        assert.equal(await page.$('.linger-ui-sidebar-mini [data-session-id="' + sessionId('task-title-0') + '"]'), null);
        await page.click('[aria-label="展开会话侧栏"]');
      }

      await page.evaluate(() => window.lingerWorkflows.open());
      if (phone) {
        const back = '[data-wf-back]:not([hidden])';
        if (await page.$(back)) await page.click(back);
      }
      await page.click(phone ? '.wf-phone-list .wf-nav-item' : '.wf-nav section:first-child .wf-nav-item');
      await page.type('.wf-brief textarea', '# 目标\n- 请帮我补齐手机留言交互。验证新消息提示。');
      const taskTitle = '.wf-brief input[name="taskTitle"]';
      assert.equal(await page.$eval(taskTitle, el => el.placeholder), '补齐手机留言交互');
      await page.type(taskTitle, '手机留言提示');
      await page.click('.wf-start');
      await waitText(page, '.wf-run-task-name', '手机留言提示');
      assert.match(await page.$eval('.wf-task-preview', el => el.textContent), /验证新消息提示/);
    });
  } finally {
    await context.close();
  }
}

async function desktop(browser, server) {
  const page = await browser.newPage();
  const row = '.linger-ui-sidebar__item[data-session-id]';
  const trigger = '.sl-search-desktop .sl-type-trigger';
  const batch = '.linger-ui-sidebar__batch-manage';
  const status = key => '.linger-ui-sidebar__status-chip[data-filter="' + key + '"]';
  await watch(page, async () => {
    await page.setViewport({width:1340,height:850,deviceScaleFactor:1.3});
    await page.goto('http://127.0.0.1:' + server.address().port, {waitUntil:'domcontentloaded'});
    await page.waitForSelector(trigger, {visible:true});
    await checkTypeTrigger(page, trigger, '全部类型', 30);
    if (await page.$eval(status('all'), el => el.getAttribute('aria-checked')) !== 'true') await page.click(status('all'));
    await waitRows(page,row,['ordinary','run','wait','unknown']);
    await waitText(page,status('all')+' .linger-ui-sidebar__status-chip-count','5');
    await page.click('button[aria-label="更多会话操作"]');
    const history = await page.waitForSelector('.linger-ui-sidebar-more-menu button:has(> .bx-history)', {visible:true});
    assert.deepEqual(await page.$$eval('.linger-ui-sidebar-more-menu button', buttons => buttons.map(button => button.innerText.trim())),
      ['归档与回收站', '中断进行中', '清空所有', '清理离线会话', '自动执行记录']);
    assert.equal(await history.evaluate(button => button.innerText.trim()), '自动执行记录');
    await history.press('Enter');
    const records = '.sl-record-dialog[open]';
    await waitText(page, records + ' h2', '自动执行记录');
    await waitText(page, records + ' .sl-record-body', '暂无自动执行记录');
    await page.keyboard.press('Escape');
    await page.waitForSelector(records, {hidden:true});

    await page.click('[data-workflow-run="' + workflowId + '"]');
    await waitText(page, '.sl-conversation-stage', '已完成');
    await waitRows(page,row,['ordinary','run','wait','unknown']);
    await screenshot(page,'desktop-list.png');
    const search = '.linger-ui-sidebar__search-input';
    await page.type(search,'专用');
    await waitRows(page,row,[]);
    await page.waitForSelector('[data-workflow-run="' + workflowId + '"]');
    await page.click('[aria-label="清空会话查询"]');
    await waitRows(page,row,['ordinary','run','wait','unknown']);
    await page.click(row + '[data-session-id="' + sessionId('ordinary') + '"] .linger-ui-sidebar__item-info');
    if (await page.$eval(status('all'), el => el.getAttribute('aria-checked')) !== 'true') await page.click(status('all'));
    await page.focus(trigger);
    await page.keyboard.press('ArrowDown');
    await page.waitForSelector('.sl-type-menu');
    await screenshot(page,'desktop-filter.png');
    await page.keyboard.press('Escape');
    assert.equal(await page.$eval(trigger, el => el === document.activeElement), true);
    await page.click(trigger);
    await page.keyboard.press('End');
    await page.keyboard.press('Enter');
    await waitRows(page,row,['run','wait']);
    await checkTypeTrigger(page, trigger, '含自动执行', 30);
    await waitText(page,status('all')+' .linger-ui-sidebar__status-chip-count','2');
    await waitText(page,status('waitingUser')+' .linger-ui-sidebar__status-chip-count','1');
    await page.click(status('waitingUser'));
    await waitRows(page,row,['wait']);
    await checkWaitingFilter(page, status('waitingUser'), '.linger-ui-sidebar__status-chip-label', '.linger-ui-sidebar__status-chip-count');
    await page.click('[aria-label="定位当前会话"]');
    await page.waitForFunction(selector => document.querySelector(selector)?.getAttribute('aria-label') === '会话类型：全部类型', {}, trigger);
    const narrow = await page.addStyleTag({content:narrowSidebarCss});
    assert.ok(await page.$eval('.linger-ui-sidebar__search-input', search => search.getBoundingClientRect().width > 28));
    assert.ok(await page.$eval(batch, button => {
      const bounds = button.closest('.linger-ui-sidebar__header').getBoundingClientRect();
      return [...button.parentElement.querySelectorAll('button')].every(control => {
        const rect = control.getBoundingClientRect();
        return rect.width >= 24 && rect.left >= bounds.left && rect.right <= bounds.right;
      });
    }), 'Title bar actions fit the narrow sidebar');
    await page.focus(batch);
    await page.keyboard.press('Enter');
    await page.waitForSelector('[aria-label="退出批量管理"]:focus');
    await page.waitForSelector('.linger-ui-sidebar__batch-bar');
    await page.keyboard.press('Enter');
    await page.waitForSelector(batch + ':focus');
    await narrow.evaluate(style => style.remove());
    await page.click('[aria-label="收起会话侧栏"]');
    await page.waitForSelector('.linger-ui-sidebar-mini [data-session-id="' + sessionId('ordinary') + '"]');
    assert.equal(await page.$(batch), null);
    await page.click('[aria-label="展开会话侧栏"]');
    await page.waitForSelector(trigger, {visible:true});

    // Cross-device delete and restore while the desktop is disconnected can
    // leave the same row and message bodies. The recycle version still retires
    // the original local intent before the queue watcher runs.
    const queued = sessionId('run');
    await page.evaluate(id => {
      const state = window.__responses.get_state;
      state.waitSnapshot.sessionFronts = { ...state.waitSnapshot.sessionFronts, [id]:{requestId:'parked', parked:true} };
      window.__emitState();
    }, queued);
    await page.waitForFunction(id => {
      const pinia = document.querySelector('#app').__vue_app__.config.globalProperties.$pinia;
      return [...pinia._s.values()].some(store => store.session_fronts?.[id]?.parked);
    }, {}, queued);
    await page.evaluate(id => {
      const pinia = document.querySelector('#app').__vue_app__.config.globalProperties.$pinia;
      const store = [...pinia._s.values()].find(candidate => candidate.enqueueAction);
      store.enqueueAction(id,{type:'text',draft:'old offline draft',deliveryId:'before-recycle'});
    }, queued);
    assert.equal(await page.evaluate(id => JSON.parse(localStorage.getItem('linger.desktopOutbox.v1'))[id]?.length, queued), 1);
    await page.evaluate(id => {
      const state = window.__responses.get_state;
      state.sessionRecycleVersions = { [id]:1 };
      delete state.waitSnapshot.sessionFronts[id];
      delete state.waitSnapshot.sessionRuntimeStatuses[id];
      window.__emitState();
    }, queued);
    await page.waitForFunction(id => !JSON.parse(localStorage.getItem('linger.desktopOutbox.v1') || '{}')[id]?.length, {}, queued);
    assert.equal(await page.evaluate(() => window.__calls.some(([name,args]) => name === 'submit_reply' && args.deliveryId === 'before-recycle')), false);
    await page.evaluate(id => {
      const pinia = document.querySelector('#app').__vue_app__.config.globalProperties.$pinia;
      const store = [...pinia._s.values()].find(candidate => candidate.enqueueAction);
      store.enqueueAction(id, {type:'text',draft:'new draft',deliveryId:'after-restore'});
    }, queued);
    await page.waitForFunction(() => window.__calls.some(([name,args]) => name === 'submit_reply'
      && args.deliveryId === 'after-restore' && args.expectedRecycleVersion === 1));

    const all = status('all');
    if (await page.$eval(all, el => el.getAttribute('aria-checked')) !== 'true') await page.click(all);
    await page.click(batch);
    await page.click(row + '[data-session-id="' + queued + '"] .linger-ui-sidebar__item-info');
    await clickButtonText(page, '.linger-ui-sidebar__batch-btn', '删除所选');
    await clickButtonText(page, 'button', '确认');
    await page.waitForSelector('.sl-blockers button', {visible:true});
    await page.click('.sl-blockers button');
    await page.waitForFunction(id => window.__responses.get_state.activeSessionId === id, {}, queued);
    await page.waitForSelector('.linger-ui-sidebar__batch-bar', {hidden:true});
  });
  await page.close();
}

async function phone(browser, fixture, width) {
  const context = await browser.createBrowserContext();
  const page = await context.newPage();
  const row = '#session-list .session-item';
  const trigger = '#session-type-trigger';
  const status = key => '#status-filter [data-status="' + key + '"]';
  await watch(page, async () => {
    await page.setViewport({width,height:844,isMobile:true,hasTouch:true,deviceScaleFactor:1.3});
    await page.evaluateOnNewDocument(() => {
      const scope = JSON.stringify([location.origin,'mixed','fixture']);
      for (const prefix of ['', 'linger.partition.' + scope + '.']) localStorage.setItem(prefix + 'linger.mobile.clientEngine.v1', 'chatgpt');
    });
    await page.goto('http://127.0.0.1:' + fixture.server.address().port + '/#k=mock', {waitUntil:'domcontentloaded'});
    await page.waitForSelector(trigger, {visible:true});
    await checkTypeTrigger(page, trigger, '全部类型', 44);
    await waitRows(page,row,['ordinary','run','wait','unknown']);
    await waitText(page,status('all')+' .status-chip-count','5');
    await page.waitForFunction(selector => {
      const button = document.querySelector(selector);
      const bounds = button?.getBoundingClientRect();
      return bounds?.width && button.contains(document.elementFromPoint(bounds.x + bounds.width / 2, bounds.y + bounds.height / 2));
    }, {}, trigger);
    await page.click('#session-type-trigger');
    await page.waitForSelector('#session-type-sheet[open]');
    await screenshot(page,'phone-'+width+'-filter.png');
    await page.click('#session-type-options [data-type="automation"]');
    await waitRows(page,row,['run','wait']);
    await checkTypeTrigger(page, trigger, '含自动执行', 44);
    await waitText(page,status('all')+' .status-chip-count','2');
    await page.click(status('waitingUser'));
    await waitRows(page,row,['wait']);
    await checkWaitingFilter(page, status('waitingUser'), '.status-chip-label', '.status-chip-count');
    await page.click(status('all'));
    await page.click('#session-type-trigger');
    await page.waitForSelector('#session-type-sheet[open]');
    await page.goBack();
    await page.waitForSelector('#session-type-sheet[open]', {hidden:true});
    await waitRows(page,row,['run','wait']);
    await page.click('#session-type-trigger');
    await page.click('#session-type-options [data-type="all"]');
    await waitRows(page,row,['ordinary','run','wait','unknown']);
    await page.waitForSelector('[data-workflow-run="' + workflowId + '"]');
    if (width === 390) {
      await screenshot(page,'phone-list.png');
      // Exercise the real workflow detail links against a desktop trash change.
      const id = sessionId('review');
      fixture.trash.set(id,fixture.live.get(id));
      fixture.live.delete(id);
      fixture.push();
      await waitRows(page,row,['ordinary','run','wait','unknown']);
      const workflowRow = '#session-list [data-workflow-run="' + workflowId + '"]';
      await page.$eval(workflowRow, button => button.click());
      await page.click('.sl-conversation-details');
      await page.waitForSelector('.sl-run-links');
      await page.click('.sl-run-links summary');
      const oldLink = '.sl-link-row[data-workflow-session="' + firstReview.id + '"] .wf-btn';
      await waitText(page, oldLink, '恢复会话');
      assert.equal(await page.$$eval('.sl-link-row', rows => new Set(rows.map(row => row.dataset.workflowSession)).size), 4);
      await page.$eval(oldLink, button => button.click());
      await waitText(page, oldLink, '打开会话');
      assert.equal(fixture.restores.at(-1), firstReview.id);
      fixture.trash.set(firstReview.id, fixture.live.get(firstReview.id));
      fixture.live.delete(firstReview.id);
      fixture.push();
      const restore = '.sl-link-row[data-workflow-session="' + id + '"] .wf-btn';
      await waitText(page,restore,'恢复会话');
      await page.$eval(restore, button => button.scrollIntoView({block:'center'}));
      await page.waitForFunction(selector => {
        const button = document.querySelector(selector);
        const rect = button?.getBoundingClientRect();
        return rect && button.contains(document.elementFromPoint(rect.x + rect.width/2, rect.y + rect.height/2));
      }, {}, restore);
      await page.click(restore);
      await waitText(page,restore,'打开会话').catch(error => {
        console.error({ restoreRequests: fixture.restores, restoredOnHost: fixture.live.has(id) });
        throw error;
      });
      assert.ok(fixture.live.has(id));
      await page.evaluate(() => window.lingerWorkflows.close());
      await page.waitForSelector('#linger-workflows[hidden]');
      await page.click('.sl-conversation-back');
      await page.waitForSelector('#list-screen:not([hidden])', {visible:true});
      await waitRows(page,row,['ordinary','run','wait','unknown']);
      await page.click('#list-tools-trigger');
      await page.click('#automation-history-button');
      await page.waitForSelector('.sl-record summary');
      await page.click('.sl-record summary');
      await waitText(page,'.sl-record-detail p','已保留上次检查结果');
      const autoLink = '.sl-record-detail .sl-link-control button';
      await waitText(page, autoLink, '打开会话');
      const goalSession = sessionId('wait');
      fixture.trash.set(goalSession, fixture.live.get(goalSession));
      fixture.live.delete(goalSession);
      fixture.push();
      await waitText(page, autoLink, '恢复会话');
      await page.click(autoLink);
      await waitText(page, autoLink, '打开会话');
      assert.ok(fixture.live.has(goalSession));
      await page.goBack();
      await page.waitForSelector('.sl-record-dialog[open]', {hidden:true});
      await page.click('#list-tools-trigger');
      await page.click('#select-btn');
      await page.click(row + '[data-session-id="' + sessionId('run') + '"]');
      await page.click(row + '[data-session-id="' + sessionId('wait') + '"]');
      await page.click(row + '[data-session-id="' + sessionId('unknown') + '"]');
      await page.click('#select-delete');
      await page.click('#select-delete');
      await page.waitForSelector('.sl-removal-dialog[open]');
      assert.ok(fixture.live.has(sessionId('run')) && fixture.live.has(sessionId('unknown')));
      assert.equal(await page.$eval('.sl-removal-review h2', el => el.textContent), '2 个会话暂时无法删除');
      assert.equal(await page.$$('.sl-removal-review li').then(items => items.length), 1);
      assert.equal(await page.$eval('.sl-removal-confirm', el => el.textContent), '移入回收站（1）');
      assert.ok(await page.$eval('.sl-removal-review', el => {
        const {left, right, top, bottom} = el.getBoundingClientRect();
        return left >= 12 && right <= innerWidth - 12 && top >= 12 && bottom <= innerHeight - 12
          && Math.abs(left - (innerWidth - right)) < 2;
      }));
      await page.click('.sl-removal-confirm');
      await page.waitForFunction(id => !document.querySelector('.session-item[data-session-id="' + id + '"]'), {}, sessionId('unknown'));
      assert.deepEqual(fixture.deletes.at(-1).sessionIds, [sessionId('unknown')]);
      assert.ok(fixture.live.has(sessionId('run')) && fixture.live.has(sessionId('wait')));
      // Restore the fixture before testing the narrower viewport.
      fixture.live.set(sessionId('unknown'), fixture.trash.get(sessionId('unknown')));
      fixture.trash.delete(sessionId('unknown'));

      const bot = {
        id:'grokbot-account-fixture', platform:'grok-bot', title:'Grok Bot fixture',
        messages:[{id:'private',role:'assistant',body:'Conversation in the previous Bot account',ts:now}],
        messageCount:1, lastTs:now, sessionList:{ordinary:true},
      };
      fixture.live.set(bot.id, bot);
      fixture.push();
      await page.waitForFunction(id => window.lingerOpenListSession(id), {}, bot.id);
      await page.waitForFunction(() => document.querySelector('#messages')?.textContent.includes('Conversation in the previous Bot account'));
      fixture.live.delete(bot.id);
      fixture.push();
      await page.waitForSelector('#chat-screen', {hidden:true});
      assert.equal(await page.$eval('#messages', el => el.textContent.includes('Conversation in the previous Bot account')), false);
    }
  });
  await context.close();
}

async function lifecycleDesktop(browser, server) {
  const page = await browser.newPage();
  const id = sessionId('ordinary');
  const trashId = sessionId('recycled');
  const sidebarRow = '.linger-ui-sidebar__item[data-session-id="' + id + '"]';
  const banner = '.linger-chatgpt-lifecycle-host';
  await watch(page, async () => {
    await page.setViewport({ width:1280, height:820 });
    await page.goto('http://127.0.0.1:' + server.address().port, { waitUntil:'domcontentloaded' });
    const all = await page.waitForSelector('.linger-ui-sidebar__status-chip[data-filter="all"]', { visible:true });
    if (await all.evaluate(el => el.getAttribute('aria-checked')) !== 'true') await all.click();
    await page.waitForSelector(sidebarRow);
    await page.evaluate((id, trashId) => {
      const frame = __responses.get_state;
      const row = frame.sessions.find(item => item.id === id);
      row.chatgptLifecycle = { state:'archived', revision:1 };
      const recycled = { ...row, id:trashId, title:'回收站测试会话', chatgptLifecycle:{ state:'active', revision:0 } };
      __responses.list_deleted_sessions = [{ ...recycled, deletedAt:Date.now() }];
      __responses.restore_session = true;
      frame.sessions.push(...Array.from({length:18}, (_, index) => ({
        ...row, id:'chatgpt-mixed-unavailable-' + index, title:'不可用会话 ' + index,
        workspace:'C:/fixture/' + 'long-workspace-path/'.repeat(12),
        chatgptLifecycle:{ state:'unavailable', revision:2 },
      })));
      const invoke = __TAURI_INTERNALS__.invoke;
      __TAURI_INTERNALS__.invoke = async (command, args) => {
        if (command === 'restore_session') {
          if (args?.id !== trashId) throw Error('incorrect recycle-bin restore request');
          frame.sessions.push(recycled);
          __responses.list_deleted_sessions = [];
          __emitState();
        }
        if (command !== 'chatgpt_session_lifecycle') return invoke(command, args);
        if (args?.sessionId !== id || args.action !== 'restore' || args.expectedRevision !== 1) throw Error('incorrect restore request');
        row.chatgptLifecycle = { state:'active', revision:1 };
        __emitState();
        return { ok:true, lifecycle:row.chatgptLifecycle };
      };
      __emitState();
    }, id, trashId);
    await page.waitForSelector(sidebarRow, { hidden:true });
    await page.waitForSelector(banner + ' button', { visible:true });
    const more = 'button[aria-label="更多会话操作"]';
    const openArchive = async () => {
      await page.click(more);
      await clickButtonText(page, '.linger-ui-sidebar-more-menu button', '归档与回收站');
    };
    await openArchive();
    const dialog = '.restore-session-modal';
    await page.waitForSelector(dialog, { visible:true });
    assert.deepEqual(await page.$$eval(dialog + ' .sl-lifecycle-section h3', headings => headings.map(el => el.textContent)), ['已归档', '不可用']);
    for (const [theme, width, height] of [['sageMist', 1280, 820], ['indigoCyan', 640, 440]]) {
      await page.setViewport({ width, height });
      await page.evaluate(theme => {
        __responses.get_state.settings.colorTheme = theme;
        __responses.get_local_settings.colorTheme = theme;
        __emitState();
      }, theme);
      await page.waitForFunction(theme => document.documentElement.dataset.lingerTheme === theme, {}, theme);
      const layout = await page.$eval(dialog, async el => {
        const animations = [...el.getAnimations(), ...el.parentElement.getAnimations()];
        await Promise.all(animations.map(animation => animation.finished));
        const { left, right, top, bottom } = el.getBoundingClientRect();
        const body = el.querySelector('.linger-ui-modal__body');
        const content = el.querySelector('.sl-lifecycle-content');
        const row = content.querySelector('.sl-lifecycle-row');
        const titleInset = row.firstElementChild.getBoundingClientRect().left - row.getBoundingClientRect().left;
        content.scrollTop = content.scrollHeight;
        return {
          bounds: { left, right, top, bottom, width:innerWidth, height:innerHeight },
          background: getComputedStyle(el).backgroundColor,
          centered: left >= 12 && top >= 12 && Math.abs(left + right - innerWidth) < 2
            && Math.abs(top + bottom - innerHeight) < 2,
          textFits: titleInset < 20 && content.scrollWidth <= content.clientWidth,
          listScrolls: content.scrollTop > 0 && body.scrollHeight <= body.clientHeight && !el.scrollTop,
        };
      });
      await page.$eval(dialog + ' .sl-lifecycle-content', el => { el.scrollTop = 0; });
      await screenshot(page, 'desktop-archive-' + theme + '.png');
      assert.match(layout.background, /^rgb\(/, 'Archive dialog must fully cover the underlying conversation');
      assert.ok(layout.centered && layout.textFits && layout.listScrolls, JSON.stringify({theme, ...layout}));
    }
    const archiveTab = '#session-archive-tab-archive';
    const trashTab = '#session-archive-tab-trash';
    await page.waitForSelector(archiveTab + ':focus');
    assert.equal(await page.evaluate(() => window.__calls.some(([command]) => command === 'list_deleted_sessions')), false);
    await page.keyboard.press('ArrowRight');
    await page.waitForSelector(trashTab + '[aria-selected="true"]:focus');
    await page.waitForSelector('#session-archive-panel-archive', { hidden:true });
    await waitText(page, '.restore-session__title', '回收站测试会话');
    const recycleSearch = '.restore-session__search input';
    await page.type(recycleSearch, trashId);
    await waitText(page, '.restore-session__id', trashId);
    await clickButtonText(page, dialog + ' button', '清空回收站');
    const confirmation = '.linger-ui-session-confirm-overlay';
    await page.waitForSelector(confirmation, { visible:true });
    await page.click(confirmation + ' .linger-ui-btn-sec');
    await page.waitForSelector(confirmation, { hidden:true });
    assert.equal(await page.evaluate(() => window.__calls.some(([command]) => command === 'clear_deleted_sessions')), false);
    await page.focus(recycleSearch);
    await page.keyboard.press('Enter');
    await page.waitForSelector(dialog, { hidden:true });
    await page.waitForSelector(more + ':focus');
    assert.equal(await page.evaluate(id => window.__calls.filter(([command, payload]) => command === 'restore_session' && payload.id === id).length, trashId), 1);
    await openArchive();
    await page.waitForSelector(archiveTab + ':focus');
    await page.keyboard.press('Escape');
    await page.waitForSelector(dialog, { hidden:true });
    await page.waitForSelector(more + ':focus');
    await openArchive();
    await page.click('[data-lifecycle-row="' + id + '"]');
    await page.waitForSelector(dialog, { hidden:true });
    await page.waitForSelector(banner + ' button', { visible:true });
    await page.click(banner + ' button');
    await page.waitForSelector(sidebarRow, { visible:true });
    await page.waitForSelector(banner + ' button', { hidden:true });
    const editor = '.linger-ui-composer__editable';
    await page.type(editor, 'Retain this desktop draft');
    const diff = {
      path: '/tmp/deleted-session-diff.js', name: 'deleted-session-diff.js',
      diffLines: [{ t:'-', s:'before' }, { t:'+', s:'DELETED_SESSION_DIFF_FIXTURE' }],
      diffBubble: { composerId:id, bubbleId:'fixture-diff', changePath:'deleted-session-diff.js' },
    };
    const showDiff = () => page.evaluate(detail => window.dispatchEvent(new CustomEvent('linger:view-file', {detail})), diff);
    await showDiff();
    await page.waitForFunction(() => document.querySelector('.file-viewer-drawer.visible')?.textContent.includes('DELETED_SESSION_DIFF_FIXTURE'));
    await page.evaluate(detail => {
      const invoke = window.__TAURI_INTERNALS__.invoke;
      window.__TAURI_INTERNALS__.invoke = (command, args) => {
        if (command === 'mirror_archive' && args?.kind === 'file' && args.composerId === detail.diffBubble.composerId) {
          return new Promise(resolve => { window.__resolvePendingDeletedDiff = resolve; });
        }
        return invoke(command, args);
      };
      window.dispatchEvent(new CustomEvent('linger:view-file', {detail}));
    }, diff);
    await page.waitForFunction(() => typeof window.__resolvePendingDeletedDiff === 'function');
    await page.evaluate(id => {
      const row = __responses.get_state.sessions.find(item => item.id === id);
      row.chatgptLifecycle = { state:'deleted', revision:2 };
      row.title = '已删除的 ChatGPT 会话';
      row.messages = [];
      __emitState();
    }, id);
    await page.waitForSelector(sidebarRow, { hidden:true });
    await waitText(page, banner + ' strong', '原会话已在 ChatGPT 删除');
    await page.waitForSelector('.file-viewer-drawer.visible', { hidden:true });
    await page.evaluate(async detail => {
      window.__resolvePendingDeletedDiff({ kind:'diff', lines:detail.diffLines });
      await new Promise(requestAnimationFrame);
    }, diff);
    assert.equal(await page.$eval('.file-viewer-drawer', el => el.textContent.includes('DELETED_SESSION_DIFF_FIXTURE')), false);
    await showDiff();
    assert.equal(await page.$('.file-viewer-drawer.visible'), null, 'a stale diff action cannot reopen a deleted session');
    assert.match(await page.$eval(editor, el => el.textContent), /Retain this desktop draft/);
    await page.click(banner + ' button');
    await page.waitForFunction(() => [...document.querySelectorAll('textarea')].some(el => el.value === 'Retain this desktop draft' && el.getClientRects().length));
    assert.equal(await page.evaluate(() => window.__calls.filter(([name]) => /^submit_reply/.test(name)).length), 0);

    await page.evaluate(() => localStorage.setItem('linger:client-engine', 'cursor'));
    await page.reload({ waitUntil:'domcontentloaded' });
    await page.waitForSelector(more, { visible:true });
    await page.click(more);
    await clickButtonText(page, '.linger-ui-sidebar-more-menu button', '回收站');
    await page.waitForSelector(recycleSearch + ':focus');
    assert.equal(await page.$(dialog + ' [role="tablist"]'), null);
    await waitText(page, '.restore-session__state span', '回收站暂无可恢复会话');
    await page.keyboard.press('Escape');
    await page.waitForSelector(dialog, { hidden:true });
    await page.waitForSelector(more + ':focus');
  });
  await page.close();
}

async function lifecyclePhone(browser, fixture) {
  const context = await browser.createBrowserContext();
  const page = await context.newPage();
  const id = sessionId('ordinary');
  const row = fixture.live.get(id);
  const sidebarRow = '#session-list .session-item[data-session-id="' + id + '"]';
  const archive = '#session-archive-page';
  const archived = sessionId('archive-example');
  const unavailable = sessionId('unavailable-example');
  fixture.live.set(archived, { ...row, id:archived, title:'可恢复的归档会话', chatgptLifecycle:{ state:'archived', revision:7 } });
  fixture.live.set(unavailable, { ...row, id:unavailable, title:'不可用会话记录', chatgptLifecycle:{ state:'unavailable', revision:2 } });
  const archiveRow = id => archive + ' [data-archive-session="' + id + '"]';
  const openArchive = async () => {
    await page.click('#list-tools-trigger');
    assert.deepEqual(await page.$$eval('.list-tools-menu > button:not([hidden])', buttons => buttons.map(button => button.textContent.trim())),
      ['批量选择', '自动执行记录', '归档与回收站']);
    assert.equal(await page.$eval('#list-stop-all', item => item.hidden), true);
    await page.click('#session-archive-button');
    await page.waitForSelector(archive + '[open]', { visible:true });
  };
  const returnedToList = () => page.waitForFunction(() => !document.querySelector('#session-archive-page').open
    && !history.state?.sessionListSheet && document.activeElement.id === 'list-tools-trigger');
  await watch(page, async () => {
    await page.setViewport({ width:390,height:844,isMobile:true,hasTouch:true,deviceScaleFactor:1.3 });
    await page.emulateMediaFeatures([{ name:'prefers-reduced-motion', value:'reduce' }]);
    await page.evaluateOnNewDocument(() => {
      const scope = JSON.stringify([location.origin,'mixed','fixture']);
      for (const prefix of ['', 'linger.partition.' + scope + '.']) localStorage.setItem(prefix + 'linger.mobile.clientEngine.v1', 'chatgpt');
      localStorage.setItem('linger.mobile.palette.v1', 'celadon');
    });
    await page.goto('http://127.0.0.1:' + fixture.server.address().port + '/#k=mock', { waitUntil:'domcontentloaded' });
    await page.waitForSelector(sidebarRow, { visible:true });
    await page.click('#compose-btn');
    await page.click('#workflow-launch');
    await page.waitForSelector('#linger-workflows:not([hidden])', { visible:true });
    await page.evaluate(() => window.lingerWorkflows.close());
    await page.waitForFunction(() => !history.state?.lingerCreateMode && !history.state?.lingerWorkflow);
    await page.type('#search', '讨论');
    await page.click('#status-filter [data-status="offline"]');
    assert.equal(await page.$eval('#groups-toggle', button => button.hidden), true);
    for (const width of [320,390]) {
      await page.setViewport({ width,height:844,isMobile:true,hasTouch:true,deviceScaleFactor:1.3 });
      if (width === 390) {
        await page.click('#list-tools-trigger');
        await screenshot(page,'phone-menu-390.png');
        await page.keyboard.press('Escape');
      }
      await openArchive();
      assert.equal(await page.$eval('#session-tab-archived', button => button.getAttribute('aria-selected')), 'true');
      await page.waitForSelector(archiveRow(archived), { visible:true });
      assert.equal(await page.$(archiveRow(unavailable)), null);
      assert.ok(await page.$eval(archive, dialog => {
        const box = dialog.getBoundingClientRect();
        const tabs = dialog.querySelector('[role="tablist"]');
        const active = tabs.querySelector('[aria-selected="true"]');
        return box.x === 0 && box.y === 0 && box.width === innerWidth && box.height === innerHeight
          && dialog.scrollWidth === dialog.clientWidth
          && getComputedStyle(tabs).backgroundColor !== getComputedStyle(active).backgroundColor
          && [...dialog.querySelectorAll('button')].filter(button => button.getClientRects().length).every(button => button.offsetHeight >= 44);
      }), 'Archive is a full-page layout with touch targets at ' + width + 'px');
      await screenshot(page,'phone-archive-' + width + '.png');
      if (width === 320) {
        await page.goBack();
        await returnedToList();
        assert.equal(await page.$eval('#search', input => input.value), '讨论');
      }
    }
    await page.click(archiveRow(archived) + ' .sl-dialog-button');
    await page.waitForSelector(archiveRow(archived), { hidden:true });
    assert.equal(fixture.live.get(archived).chatgptLifecycle.state, 'active', 'Restore uses the exact archived thread and revision');
    await page.focus('#session-tab-archived');
    await page.keyboard.press('ArrowRight');
    await page.waitForSelector(archiveRow(unavailable), { visible:true });
    await waitText(page, archiveRow(unavailable) + ' button', '查看历史');
    await screenshot(page,'phone-archive-unavailable.png');
    await page.click(archiveRow(unavailable) + ' button');
    await waitText(page, '#chatgpt-lifecycle strong', '暂时无法确认原会话');
    await page.click('#back-btn');
    await page.waitForSelector(sidebarRow, { visible:true });
    await openArchive();
    await page.click('#session-tab-trash');
    await waitText(page, archiveRow(firstReview.id) + ' button', '恢复会话');
    await screenshot(page,'phone-archive-trash.png');
    await page.click(archiveRow(firstReview.id) + ' button');
    await waitText(page, '#session-trash-items .session-archive-empty', '回收站为空');
    assert.equal(fixture.restores.at(-1), firstReview.id);
    await page.click('#session-archive-back');
    await returnedToList();
    assert.equal(await page.$eval('#search', input => input.value), '讨论');
    assert.equal(await page.$eval('#status-filter [aria-checked="true"]', button => button.dataset.status), 'offline');
    await page.click(sidebarRow);
    await page.waitForSelector('#input', { visible:true });
    await page.type('#input', 'Retain this phone draft');
    row.chatgptLifecycle = { state:'archived', revision:1 };
    fixture.push();
    await waitText(page, '#chatgpt-lifecycle strong', '此会话已在 ChatGPT 归档');
    assert.equal(await page.$eval('#send-btn', el => el.disabled), true);
    assert.equal(await page.$eval('#input', el => el.value), 'Retain this phone draft');
    await page.click('#chatgpt-lifecycle button');
    await page.waitForFunction(() => !document.querySelector('#send-btn').disabled);
    row.chatgptLifecycle = { state:'deleted', revision:2 };
    row.title = '已删除的 ChatGPT 会话';
    row.messages = [];
    row.messageCount = 0;
    fixture.push();
    await waitText(page, '#chatgpt-lifecycle strong', '原会话已在 ChatGPT 删除');
    assert.equal(await page.$eval('#send-btn', el => el.disabled), true);
    assert.doesNotMatch(await page.$eval('#messages', el => el.textContent), /会话列表行为与跨端恢复 fixture/);
    await page.click('#chatgpt-lifecycle button');
    await page.waitForSelector('#compose-grok-text', { visible:true });
    assert.equal(await page.$eval('#compose-grok-text', el => el.value), 'Retain this phone draft');
  });
  await context.close();
}

async function lifecycleMessages() {
  const vm = require('node:vm');
  const { randomUUID } = require('node:crypto');
  const source = fs.readFileSync(path.join(root, 'src-tauri/src/platforms/chatgpt_lifecycle_ui.js'), 'utf8');
  const listeners = new Set();
  const location = { origin:'app://codex' };
  const dispatch = data => {
    for (const listener of [...listeners]) listener({ source:window, origin:location.origin, data });
  };
  const window = {
    addEventListener: (_, fn) => listeners.add(fn),
    removeEventListener: (_, fn) => listeners.delete(fn),
    electronBridge: { sendMessageFromView: async envelope => {
      assert.equal(envelope.hostId, 'local');
      assert.equal(envelope.request.method, 'thread/unarchive');
      assert.equal(envelope.request.params.threadId, 'verified');
      dispatch({ type:'mcp-response', hostId:'local', message:{ id:envelope.request.id, result:{ thread:{ id:'verified' } } } });
    } },
  };
  const observe = vm.runInNewContext(source, { window, location, crypto:{ randomUUID }, setTimeout, clearTimeout });
  const first = await observe({});
  dispatch({ type:'mcp-notification', hostId:'other', method:'thread/deleted', params:{ threadId:'ignored' } });
  dispatch({ type:'mcp-notification', hostId:'local', method:'thread/closed', params:{ threadId:'ignored' } });
  dispatch({ type:'mcp-notification', hostId:'local', method:'thread/archived', params:{ threadId:'verified' } });
  dispatch({ type:'mcp-notification', hostId:'local', method:'thread/deleted', params:{ threadId:'verified' } });
  const second = await observe({});
  assert.equal(second.epoch, first.epoch);
  assert.equal(second.events.length, 2);
  assert.equal(second.events[0].method, 'thread/archived');
  assert.equal(second.events[1].method, 'thread/deleted');
  assert.equal((await observe({cursor:{epoch:second.epoch,seq:2}})).events.length, 0);
  assert.equal((await observe({restore:'verified'})).restored, true);

  const queueSource = fs.readFileSync(path.join(root, 'frontend/assets/linger-outbox-dispatch.js'), 'utf8');
  const queue = await import('data:text/javascript;base64,' + Buffer.from(queueSource).toString('base64'));
  const item = { deliveryId:'old', draft:'saved', lifecycleRevision:0 };
  const store = {
    sessions:[{ id:'chatgpt-test', chatgptLifecycle:{ state:'archived', revision:1 } }],
    outbox_by_session:{ 'chatgpt-test':[item] },
    persistOutboxChecked: () => true,
    submitReply: async () => { throw Error('automatic stale queue submission'); },
  };
  assert.equal(await queue.lingerDispatchQueuedSend(store, 'chatgpt-test'), false);
  store.sessions[0].chatgptLifecycle.state = 'active';
  assert.equal(await queue.lingerDispatchQueuedSend(store, 'chatgpt-test'), false);
  let writes = 0;
  store.submitReply = async (id, text, deliveryId, _, revision) => {
    assert.equal(id, 'chatgpt-test');
    assert.equal(text, 'saved');
    assert.equal(deliveryId, 'old');
    assert.equal(revision, 1);
    writes++;
    return true;
  };
  store.acknowledgeOutboxItem = () => { store.outbox_by_session['chatgpt-test'].shift(); return true; };
  assert.equal(await queue.lingerDispatchQueuedSend(store, 'chatgpt-test', undefined, true), true);
  assert.equal(writes, 1);
}

(async () => {
  if (screenshotDir) fs.mkdirSync(screenshotDir,{recursive:true});
  const desktopFixture = desktopServer();
  const phoneFixture = phoneServer(reviewPendingOnly ? reviewStatuses : lifecycleOnly ? { [sessionId('wait')]:statuses[sessionId('wait')] } : statuses);
  const servers = [desktopFixture,phoneFixture.server];
  let browser;
  try {
    await Promise.all(servers.map(server => new Promise(resolve => server.listen(0,'127.0.0.1',resolve))));
    browser = await puppeteer.launch({
      executablePath:process.env.CHROME_PATH || 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
      headless:true, windowsHide:true, args:['--no-first-run','--disable-gpu'],
    });
    if (lifecycleOnly) {
      await lifecycleMessages();
      await lifecycleDesktop(browser,desktopFixture);
      await lifecyclePhone(browser,phoneFixture);
      console.log('PASS: desktop and phone archive and restore, read-only tombstone and draft copy.');
      return;
    }
    if (reviewPendingOnly) {
      await checkReviewPending(browser, desktopFixture);
      await checkReviewPending(browser, phoneFixture.server, phoneFixture);
      console.log('PASS: desktop and phone count a single workflow during Review and keep the count when the project is collapsed.');
      return;
    }
    if (taskTitlesOnly) {
      await checkTaskTitles(browser, desktopFixture);
      await checkTaskTitles(browser, phoneFixture.server, phoneFixture);
      assert.equal(phoneFixture.workflowActions.find(action => action.action === 'start').taskTitle, '手机留言提示');
      console.log('PASS: workflow task titles, one conversation per run, stage updates, search, rename and start on desktop and phone.');
      return;
    }
    await desktop(browser,desktopFixture);
    await phone(browser,phoneFixture,390);
    await phone(browser,phoneFixture,320);
    console.log('PASS: desktop/phone filters, workflow retry links, cross-device recovery, stale desktop queue retirement and protected batch navigation.');
  } finally {
    if (browser) await browser.close();
    for (const stream of phoneFixture.streams) stream.end();
    await Promise.all(servers.map(server => {
      server.closeAllConnections();
      return new Promise(resolve => server.close(resolve));
    }));
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
