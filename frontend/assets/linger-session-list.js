/* The desktop and phone lists share the same session and workflow projection. */
(() => {
  const options = [
    { value: 'all', label: '全部类型' },
    { value: 'ordinary', label: '普通聊天' },
    { value: 'workflow', label: '参与工作流' },
    { value: 'automation', label: '含自动执行' },
  ];
  const labels = Object.fromEntries(options.map(option => [option.value, option.label]));

  function clientGroup(groups, id) {
    return groups?.find(group => group.id === id || group.engines.includes(id));
  }

  function clientPickerGroups(groups) {
    if (!groups?.length) return null;
    const vendors = new Map();
    for (const group of groups) {
      const vendor = group.vendor;
      const entry = vendors.get(vendor) || { vendor, label: vendor, items: [] };
      entry.items.push({ value: group.id, label: group.name, kind: group.defaultKind === 'cli' ? 'CLI' : '桌面端' });
      vendors.set(vendor, entry);
    }
    return [...vendors.values()];
  }
  const workflowStatus = {
    running: '运行中', paused: '已暂停', needs_input: '需要处理', needs_reconcile: '待核对',
    stopping: '正在停止', stopped: '已停止', succeeded: '已完成', failed: '失败',
  };
  const repairStatuses = {
    awaiting_takeover: { kind: 'waitingUser', label: '评审待修复' },
    choose_target: { kind: 'waitingUser', label: '待选编码步骤' },
    ready: { kind: 'waitingUser', label: '评审待修复' },
    changes_requested: { kind: 'waitingUser', label: '评审待修复' },
    blocked: { kind: 'waitingUser', label: '待补充证据' },
    review_evidence: { kind: 'waitingUser', label: '待补充证据' },
    needs_input: { kind: 'waitingUser', label: '待补充信息' },
    needs_reconcile: { kind: 'waitingUser', label: '待核对' },
    paused: { kind: 'waitingUser', label: '已暂停' },
    stopped: { kind: 'waitingUser', label: '修复已暂停' },
    repairing: { kind: 'replying', label: '正在修复' },
    reviewing: { kind: 'replying', label: '正在复审' },
    stopping: { kind: 'replying', label: '正在停止' },
  };

  // Workflow activity belongs to the list. Sending and stopping still use the live client state.
  function repairStatus(session, runtimeKind) {
    const repair = repairStatuses[session?.sessionList?.repairStage];
    if (!repair || runtimeKind === 'replying' && repair.kind !== 'replying') return null;
    return repair;
  }

  function isRepairChat(repair, id) {
    return !!id && (repair?.sessionId === id || repair?.reviewSessionId === id);
  }

  const pendingAnswerKey = id => 'linger.workflow.pending-answer.' + id;

  function pinChatAnswer(storage, id, run, text) {
    if (!id || !storage) return;
    if (text != null) save(storage, pendingAnswerKey(id), { id:run.id, repairChat:run.repairChat, pendingText:text });
    else {
      const pending = read(storage, pendingAnswerKey(id), null);
      if (pending?.id === run.id && pending.repairChat?.revision === run.repairChat.revision) {
        try { storage.removeItem(pendingAnswerKey(id)); } catch { /* private browsing */ }
      }
    }
  }

  function chatQuestion(runs, id, storage, text) {
    const question = runs?.find(({repairChat}) => isRepairChat(repairChat, id) && repairChat.stage === 'needs_input');
    const pending = id && storage && read(storage, pendingAnswerKey(id), null);
    if (!pending?.repairChat) return question;
    if (question?.id === pending.id && question.repairChat.revision === pending.repairChat.revision) return pending;
    // Once the question changes, a retry may only check its receipt.
    if (question || String(text ?? '').trim() === pending.pendingText) return { ...pending, receiptOnly:true };
    pinChatAnswer(storage, id, pending, null);
  }
  const runIndexes = new WeakMap();
  const searchText = value => String(value ?? '').trim().replace(/\s+/g, ' ').toLowerCase();
  const startTime = new Intl.DateTimeFormat('zh-CN', {
    month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', second: '2-digit', hourCycle: 'h23',
  });

  function normalize(value) {
    return Object.hasOwn(labels, value) ? value : 'all';
  }

  function matches(session, type) {
    return type === 'all' || session.sessionList?.[type] === true;
  }

  function scoped(rows, type) {
    return type === 'all' ? rows : rows.filter(row => matches(row, type));
  }

  function visibleChats(rows) {
    return rows.filter(row => !row.sessionList?.workflowOrigin && !row.sessionList?.workflowStepSeed);
  }

  function listKind(session, kind) {
    return session.workflowRun ? session.workflowKind : kind;
  }

  function statusCounts(rows, kindOf, isUnread = () => false) {
    const counts = { all: rows.length, unread: 0, waitingUser: 0, replying: 0, offline: 0, idle: 0, online: 0 };
    for (const session of rows) {
      if (isUnread(session)) counts.unread++;
      const kind = listKind(session, kindOf(session));
      if (Object.hasOwn(counts, kind)) counts[kind]++;
    }
    return counts;
  }

  function read(storage, key, fallback) {
    try { return JSON.parse(storage.getItem(key)) ?? fallback; } catch { return fallback; }
  }

  function save(storage, key, value) {
    try { storage.setItem(key, JSON.stringify(value)); } catch { /* private browsing */ }
  }

  function badge(row) {
    const meta = row.sessionList;
    if (meta?.automationLabel) {
      return { label: meta.automationLabel, tone: /等你|需要|暂停|预算/.test(meta.automationLabel) ? 'attention' : 'automation' };
    }
    return meta?.workflow && !meta.workflowOrigin ? { label: '关联工作流', tone: 'workflow' } : null;
  }

  function workflowSearchMatch(run, query) {
    const term = searchText(query);
    if (!term) return {};
    if ([run.title, run.templateName, run.requirement, run.workspace, run.id].some(value => searchText(value).includes(term))) return {};
    const step = (run.stepNames || []).find(name => searchText(name).includes(term))
      || (run.steps || []).find(step => [step.name, step.title].some(value => searchText(value).includes(term)))?.name;
    if (step) return { step };
    return null;
  }

  function runReadState(storage, key) {
    let stored = read(storage, key, null);
    if (!Number.isFinite(stored?.since) || !stored?.seen || typeof stored.seen !== 'object') {
      stored = { since: Date.now(), seen: {} };
      save(storage, key, stored);
    }
    return {
      unread(run) {
        return Boolean(run.replyId && stored.seen[run.id] !== run.replyId &&
          (Object.hasOwn(stored.seen, run.id) || run.updatedAt >= stored.since));
      },
      see(run) {
        if (!run.replyId || stored.seen[run.id] === run.replyId) return false;
        stored.seen[run.id] = run.replyId;
        save(storage, key, stored);
        return true;
      },
    };
  }

  function workflowIndex(runs) {
    if (!Array.isArray(runs)) return null;
    if (!runIndexes.has(runs)) {
      const byId = new Map(), byDispatch = new Map(), dispatchedBySession = new Map();
      for (const run of runs) {
        byId.set(run.id, run);
        for (const dispatch of run.dispatches || []) {
          byDispatch.set(dispatch.id, { run, dispatch });
          if (!dispatchedBySession.has(dispatch.sessionId)) dispatchedBySession.set(dispatch.sessionId, new Set());
          dispatchedBySession.get(dispatch.sessionId).add(run);
        }
      }
      runIndexes.set(runs, { byId, byDispatch, dispatchedBySession });
    }
    return runIndexes.get(runs);
  }

  function sessionWorkflow(session, runs) {
    const origin = session?.sessionList?.workflowOrigin;
    if (!origin) return null;
    const run = workflowIndex(runs)?.byId.get(origin);
    if (!run) return null;
    const stepName = run.steps?.find(step => step.sessionId === session.id)?.name ||
      run.dispatches?.findLast(dispatch => dispatch.sessionId === session.id)?.stepName;
    return { title: run.title, stepName };
  }

  function messageWorkflowLabel(message, session, runs) {
    const id = message.workflowDispatchId || message.workflowResultDispatchId;
    if (!id || !session) return '';
    const index = workflowIndex(runs);
    const entry = index?.byDispatch.get(id);
    if (!entry || entry.dispatch.sessionId !== session.id || entry.run.id === session.sessionList?.workflowOrigin) return '';
    const peers = [...index.dispatchedBySession.get(session.id)].filter(run => searchText(run.title) === searchText(entry.run.title));
    const date = duplicateRunDate(entry.run, peers);
    const label = [entry.run.title, entry.dispatch.stepName].filter(Boolean).join(' › ');
    return date ? label + ' · ' + date : label;
  }

  function duplicateRunDate(run, peers) {
    if (peers.length <= 1 || !(run.createdAt > 0)) return '';
    const date = startTime.format(run.createdAt);
    const second = Math.floor(run.createdAt / 1000);
    const sameSecond = peers.some(peer => peer.id !== run.id && Math.floor(peer.createdAt / 1000) === second);
    return sameSecond ? date + '.' + String(run.createdAt % 1000).padStart(3, '0') : date;
  }

  function runPhase(run) {
    const step = run.currentStep;
    const stage = run.repairChat?.stage;
    const repair = repairStatuses[stage];
    const status = repair?.label || ({passed:'复审通过', closed:'已结束跟进'}[stage] || workflowStatus[run.status]) || '待执行';
    const kind = repair?.kind || ({ running: 'replying', stopping: 'replying', needs_input: 'waitingUser',
      needs_reconcile: 'waitingUser' })[run.status] || 'offline';
    const statusTone = kind === 'waitingUser' ? 'needs_input' : run.status;
    if (!step || run.status === 'succeeded') return { text: status, status, statusTone, kind };
    const progress = `第 ${step.index + 1}/${run.stepCount} 步`;
    let stepStatus = [step.name, status].filter(Boolean).join(' · ');
    if (step.name && !repair && run.status === 'running') stepStatus = /中$/.test(step.name) ? step.name : step.name + '中';
    if (step.name && (!repair || stage === 'needs_input') && run.status === 'needs_input') stepStatus = step.name + '待补充';
    return { text: progress + ' · ' + stepStatus, status, statusTone, kind };
  }

  // Display-only rows share grouping and sorting with ordinary chats. Their ids
  // stay out of the session store, composer, and bulk operations.
  function workflowRows(runs, isUnread = () => false) {
    const rows = [];
    const peers = new Map();
    for (const run of runs || []) {
      const engine = run.listEngine || run.steps?.[0]?.engine;
      if (!engine) continue;
      const key = JSON.stringify([engine, searchText(run.title)]);
      if (!peers.has(key)) peers.set(key, []);
      const group = peers.get(key);
      group.push(run);
      const phase = runPhase(run);
      rows.push({
        id: 'workflow:' + run.id, workflowRun: run, title: run.title, platform: engine,
        workspace: run.workspace, projectWorkspace: run.workspace || '', workspace_source: 'authoritative',
        lastTs: run.updatedAt || run.createdAt,
        pinned: run.pinned, sessionList: { workflow: true },
        workflowKind: phase.kind, workflowPhase: phase, workflowUnread: isUnread(run),
        peers: group,
      });
    }
    for (const row of rows) {
      row.workflowDate = duplicateRunDate(row.workflowRun, row.peers);
      delete row.peers;
    }
    return rows;
  }

  function node(tag, className, text) {
    const el = document.createElement(tag);
    if (className) el.className = className;
    if (text) el.textContent = text;
    return el;
  }

  function menuItems(container, current, select) {
    container.replaceChildren();
    for (const option of options) {
      const button = node('button', 'sl-type-option');
      button.type = 'button';
      button.dataset.type = option.value;
      button.setAttribute('role', 'menuitemradio');
      button.setAttribute('aria-checked', String(option.value === current));
      button.append(node('span', '', option.label));
      if (option.value === current) button.append(node('span', 'sl-check', '✓'));
      button.addEventListener('click', () => select(option.value));
      container.append(button);
    }
  }

  let closeMenu;
  function openMenu(trigger, current, select) {
    const wasOpen = trigger.getAttribute('aria-expanded') === 'true';
    closeMenu?.(false);
    if (wasOpen) return;
    const menu = node('div', 'sl-type-menu');
    menu.setAttribute('role', 'menu');
    menu.setAttribute('aria-label', '会话类型');
    const life = new AbortController();
    const close = (focus = true) => {
      life.abort();
      menu.remove();
      trigger.setAttribute('aria-expanded', 'false');
      if (focus && trigger.isConnected) trigger.focus({ preventScroll: true });
      closeMenu = null;
    };
    closeMenu = close;
    menuItems(menu, current, value => { close(); select(value); });
    document.body.append(menu);
    trigger.setAttribute('aria-expanded', 'true');
    const bounds = trigger.getBoundingClientRect();
    const width = menu.offsetWidth;
    menu.style.left = Math.max(6, Math.min(bounds.right - width, innerWidth - width - 6)) + 'px';
    menu.style.top = Math.max(6, Math.min(bounds.bottom + 5, innerHeight - menu.offsetHeight - 6)) + 'px';
    menu.querySelector('[aria-checked="true"]')?.focus({ preventScroll: true });
    const signal = life.signal;
    document.addEventListener('pointerdown', event => {
      if (!menu.contains(event.target) && !trigger.contains(event.target)) close(false);
    }, { signal });
    window.addEventListener('resize', () => close(false), { signal });
    menu.addEventListener('keydown', event => {
      if (event.key === 'Escape' || event.key === 'Tab') {
        if (event.key === 'Escape') { event.preventDefault(); event.stopPropagation(); }
        close();
        return;
      }
      const items = [...menu.querySelectorAll('button')];
      const index = items.indexOf(document.activeElement);
      switch (event.key) {
        case 'ArrowDown': items[(index + 1) % items.length].focus(); break;
        case 'ArrowUp': items[(index + items.length - 1) % items.length].focus(); break;
        case 'Home': items[0].focus(); break;
        case 'End': items.at(-1).focus(); break;
        default: return;
      }
      event.preventDefault();
    }, { signal });
  }

  function reviewDeletion(blocked, remaining, openBlocker) {
    const dialog = node('dialog', 'sl-removal-dialog sl-removal-review');
    const count = new Set(blocked.map(block => block.sessionId)).size;
    const title = node('h2', '', `${count} 个会话暂时无法删除`);
    title.id = 'sl-removal-heading';
    dialog.setAttribute('aria-labelledby', title.id);
    const summary = node('p', 'sl-removal-summary', remaining
      ? `可将其余 ${remaining} 个会话移入回收站，之后仍可恢复。`
      : '请处理下方的占用后再试。');
    summary.id = 'sl-removal-summary';
    dialog.setAttribute('aria-describedby', summary.id);

    const list = node('ul', 'sl-blockers');
    const reasons = {
      workflow: '工作流仍在占用',
      review: '评审仍待处理',
      automation: '自动执行仍在占用',
      schedule: '定时或事件规则仍在启用',
      legacy: '仍有操作待处理，请检查原会话',
      delivery: '当前操作尚未结束，请稍后重试',
    };
    const otherAccounts = new Set();
    for (const block of blocked) {
      if (block.kind === 'account') {
        otherAccounts.add(block.sessionId);
        continue;
      }
      const item = node('li');
      item.append(node('span', 'sl-blocker-title', block.title), node('span', 'sl-blocker-reason', reasons[block.kind]));
      if (block.executionId || block.kind === 'legacy') {
        const go = node('button', 'sl-dialog-button', block.kind === 'legacy' ? '打开会话' : '查看');
        go.addEventListener('click', () => { dialog.close('handled'); openBlocker(block); });
        item.append(go);
      }
      list.append(item);
    }
    if (otherAccounts.size) {
      const item = node('li');
      item.append(node('span', 'sl-blocker-title', `${otherAccounts.size} 个会话有关联执行或规则`),
        node('span', 'sl-blocker-reason', '请确认桌面端已登录关联的 ChatGPT 账号，再处理占用。'));
      list.append(item);
    }
    const actions = node('div', 'sl-dialog-actions');
    const cancel = node('button', 'sl-dialog-button', remaining ? '取消' : '关闭');
    cancel.autofocus = true;
    cancel.addEventListener('click', () => dialog.close('cancel'));
    actions.append(cancel);
    if (remaining) {
      const remove = node('button', 'sl-dialog-button sl-removal-confirm', `移入回收站（${remaining}）`);
      remove.addEventListener('click', () => dialog.close('remaining'));
      actions.append(remove);
    }
    dialog.append(title, summary, list, actions);
    document.body.append(dialog);
    dialog.showModal();
    return new Promise(resolve => dialog.addEventListener('close', () => {
      const confirmed = dialog.returnValue === 'remaining';
      dialog.remove();
      resolve(confirmed);
    }, { once: true }));
  }

  const desktop = !!window.__TAURI_INTERNALS__?.invoke;
  const host = (command, args, path, options) => desktop
    ? window.__TAURI_INTERNALS__.invoke(command, args)
    : window.lingerMobileApi(path, args, options);

  function createWorkflowConversation(root, { back, openDetails }) {
    root.classList.add('sl-conversation');
    async function pendingAction(button, work) {
      if (button.getAttribute('aria-disabled') === 'true') return;
      button.setAttribute('aria-disabled', 'true');
      window.lingerInteractions?.busy(button, true);
      try { return await work(); }
      finally {
        window.lingerInteractions?.busy(button, false);
        button.removeAttribute('aria-disabled');
      }
    }
    const header = node('header', 'sl-conversation-head');
    if (back) {
      const button = node('button', 'sl-conversation-back', '‹');
      button.type = 'button';
      button.setAttribute('aria-label', '返回会话列表');
      button.onclick = back;
      header.append(button);
    }
    const heading = node('div', 'sl-conversation-heading');
    const title = node('h1', 'sl-conversation-title');
    title.tabIndex = -1;
    const stage = node('div', 'sl-conversation-stage');
    stage.setAttribute('role', 'status');
    heading.append(title, stage);
    const details = node('button', 'sl-conversation-details', '工作流详情');
    details.type = 'button';
    details.onclick = () => { if (run) return pendingAction(details, () => openDetails(run.id)); };
    header.append(heading, details);

    const thread = node('div', 'sl-conversation-thread');
    thread.setAttribute('role', 'region');
    thread.setAttribute('aria-label', '会话消息');
    thread.tabIndex = 0;
    const messages = node('div', 'sl-conversation-messages');
    thread.append(messages);
    const feedback = node('div', 'sl-conversation-feedback');
    feedback.setAttribute('role', 'status');
    const notice = node('span', '');
    const retry = node('button', 'sl-dialog-button', '重试');
    retry.type = 'button';
    retry.onclick = () => pendingAction(retry, () => update(run, true));
    feedback.append(notice, retry);
    feedback.hidden = true;
    root.replaceChildren(header, thread, feedback);

    let run = null, requested = '', pending = null, rendered = new Map(), revision = 0;
    const position = () => thread.scrollHeight - thread.clientHeight - thread.scrollTop;
    const follow = () => { thread.scrollTop = thread.scrollHeight; };
    const clear = () => {
      pending?.controller.abort();
      pending = null;
      requested = '';
      revision = 0;
      rendered.clear();
      messages.replaceChildren();
      feedback.hidden = true;
    };

    function paint(rows) {
      const stick = !rendered.size || position() <= 30;
      const next = new Map();
      let cursor = messages.firstChild;
      for (const { id, role, stage, body } of rows) {
        const current = rendered.get(id);
        let row = current?.row;
        if (!row || current.body !== body || current.stage !== stage) {
          const user = role === 'user';
          row = node('div', 'sl-conversation-message msg ' + (user ? 'msg-user' : 'msg-assistant'));
          if (stage) row.append(node('div', 'sl-conversation-label msg-time', stage));
          const bubble = node('div', 'sl-conversation-bubble bubble', body);
          row.append(bubble);
          const markdown = !user && window.lingerArtifacts?.renderMarkdown;
          if (markdown) {
            markdown(body).then(html => {
              if (!bubble.isConnected) return;
              const followOutput = position() <= 30;
              bubble.innerHTML = html;
              if (followOutput) follow();
            }).catch(() => {});
          }
          if (current?.row === cursor) cursor = cursor.nextSibling;
          current?.row.remove();
        }
        if (row === cursor) cursor = cursor.nextSibling;
        else messages.insertBefore(row, cursor);
        next.set(id, { row, body, stage });
      }
      for (const [id, entry] of rendered) if (!next.has(id)) entry.row.remove();
      rendered = next;
      if (stick) follow();
    }

    async function refresh() {
      if (!run || pending) return;
      const id = run.id;
      const request = { signature: requested, controller: new AbortController() };
      pending = request;
      if (!rendered.size) {
        notice.textContent = '正在加载会话…';
        retry.hidden = retry.getAttribute('aria-disabled') !== 'true';
        feedback.hidden = false;
      }
      try {
        const args = desktop ? { runId: id } : { action: 'conversation', runId: id };
        const result = await host('workflow_conversation', args, '/api/workflows',
          { background: true, signal: request.controller.signal });
        if (pending !== request || run?.id !== id) return;
        if (result?.runId !== id || !Array.isArray(result.messages)) throw Error('workflow_conversation_unavailable');
        if (result.revision < revision || result.revision < (run.revision || 0)) return;
        revision = result.revision;
        paint(result.messages);
        feedback.hidden = true;
      } catch (error) {
        if (pending !== request) return;
        if (String(error?.message || error).includes('workflow_conversation_unavailable')) {
          rendered.clear();
          messages.replaceChildren();
        }
        notice.textContent = '会话暂时无法加载';
        retry.hidden = false;
        feedback.hidden = false;
      } finally {
        if (pending === request) {
          pending = null;
          if (request.signature !== requested) void refresh();
        }
      }
    }

    function update(next, force = false) {
      if (next?.id !== run?.id) clear();
      run = next;
      if (!run) return;
      root.dataset.workflowConversation = run.id;
      if (title.textContent !== run.title) title.textContent = run.title;
      const phase = runPhase(run).text;
      if (stage.textContent !== phase) stage.textContent = phase;
      const signature = JSON.stringify([run.revision, run.liveReplyVersion, run.replyId, run.sessionIds]);
      if (!force && signature === requested) return;
      requested = signature;
      return refresh();
    }

    return { update, focus: () => title.focus({ preventScroll: true }), dispose() { run = null; clear(); } };
  }

  const links = ids => host('session_link_states', { ids }, '/api/sessions/links', { background: true });
  const restore = id => desktop
    ? host('restore_deleted_session_exact', { id })
    : host('', { sessionId: id }, '/api/sessions/restore');
  const automation = request => desktop
    ? host('session_autonomy_request', { request })
    : host('', request, '/api/session-autonomy');

  function recordDialog(title, show) {
    const dialog = node('dialog', 'sl-removal-dialog sl-record-dialog');
    const heading = node('h2', '', title);
    heading.id = 'sl-record-dialog-heading';
    dialog.id = 'sl-record-dialog';
    dialog.setAttribute('aria-labelledby', heading.id);
    const body = node('div', 'sl-record-body', '正在读取…');
    body.setAttribute('aria-live', 'polite');
    const close = node('button', 'sl-dialog-button', '关闭');
    close.type = 'button';
    close.onclick = () => dialog.close();
    const header = node('header');
    header.append(heading, close);
    dialog.append(header, body);
    document.body.append(dialog);
    dialog.addEventListener('close', () => dialog.remove(), { once: true });
    if (show) show(dialog);
    else dialog.showModal();
    return {dialog, body};
  }

  async function openSchedule(block, show) {
    const {dialog, body} = recordDialog('定时或事件规则', show);
    try {
      const response = await automation({ action:'schedules' });
      const schedule = response.schedules?.find(row => row.id === block.executionId);
      if (!dialog.open) return;
      if (!schedule?.enabled || schedule.archived) {
        body.textContent = '规则已停用或当前账号无法查看';
        return;
      }
      body.replaceChildren(node('p','',schedule.title || block.title));
      const disable = node('button', 'sl-dialog-button', '停用这条规则');
      disable.type = 'button';
      disable.onclick = async () => {
        disable.disabled = true;
        try {
          const operationId = 'disable-schedule-' + crypto.getRandomValues(new Uint32Array(4)).join('-');
          await automation({ action:'control_schedule', operationId, scheduleId:schedule.id,
            expectedRevision:schedule.revision, enabled:false, archived:false });
          if (dialog.open) body.textContent = '规则已停用。现在可以重试移入回收站。';
        } catch {
          if (dialog.open) body.append(node('p','sl-record-status','停用未确认，请重新打开核对规则状态。'));
        }
      };
      body.append(disable);
    } catch {
      body.textContent = '暂时无法读取这条规则';
    }
  }

  async function openAutomationRecords({show, go} = {}) {
    const {dialog, body} = recordDialog('自动执行记录', show);
    const phaseLabels = {
      completed:'已完成', cancelled:'已停止', paused:'已暂停', awaiting_acceptance:'等你验收',
      waiting_quota:'等待额度', waiting_resource:'等待资源', needs_input:'需要处理',
      reconciling:'待核对', budget_exhausted:'预算用尽', quiescing:'正在收束',
    };
    try {
      const response = await automation({action:'status'});
      if (response.available === false) throw Error(response.error);
      const records = (response.goals || []).filter(row => row.goal && row.sessionId).reverse();
      if (!dialog.open) return;
      const renderLinks = [];
      const ids = [...new Set(records.map(row => row.sessionId))];
      let refreshing;
      function refreshLinks() {
        if (!dialog.open || !ids.length) return Promise.resolve();
        if (!refreshing) refreshing = links(ids).then(destinations => {
          if (dialog.open) for (const paint of renderLinks) paint(destinations);
        }).finally(() => { refreshing = null; });
        return refreshing;
      }
      body.replaceChildren();
      for (const record of records) {
        const item = node('details', 'sl-record');
        const summary = node('summary');
        summary.append(node('span', 'sl-record-title', record.goal.requirement), node('small','sl-record-status',
          phaseLabels[record.goal.phase] || '执行中'));
        const detail = node('div', 'sl-record-detail');
        if (record.result?.summary) detail.append(node('p','',record.result.summary));
        const action = node('div', 'sl-link-control', '正在核对会话…');
        let drawnLink;
        renderLinks.push(destinations => {
          const destination = destinations?.[record.sessionId];
          const status = destination?.status || 'missing';
          const key = JSON.stringify([status, destination?.id]);
          if (drawnLink === key) return;
          drawnLink = key;
          action.replaceChildren();
          if (status === 'active') {
            const button = node('button','sl-dialog-button','打开会话');
            button.onclick = () => {
              if (go) go(dialog, destination.id);
              else { dialog.close(); window.lingerOpenListSession?.(destination.id); }
            };
            action.append(button);
          } else if (status === 'trash') {
            const button = node('button','sl-dialog-button','恢复会话');
            button.onclick = async () => {
              button.disabled = true;
              try {
                await restore(destination.id);
                if (refreshing) await refreshing.catch(() => {});
                await refreshLinks();
              } catch {
                action.append(node('span','sl-record-status','恢复失败，请重试'));
              } finally {
                button.disabled = false;
              }
            };
            action.append(node('span','sl-record-status','原会话在回收站'), button);
          } else action.textContent = '原会话已删除或不可用';
        });
        detail.append(action);
        item.append(summary,detail);
        body.append(item);
      }
      if (!body.childElementCount) body.textContent = '暂无自动执行记录';
      if (ids.length) {
        const refreshQuietly = () => refreshLinks().catch(() => {});
        const timer = setInterval(refreshQuietly, 2200);
        dialog.addEventListener('close', () => clearInterval(timer), { once: true });
        refreshQuietly();
      }
    } catch {
      body.textContent = '暂时无法读取自动执行记录';
    }
  }

  window.lingerSessionList = {
    labels, normalize, matches, scoped, read, save, badge, menuItems, openMenu, reviewDeletion,
    visibleChats, listKind, statusCounts, clientGroup, clientPickerGroups, runReadState, workflowRows, workflowSearchMatch, createWorkflowConversation,
    sessionWorkflow, messageWorkflowLabel, repairStatus, isRepairChat, chatQuestion, pinChatAnswer, openSchedule, openAutomationRecords,
  };
})();
