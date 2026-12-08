/* Manage existing independent tasks. New tasks use goal execution. */
(() => {
  'use strict';
  if (window.lingerAutonomous) return;
  const desktop = !!window.__TAURI_INTERNALS__?.invoke;
  const invoke = (name, args = {}) => window.__TAURI_INTERNALS__.invoke(name, args);
  const request = value => desktop ? invoke('dev_team_request', { request: value }) : window.lingerAutonomousRequest(value);
  const context = () => {
    if (desktop && window.lingerDesktopAutomation?.context()) return Promise.resolve(window.lingerDesktopAutomation.context());
    if (!desktop) return Promise.resolve(window.lingerAutonomousContext?.() || {});
    if (window.lingerAutonomousSelection && !document.querySelector('.linger-ui-main__session-title')) return Promise.resolve({});
    return invoke('dev_team_conversation_context',window.lingerAutonomousSelection ? {sessionId:window.lingerAutonomousSelection} : {});
  };
  const drafts = new Map();
  const activeBySession = new Map();
  let section, toggle, form, selector, taskSelect, requirementText, pendingNote, textarea, project, status, progress, send, controls, plan, planBody, planSignature = '', current = {}, latest = null, goals = [], selectedGoalId = '', busy = false, refreshing = false, opened = false, timer, openSequence=0, accountVersion=0;
  const el = (tag, cls, text) => { const node = document.createElement(tag); if (cls) node.className = cls; if (text != null) node.textContent = text; return node; };
  const button = (text, fn) => { const node = el('button', 'la-button', text); node.type = 'button'; node.addEventListener('click', fn); return node; };
  const operation = () => 'auto-' + crypto.randomUUID();
  const key = id => 'linger.autonomous.pending.' + (desktop ? '' : String(window.LingerMobileAccounts?.activeScope() || 'unbound') + '.') + id;
  const pending = id => { if (!desktop && window.LingerMobileAccounts) return window.LingerMobileAccounts.auxiliary.pending(id); try { return JSON.parse(localStorage.getItem(key(id)) || 'null'); } catch { return null; } };
  const persist = payload => !desktop && window.LingerMobileAccounts ? window.LingerMobileAccounts.auxiliary.persist(payload) : localStorage.setItem(key(payload.sessionId), JSON.stringify(payload));
  const clearPending = id => { if (!desktop && window.LingerMobileAccounts) { window.LingerMobileAccounts.auxiliary.clear(id); return; } try { localStorage.removeItem(key(id)); } catch {} };
  function message(error) {
    const value = String(error?.message || error);
    const labels = {team_amendment_not_active:'原任务已结束，补充文字已保留。新需求请使用「按目标执行」。',team_invalid_field:'要求过长或含有无效字符，请修改后提交。',team_requirement_revision_limit:'补充版本已达上限，新需求请使用「按目标执行」。',team_autonomous_workspace_required:'此任务尚未绑定项目，请先在电脑核对。',team_autonomous_session_missing:'当前会话已不存在，请重新选择。',team_integration_conflict:'项目文件已发生变化，成果已保留，尚未集成。',team_native_chatgpt_login_required:'请先在本机原生客户端登录 ChatGPT。',team_budget_exhausted:'执行预算已用尽，已保留成果和检查记录。'};
    return labels[value] || value;
  }
  function draftKey() { return (current.sessionId || '') + ':' + selectedGoalId; }
  function restoreDraft() {
    const held = pending(current.sessionId);
    textarea.value = held?.action === 'amendAutonomousGoal' && held.goalId === selectedGoalId ? held.supplement || '' : drafts.get(draftKey()) || '';
  }
  function chooseGoal(id) {
    if (busy) return;
    drafts.set(draftKey(), textarea.value); selectedGoalId = id;
    latest = goals.find(goal => goal.goalId === id) || null;
    status.textContent = ''; restoreDraft(); paint();
  }
  const canAmend = () => latest?.execution && !['completed','cancelled','stopping'].includes(latest.execution.status);
  function paintPlan() {
    const signature = JSON.stringify([latest?.goalId,latest?.requirementRevision,latest?.activeRequirementRevision,latest?.run,latest?.requirementHistory]);
    if (signature === planSignature) return; planSignature = signature; planBody.replaceChildren();
    plan.hidden = !latest;
    if (!latest) return;
    planBody.append(el('p','la-project','需求第 ' + (latest.requirementRevision || 1) + ' 版 · 当前计划第 ' + (latest.run?.planRevision || latest.activeRequirementRevision || 1) + ' 版'));
    const labels = {pending:'待执行',dispatching:'准备执行',running:'执行中',validating:'检查中',passed:'已通过',failed:'待修复',needsInput:'需要信息',cancelled:'已结束',reconciling:'核对中'};
    const list = el('ol','la-task-list');
    for (const task of latest.run?.tasks || []) list.append(el('li','', (labels[task.status] || task.status) + ' · ' + task.label));
    if (list.children.length) planBody.append(list); else planBody.append(el('p','','正在生成任务计划。'));
    if (latest.requirementHistory?.length > 1) {
      const history = el('details','la-history'); history.append(el('summary','','补充要求记录'));
      for (const item of latest.requirementHistory.slice(1)) history.append(el('p','','第 ' + item.revision + ' 版：' + item.text));
      planBody.append(history);
    }
    if (latest.run?.pendingDelivery || latest.run?.evidence?.length) {
      const result = el('details','la-results'); result.append(el('summary','','成果与验收记录'));
      const labels = {automated:'成果已自动集成到原项目',accepted:'成果已验收',pending:'成果待验收'};
      result.append(el('p','', labels[latest.run.deliveryStatus] || '成果与检查记录已保留'));
      for (const evidence of latest.run.evidence || []) result.append(el('p','',evidence));
      if (latest.run.pendingDelivery?.evidenceId) result.append(el('p','','验收记录：' + latest.run.pendingDelivery.evidenceId));
      planBody.append(result);
    }
  }
  function paint() {
    const job = latest?.execution, run = latest?.run;
    const active = job && ['queued', 'running', 'stopping'].includes(job.status) && !['automated', 'accepted'].includes(run?.deliveryStatus);
    const held = pending(current.sessionId), amendment = held?.action === 'amendAutonomousGoal' && held.goalId === selectedGoalId;
    project.textContent = current.workspace ? '项目：' + current.workspace : '当前会话的已有任务';
    const states = {queued:'待执行',running:'执行中',stopping:'停止中',completed:'已完成',cancelled:'已停止',blocked:'需处理',failed:'待修复'};
    const options = goals.map(goal => ({id:goal.goalId,text:(goal.run?.pauseRequested ? '已暂停' : states[goal.execution?.status] || '已有任务') + ' · ' + (goal.requirementHistory?.[0]?.text || goal.requirement || goal.goalId).slice(0,80)}));
    if (JSON.stringify(options) !== taskSelect.dataset.options) {
      taskSelect.replaceChildren(...options.map(value => { const option = el('option','',value.text); option.value = value.id; return option; }));
      taskSelect.dataset.options = JSON.stringify(options);
    }
    selector.hidden = goals.length < 2; taskSelect.value = selectedGoalId; taskSelect.disabled = busy;
    requirementText.hidden = !latest; requirementText.textContent = latest?.requirementHistory?.map(item => item.text).join('\n\n') || latest?.requirement || '';
    pendingNote.hidden = !held;
    pendingNote.querySelector('p').textContent = held?.action === 'submitAutonomousGoal' ? '有一条旧提交尚待核对。这里只查询受理记录，不重新创建任务。' : '有一条补充提交尚待核对，请在所属任务中核对原提交。';
    pendingNote.querySelector('pre').textContent = held?.requirement || held?.supplement || '';
    form.hidden = !canAmend() || !!held && !amendment;
    textarea.disabled = busy || !!held || job?.status === 'stopping';
    send.disabled = busy || !current.sessionId || !canAmend() || !!held && !amendment;
    send.setAttribute('aria-busy',String(busy));
    send.textContent = busy ? '正在核对提交…' : amendment ? '核对并恢复原补充' : '提交补充要求';
    progress.textContent = run?.deliveryStatus === 'automated' && job?.status === 'completed' ? '已完成，源码与检查结果已回到此会话。' : job ? (message(job.message) + (job.question ? '\n需要补充：' + job.question : '')) : '当前会话没有已有独立开发任务。新需求请使用「按目标执行」。';
    if (latest?.pendingRevision && ['queued','running'].includes(job?.status)) progress.textContent = '已接收第 ' + latest.requirementRevision + ' 版要求，正在收束第 ' + latest.activeRequirementRevision + ' 版执行并重新规划。';
    paintPlan();
    controls.replaceChildren();
    if (job && !['completed','cancelled'].includes(job.status)) {
      if (!run && job.status === 'blocked' && !job.question) controls.append(button('重新检查并执行', () => control('resume')));
      if (run && !run.pendingDelivery && job.status !== 'stopping') controls.append(button(run.pauseRequested ? '恢复执行' : '暂停执行', () => control(run.pauseRequested ? 'resume' : 'pause')));
      if (active || run) controls.append(button('停止任务', () => control('stop')));
    }
    for (const button of controls.children) button.disabled = busy;
  }
  async function refresh() {
    if (!opened || refreshing) return;
    refreshing = true; const version = accountVersion;
    try {
      const next = await context();
      if (version !== accountVersion || !opened) return;
      if (next.sessionId !== current.sessionId) {
        if (current.sessionId) drafts.set(draftKey(), textarea.value);
        current = next; latest = null; goals = []; selectedGoalId = ''; status.textContent = ''; textarea.value = '';
      } else if (next.workspace) current.workspace = next.workspace;
      const id = current.sessionId;
      if (id) {
        const data = await request({action:'getAutonomousGoals',sessionId:id});
        if (version !== accountVersion || current.sessionId !== id || !opened) return;
        goals = data.goals || [];
        const held = pending(id);
        if (held && data.goals?.some(goal => goal.operationId === held.operationId || goal.requirementHistory?.some(item => item.operationId === held.operationId))) { clearPending(id); if (textarea.value === (held.requirement || held.supplement)) textarea.value = ''; }
        latest = goals.find(goal => goal.goalId === selectedGoalId) || goals.find(goal => goal.goalId === held?.goalId || goal.operationId === held?.operationId) || goals[0] || null;
        const selected = latest?.goalId || '';
        if (selected !== selectedGoalId) { selectedGoalId = selected; restoreDraft(); }
      }
      paint();
    } catch (error) { if (version === accountVersion && opened) status.textContent = '读取任务失败：' + message(error); }
    finally { if (version === accountVersion) refreshing = false; }
  }
  async function submit(event) {
    event?.preventDefault();
    if (busy || !current.sessionId) return;
    const held = pending(current.sessionId);
    if (held && (held.action !== 'amendAutonomousGoal' || held.goalId !== selectedGoalId)) { await refresh(); return; }
    if (!canAmend()) { status.textContent = '原任务已结束。新需求请使用「按目标执行」。'; return; }
    const text = textarea.value.trim();
    if (!held && !text) { status.textContent = '写下需要完成的需求。'; textarea.focus(); return; }
    if (!held && canAmend() && new TextEncoder().encode(text).length > 8000) {status.textContent = '本次补充过长，请精简后提交（最多 8000 字节）。';textarea.focus();return;}
    const payload = held || {action:'amendAutonomousGoal',operationId:operation(),sessionId:current.sessionId,goalId:latest.goalId,expectedRequirementRevision:latest.requirementRevision || 1,supplement:text};
    const id = payload.sessionId, version = accountVersion;
    busy = true; status.textContent = ''; paint();
    try {
      // Persist exact intent before crossing IPC/HTTP; retry always retains its identity.
      await persist(payload);
      const result = await request(payload);
      if (version !== accountVersion) return;
      clearPending(id);
      if (current.sessionId === id && selectedGoalId === payload.goalId) { latest = result; textarea.value = ''; drafts.delete(draftKey()); status.textContent = ''; window.lingerInteractions?.notify('补充要求已保存，将在写入收束后重新规划并验证。', 'success', {surface:section}); }
    } catch (error) {
      if (version === accountVersion && current.sessionId === id && selectedGoalId === payload.goalId) {
        if (String(error?.message || error).includes('team_requirement_revision_conflict')) { clearPending(id); textarea.value = payload.supplement || text; await refresh(); status.textContent = '另一条补充要求已先保存。你的文字已保留，请按最新版本重新提交。'; }
        else if (payload.action === 'amendAutonomousGoal' && ['team_amendment_not_active','team_invalid_field','team_requirement_revision_limit'].includes(String(error?.message || error))) {clearPending(id);textarea.value = payload.supplement;await refresh();status.textContent = message(error);}
        else status.textContent = '提交尚未确认：' + message(error) + '。再次操作将核对同一条需求。';
      }
    }
    finally { if (version === accountVersion) { busy = false; paint(); } }
  }
  async function control(action) {
    if (busy || !latest) return;
    const id = current.sessionId, goalId = latest.goalId, version = accountVersion;
    busy = true; paint();
    try { await request({action:'controlAutonomousGoal',operationId:operation(),sessionId:id,goalId,control:action}); if (version === accountVersion && id === current.sessionId) { status.textContent = ''; window.lingerInteractions?.notify('控制请求已受理，正在核对后台状态。', 'success', {surface:section}); } }
    catch (error) { if (version === accountVersion && id === current.sessionId) status.textContent = message(error); }
    finally { if (version === accountVersion) { busy = false; await refresh(); paint(); } }
  }
  function close() { openSequence++;opened = false; clearInterval(timer); if (section) section.hidden = true; toggle?.setAttribute('aria-expanded','false'); }
  async function open(options={}) { mount(); if (!section) return; const sequence=++openSequence;opened = true; section.hidden = false; toggle.setAttribute('aria-expanded','true'); await refresh();if(!opened||sequence!==openSequence)return; clearInterval(timer); timer = setInterval(refresh, 2000);if(options.focus!==false) (form.hidden ? toggle : textarea).focus(); }
  function mount() {
    const header = document.querySelector(desktop ? '.linger-ui-main__header' : '#chat-screen > .topbar');
    if (!header) return;
    if (toggle?.isConnected) return;
    const retainedText = textarea?.value || ''; section?.remove();
    toggle = button('已有独立开发任务', () => opened ? close() : open()); toggle.classList.add('la-toggle'); toggle.setAttribute('aria-expanded','false'); toggle.setAttribute('aria-controls','linger-autonomous'); header.append(toggle);
    section = el('section','la-panel'); section.id = 'linger-autonomous'; section.hidden = !opened; section.setAttribute('aria-label','已有独立开发任务'); toggle.setAttribute('aria-expanded',String(opened));
    const heading = el('div','la-heading'); heading.append(el('strong','', '已有独立开发任务'),button('收起',close));
    project = el('p','la-project');
    selector = el('label','la-label la-selector'); selector.append(el('span','','选择已有任务')); taskSelect = el('select','la-task-select'); taskSelect.addEventListener('change',()=>chooseGoal(taskSelect.value)); selector.append(taskSelect);
    requirementText = el('p','la-requirement'); requirementText.hidden = true;
    pendingNote = el('details','la-pending'); pendingNote.hidden = true; pendingNote.append(el('summary','','原提交记录（待核对）'),el('p'),el('pre'),button('核对原提交',refresh));
    const label = el('label','la-label'); textarea = el('textarea','la-input'); textarea.rows = 3; textarea.maxLength = 8000; textarea.value = retainedText; textarea.placeholder = '仅补充当前已有任务的要求'; label.append(el('span','','补充已有任务'),textarea);
    form = el('form','la-form'); form.hidden = true; form.addEventListener('submit',submit); send = el('button','la-button la-primary','提交补充要求'); send.type = 'submit'; form.append(label,send);
    progress = el('p','la-progress'); progress.setAttribute('role','status'); status = el('p','la-error'); status.setAttribute('role','status'); controls = el('div','la-controls');
    plan = el('details','la-plan'); plan.hidden = true; plan.append(el('summary','','任务计划')); planBody = el('div','la-plan-body'); plan.append(planBody); planSignature = '';
    section.append(heading,el('p','la-description','仅管理已有任务；新需求请使用「按目标执行」。'),project,selector,requirementText,progress,controls,plan,form,pendingNote,status); header.after(section); paint();
  }
  new MutationObserver(() => { if (!toggle?.isConnected) mount(); }).observe(document.documentElement,{childList:true,subtree:true});
  mount(); window.lingerAutonomous = {open,close,refresh,
    hasActive: id => activeBySession.get(id) === true,
    async checkActive(id) {
      const version = accountVersion;
      try {
        const data = await request({ action:'getAutonomousGoals', sessionId:id });
        if (version === accountVersion) activeBySession.set(id, (data.goals || []).some(goal =>
          goal.execution && !['completed','cancelled','failed'].includes(goal.execution.status)));
      } catch {}
    },
    prepareAccountSwitch:()=>!busy&&!refreshing&&(!textarea?.value.trim()&&![...drafts.values()].some(text=>text.trim())||window.confirm('已有任务有未提交的补充，放弃此内容并切换账号？')),
    resetAccount(){if(desktop)return;accountVersion++;close();drafts.clear();activeBySession.clear();current={};latest=null;goals=[];selectedGoalId='';busy=false;refreshing=false;if(textarea)textarea.value='';section?.remove();toggle?.remove();},
  };
})();
