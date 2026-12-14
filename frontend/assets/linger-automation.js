/* Shared desktop/phone presentation only. Existing controllers retain ownership of execution. */
(() => {
  'use strict';
  window.lingerInitChatActions = context => {
    const desktop = !!context.desktop, root = context.root, chat = context.chatRoot || root.querySelector('#chat-screen');
    const header = context.automationHeader || chat?.querySelector(':scope > .topbar');
    if (!header) return;
    if (!desktop) {
      // Old shells still bind and toggle this node. Keep it inert visually even
      // if the browser loads this script with an old document and stylesheet.
      chat?.querySelector('#mirror-btn')?.style.setProperty('display', 'none', 'important');
    }
    const signal = context.life.signal;
    const make = (tag, cls, text) => { const n = document.createElement(tag); if (cls) n.className = cls; if (text != null) n.textContent = text; return n; };
    const on = (node, event, fn, opts = {}) => node?.addEventListener(event, fn, { ...opts, signal });
    const button = (cls, text, fn) => { const n = make('button', cls, text); n.type = 'button'; on(n, 'click', fn); return n; };
    const setText = (n, text) => { if (n.textContent !== text) n.textContent = text; };
    const info = () => context.getAutomationContext?.() || window.lingerAutonomousContext?.() || {};
    const ids = { session: 'linger-session-autonomy', reply: 'busy-sheet', project: 'linger-autonomous' };
    const scenes = {
      reply: ['适合明确的步骤：代回固定指令，按时长与次数停止。', '收到当前会话的等待后代回，不负责目标验收。Grok Bot 不支持代回。'],
      project: ['查看已有独立开发任务的进度、计划与成果。', '已有任务可继续管理；新需求请使用「按目标执行」。'],
    };
    let opened = false, mode = 'session', sessionId = '', opening = 0, selection = 0, loadingSelection = 0, historyToken = '', closing = false, afterClose = null;
    const scrolls = new Map(), drafts = new Map(), edited = new Set(), applying = new Set(), stoppingReply = new Map();
    const launcher = button('chat-auto-entry', '自动执行', () => {
      setMore(false);
      if (context.automationMode?.() === 'reply' || !window.lingerSessionAutonomy?.reveal()) open();
    });
    launcher.setAttribute('aria-haspopup', 'dialog'); launcher.setAttribute('aria-expanded', 'false'); launcher.setAttribute('aria-controls', 'chat-automation');
    let launcherHint;
    if (!desktop) {
      launcher.classList.add('chat-action-entry');
      const icon = make('span', 'chat-action-icon'); icon.setAttribute('aria-hidden', 'true');
      icon.innerHTML = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3a9 9 0 1 0 9 9M17 3h4v4M21 3l-6 6"/><path d="m10 9 5 3-5 3z"/></svg>';
      const text = make('span', 'chat-action-text'), label = make('span', 'chat-action-label', '自动执行');
      label.id = 'chat-automation-entry-label'; launcherHint = make('span', 'chat-action-hint', '让当前会话完成一个目标'); launcherHint.id = 'chat-automation-entry-hint';
      const arrow = make('span', 'chat-action-arrow'); arrow.setAttribute('aria-hidden', 'true');
      text.append(label, launcherHint); launcher.replaceChildren(icon, text, arrow);
      launcher.setAttribute('aria-labelledby', label.id); launcher.setAttribute('aria-describedby', launcherHint.id);
    }
    const more = button('chat-more-entry', '', () => setMore(menu.hidden));
    more.innerHTML = '<svg viewBox="0 0 24 24" width="22" height="22" aria-hidden="true"><circle cx="5" cy="12" r="1.8"/><circle cx="12" cy="12" r="1.8"/><circle cx="19" cy="12" r="1.8"/></svg>';
    more.setAttribute('aria-label', '更多会话操作'); more.setAttribute('aria-expanded', 'false'); more.setAttribute('aria-controls', 'chat-actions-menu');
    const menu = make('div', 'chat-actions-menu'); menu.id = 'chat-actions-menu'; menu.hidden = true;
    const instructions = window.lingerInstructions?.bind(context, menu);
    if (!desktop) {
      menu.prepend(launcher);
      window.lingerSessionHandoff?.bindMenu(context, menu, () => setMore(false));
    }
    if (desktop && instructions) {
      header.append(more, menu);
      more.classList.add('instructions-desktop-more');
      menu.classList.add('instructions-desktop-menu');
    }
    const shell = make('dialog', 'chat-automation'); shell.id = 'chat-automation'; if (desktop) shell.classList.add('desktop-automation'); shell.setAttribute('aria-labelledby', 'chat-automation-title');
    const heading = make('header', 'chat-automation-heading'), headingText = make('div', 'chat-automation-heading-text');
    const title = make('h2', '', '自动执行'); title.id = 'chat-automation-title'; title.tabIndex = -1;
    const conversation = make('p', 'chat-automation-conversation');
    const closeButton = button('chat-auto-close', '', () => close()); closeButton.setAttribute('aria-label', '关闭自动执行设置');
    closeButton.innerHTML = '<svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" aria-hidden="true"><path d="m6 6 12 12M18 6 6 18"/></svg>';
    headingText.append(title); heading.append(headingText, closeButton);
    const state = make('p', 'chat-automation-state'); state.setAttribute('role', 'status');
    const contextRow=make('div','chat-automation-context');contextRow.append(conversation,state);headingText.append(contextRow);
    const replyEntry = button('chat-automation-history', '查看已启用的自动回复', () => select('reply', true));
    const historyEntry = button('chat-automation-history', '管理已有独立开发任务', () => select(mode === 'project' ? 'session' : 'project', true));
    historyEntry.setAttribute('aria-controls','chat-automation-view-project');
    const navigation = make('div', 'chat-automation-navigation');
    const backEntry = button('chat-automation-history', '返回目标', () => select('session', true));
    navigation.append(replyEntry, historyEntry, backEntry);
    const body = make('div', 'chat-automation-body'), views = {}, helps = {};
    for (const value of Object.keys(ids)) {
      const view = make('section', 'chat-automation-view'); view.id = 'chat-automation-view-' + value;
      view.setAttribute('role', 'region');
      view.setAttribute('aria-label', { session: '设置目标', reply: '自动回复', project: '已有独立开发任务' }[value]);
      if (value !== 'session') {
        const scene = make('p', 'chat-automation-scene', scenes[value][0]);
        const help = make('details', 'chat-automation-help');
        help.append(make('summary','','运行说明'),make('p','',scenes[value][1]),make('p','','关闭弹框不会停止已启动的任务。'),make('p','chat-automation-workspace'));
        helps[value] = help;
        view.append(scene,help);
      }
      views[value] = view; body.append(view);
    }
    const footer = make('footer', 'chat-automation-footer'), footerHint = make('p', 'chat-automation-footer-hint');
    const actions = make('div', 'chat-automation-footer-actions'), primary = button('chat-automation-primary', '', apply);
    actions.append(primary); footer.append(footerHint, actions);
    shell.append(heading, navigation, body, footer); root.append(shell); if (desktop) { header.querySelector('.linger-ui-main__toolbar')?.before(launcher); if (!launcher.isConnected) header.append(launcher); } else header.append(more, menu); chat.dataset.chatActions = '';

    const draftKey = id => 'linger.automation.reply-draft.' + id;
    const normalize = v => ({ note: String(v.note || '').slice(0, 80), minutes: [0, 30, 60, 120].includes(+v.minutes) ? +v.minutes : 0, delaySeconds: Math.max(0, Math.min(60, Math.round(Number(v.delaySeconds ?? (v.delayMs ?? 2000) / 1000)) || 0)), maxCount: v.maxCount == null ? 3 : Math.max(0, Math.min(99, Math.floor(Number(v.maxCount)) || 0)) });
    const read = () => context.readAutomationReply?.() || {};
    function draft() {
      if (!drafts.has(sessionId)) {
        let saved; try { saved = JSON.parse(context.localStorage.getItem(draftKey(sessionId)) || 'null'); } catch {}
        if (saved) edited.add(sessionId);
        drafts.set(sessionId, normalize(saved || read()));
      }
      if (!edited.has(sessionId)) drafts.set(sessionId, normalize(read()));
      return drafts.get(sessionId);
    }
    function storeDraft() {
      if (!sessionId) return;
      edited.add(sessionId);
      try { context.localStorage.setItem(draftKey(sessionId), JSON.stringify(draft())); } catch {}
    }
    function replyFields() {
      const sheet = root.querySelector('#busy-sheet'); if (!sheet || sheet.dataset.dialogReady) return;
      sheet.dataset.dialogReady = 'true'; sheet.classList.remove('sheet');
      const content = sheet.querySelector('.busy-body'), note = sheet.querySelector('.busy-note-label');
      note.firstChild.textContent = '回复内容';sheet.querySelector('#busy-note').placeholder='例如：继续当前步骤，完成后检查结果。'; content.prepend(note);
      const count = make('span', 'chat-automation-note-count');count.setAttribute('aria-hidden','true'); count.id = 'automation-note-count'; note.append(count);
      const durations = sheet.querySelector('.busy-durations'); durations.before(make('p', 'chat-automation-field-title', '启用时长'));
      durations.querySelector('[data-minutes="0"]').textContent = '手动停止';
      const details = make('details', 'chat-automation-reply-details'), summary = make('summary', '', '发送设置');
      const detailValue = make('span', 'chat-automation-detail-value'); summary.append(detailValue); details.append(summary);
      for (const row of [...content.querySelectorAll('.busy-delay,.busy-delay-note')]) details.append(row);
      details.querySelectorAll('.busy-delay-note')[0].textContent = '保存后重算当前倒计时。';
      details.querySelectorAll('.busy-delay-note')[1].textContent = '保存设置不清零已用次数。';
      content.append(details); content.querySelector(':scope > .field-note')?.remove();
      const off = root.querySelector('#busy-off'); off.textContent = '停用回复'; actions.prepend(off);
      const error = sheet.querySelector('#busy-mode-error');
      if (error) {
        error.tabIndex = 0; // A long diagnostic can be scrolled with the keyboard.
        footer.insertBefore(error, actions);
      }
      on(sheet, 'click', e => {
        const n = e.target.closest('[data-minutes],[data-step],[data-count],[data-unlimited]'); if (!n) return;
        e.preventDefault(); e.stopImmediatePropagation(); const d = draft();
        if (n.hasAttribute('data-minutes')) d.minutes = Number(n.dataset.minutes);
        if (n.hasAttribute('data-step')) d.delaySeconds = Math.max(0, Math.min(60, d.delaySeconds + Number(n.dataset.step)));
        if (n.hasAttribute('data-count')) d.maxCount = Math.max(0, Math.min(99, d.maxCount + Number(n.dataset.count)));
        if (n.hasAttribute('data-unlimited')) d.maxCount = 0;
        storeDraft(); renderReplySettings(true);
      }, { capture: true });
      const stage = e => {
        if (!['busy-note', 'busy-delay', 'busy-max'].includes(e.target.id)) return;
        e.stopImmediatePropagation(); const d = draft();
        if (e.target.id === 'busy-note') d.note = e.target.value;
        if (e.target.id === 'busy-delay') d.delaySeconds = normalize({ delaySeconds: e.target.value }).delaySeconds;
        if (e.target.id === 'busy-max') d.maxCount = normalize({ maxCount: e.target.value }).maxCount;
        storeDraft(); renderReplySettings(e.type === 'change');
      };
      on(sheet, 'input', stage, { capture: true }); on(sheet, 'change', stage, { capture: true });
    }
    function renderReplySettings(force = false) {
      if (!opened || mode !== 'reply') return false;
      replyFields(); const d = draft(), live = read();
      for (const [id, value] of [['busy-note', d.note], ['busy-delay', String(d.delaySeconds)], ['busy-max', d.maxCount ? String(d.maxCount) : '']]) {
        const field = root.querySelector('#' + id); if (field && (force || document.activeElement !== field) && field.value !== value) field.value = value;
      }
      root.querySelectorAll('#busy-sheet [data-minutes]').forEach(n => { const chosen = Number(n.dataset.minutes) === d.minutes; n.classList.toggle('on', chosen); n.setAttribute('aria-pressed', String(chosen)); });
      root.querySelector('#busy-max-none')?.classList.toggle('on', d.maxCount === 0);
      const off = root.querySelector('#busy-off'); if (off) off.hidden = mode !== 'reply' || live.mode !== 'reply';
      setText(root.querySelector('#automation-note-count'), d.note.length + ' / 80');
      setText(root.querySelector('.chat-automation-detail-value'), '等待 '+d.delaySeconds + ' 秒 · ' + (d.maxCount ? '最多 '+d.maxCount + ' 次' : '不限次数'));
      const status=root.querySelector('#busy-status'),used=live.used||0;
      status.hidden=!(used>0||live.mode==='reply');
      setText(status,'已回复 '+used+(live.maxCount?' / '+live.maxCount:'')+' 次'+(live.mode==='reply'&&live.untilMs>Date.now()?' · 剩余 '+Math.ceil((live.untilMs-Date.now())/60000)+' 分钟':''));
      updateFooter(); return true;
    }
    function updateFooter() {
      updateHelp();updateGoal();
      const live = read(), transitioning = context.automationTransitions?.has(sessionId);
      const stopping = stoppingReply.has(sessionId);
      const pending = applying.has(sessionId) || transitioning || stopping;
      let label, disabled, busy = false, hint;
      if (mode === 'reply') {
        const dirty = JSON.stringify(draft()) !== JSON.stringify(normalize(live)), active = live.mode === 'reply';
        label = stopping ? (stoppingReply.get(sessionId).unconfirmed ? '停用结果待确认' : '正在停用自动回复…') : transitioning ? '正在切换，请稍候…' : pending ? (active ? '正在保存设置…' : '正在启用自动回复…')
          : active ? dirty ? '保存设置' : '已启用自动回复' : live.mode === 'goal' ? '改用自动回复' : '启用自动回复';
        disabled = pending || (active && !dirty); busy = !!pending;
        hint = transitioning ? '等待原执行停止…' : '';
      } else {
        const source = views[mode].querySelector(mode === 'session' ? '.lsa-form button[type=submit]' : '.la-form button[type=submit]');
        const loading=loadingSelection===selection;
        label = loading?'正在加载…':source?.textContent || '正在加载…'; disabled = loading || !source || source.disabled; busy = loading || source?.getAttribute('aria-busy') === 'true';
        hint = '';
      }
      if(context.primaryInk){const ink=context.primaryInk(getComputedStyle(primary).backgroundColor);if(primary.style.color!==ink)primary.style.color=ink;}
      setText(primary, label); primary.disabled = !!disabled || context.frozen || context.stopped; primary.setAttribute('aria-busy', String(busy)); setText(footerHint, hint);
      footer.hidden = (mode === 'project' && !!views.project.querySelector('.la-form[hidden]')) ||
        (mode === 'session' && !!views.session.querySelector('.lsa-form[hidden]'));
      const error = footer.querySelector('#busy-mode-error');
      if (error) error.hidden = mode !== 'reply';
      const off = root.querySelector('#busy-off');
      if(off){
        const hideOff = mode !== 'reply' || live.mode !== 'reply';
        if(hideOff&&document.activeElement===off)closeButton.focus({preventScroll:true});
        off.hidden = hideOff;
        // Keep the keyboard position while the explicit stop is in flight.
        off.disabled = !!pending && !stopping;
        if(stopping)off.setAttribute('aria-disabled','true');
        else off.removeAttribute('aria-disabled');
      }
    }
    async function stopReply(work) {
      const id = sessionId;
      if(!opened||mode!=='reply'||!id||id!==info().sessionId||context.stopped||context.frozen||
        read().mode!=='reply'||applying.has(id)||stoppingReply.has(id)||context.automationTransitions?.has(id))return;
      const off = root.querySelector('#busy-off');
      const hadFocus = document.activeElement === off;
      footer.querySelector('#busy-mode-error')?.replaceChildren();
      const attempt = { unconfirmed: false };
      stoppingReply.set(id, attempt); updateFooter();
      // A late or absent acknowledgement is not proof the host rejected the
      // stop. Keep the write locked while the original request is still alive.
      const deadline = setTimeout(() => {
        attempt.unconfirmed = true;
        if (!context.stopped && opened && sessionId === id) refreshState();
      }, 30000);
      try { return await work(id); }
      finally {
        clearTimeout(deadline);
        stoppingReply.delete(id);
        if(!context.stopped&&opened&&sessionId===id){
          renderReplySettings(); refreshState();
          if(hadFocus&&mode==='reply'&&read().mode!=='reply'&&document.activeElement===document.body){
            closeButton.focus({preventScroll:true});
          }
        }
      }
    }
    async function apply() {
      if (!opened || context.frozen || context.stopped || primary.disabled) return;
      if (mode !== 'reply') {
        views[mode].querySelector(mode === 'session' ? '.lsa-form button[type=submit]' : '.la-form button[type=submit]')?.click();
        return;
      }
      const id = sessionId, config = { ...draft() }, live = read();
      const submittedDraft = JSON.stringify(normalize(config));
      config.preserveDuration = live.mode === 'reply' && config.minutes === normalize(live).minutes;
      applying.add(id); updateFooter();
      try {
        const result = await context.applyAutomationReply(config);
        if (result?.ok && JSON.stringify(drafts.get(id)) === submittedDraft) {
          drafts.delete(id);
          edited.delete(id);
          try {
            // The shared draft may have changed in another window while this
            // request was in flight. Consume only the settings we submitted.
            const key = draftKey(id);
            if (context.localStorage.getItem(key) === submittedDraft) context.localStorage.removeItem(key);
          } catch {}
        }
      } finally { applying.delete(id); if (!context.stopped && id === sessionId) { renderReplySettings(); refreshState(); } }
    }
    function setMore(value, focus = false) { menu.hidden = !value; more.setAttribute('aria-expanded', String(value)); if (value) menu.querySelector('button:not([hidden])')?.focus(); else if (focus) more.focus(); }
    function sync() {
      for (const id of ['busy-btn']) { const n = root.querySelector('#' + id); if (n && n.parentNode !== menu) menu.append(n); if (id === 'busy-btn' && n && !n.hidden) n.hidden = true; }
      for (const [value, id] of Object.entries(ids)) {
        const panel = root.querySelector('#' + id);
        if (!panel) continue;
        if (panel.parentNode !== views[value]) views[value].insertBefore(panel, helps[value] || null);
      }
      more.hidden = !menu.querySelector('button:not([hidden])'); replyFields(); refreshState();
    }
    function updateGoal(){
      replyEntry.hidden = mode !== 'session' || !read().enabled || (read().untilMs > 0 && read().untilMs <= Date.now());
      historyEntry.hidden = mode !== 'session' || !window.lingerAutonomous?.hasActive?.(sessionId);
      backEntry.hidden = mode === 'session';
      navigation.hidden = replyEntry.hidden && historyEntry.hidden && backEntry.hidden;
    }

    function updateHelp(){
      const workspace=info().workspace||'';
      for(const help of Object.values(helps)){
        const path=help.querySelector('.chat-automation-workspace');setText(path,workspace?'项目：'+workspace:'尚未绑定项目');
      }
    }
    function refreshState() {
      window.lingerSessionAutonomy?.setContext({ ...info(), openGoal: () => open('session') });
      if (opened && info().sessionId !== sessionId) { close(); return; }
      const value = context.automationMode?.() || 'off', transition = context.automationTransitions?.get(info().sessionId);
      const managing = opened && mode === 'project';
      const panel = views.session.querySelector('.lsa-panel');
      const detail = panel?.lingerGoalView?.sessionId === info().sessionId ? panel.querySelector('.lsa-summary')?.dataset.label : '';
      const uncertainStop = stoppingReply.get(info().sessionId)?.unconfirmed;
      const status = (uncertainStop ? '停用结果待确认' : transition) ||
        (value === 'reply' ? '自动回复中' : detail || (value === 'goal' ? '按目标执行中' : '未启用'));
      setText(state, managing ? '已有任务管理' : status);
      state.dataset.active = String(!managing && value !== 'off'); launcher.classList.toggle('is-active', value !== 'off');
      if (!desktop) {
        setText(launcherHint, value === 'off' && !transition ? '让当前会话完成一个目标' : status);
        const active = value !== 'off' || !!transition;
        more.classList.toggle('has-automation', active);
        more.setAttribute('aria-label', active ? '更多会话操作，' + status : '更多会话操作');
      }
      const text = info().title || '当前会话'; setText(conversation, text); conversation.title = text;
      if (opened) updateFooter();
    }
    function viewport() {
      const vv = window.visualViewport, measured = vv?.height;
      const usable = Number.isFinite(measured) && measured >= 80;
      const height = usable ? measured : window.innerHeight;
      if (!Number.isFinite(height) || height < 80) return;
      const top = usable && Number.isFinite(vv.offsetTop) ? Math.max(0, vv.offsetTop) : 0;
      shell.style.setProperty('--automation-vh', height + 'px');
      shell.style.setProperty('--automation-top', top + 'px');
      shell.classList.toggle('is-compact', height < 570);
    }
    function stopViews() { window.lingerSessionAutonomy?.close(); window.lingerAutonomous?.close(); const reply = root.querySelector('#busy-sheet'); if (reply) reply.hidden = true; }
    async function select(value, fromNavigation = false) {
      if (!ids[value]) return;
      const previousMode = mode;
      if (opened) scrolls.set(sessionId + ':' + mode, body.scrollTop);
      mode = value; const token = ++selection; stopViews();
      shell.dataset.view = mode;
      setText(title, mode === 'project' ? '已有独立开发任务' : '自动执行');
      for (const [key, view] of Object.entries(views)) {
        view.hidden = key !== mode;
        if (view.hidden) window.lingerInteractions?.cancelView?.(view);
      }
      if (fromNavigation) title.focus({ preventScroll: true });
      if (!desktop && opened && history.state?.automation?.token === historyToken) history.replaceState({ ...history.state, automation: { ...history.state.automation, mode } }, '', location.href);
      if (!opened) return;
      if (mode === 'reply') { root.querySelector('#busy-sheet').hidden = false; renderReplySettings(true); }
      const controller = mode === 'session' ? window.lingerSessionAutonomy : mode === 'project' ? window.lingerAutonomous : null;
      loadingSelection=controller?token:0;
      const pending = controller?.open({ focus: false, onRegistered: () => close() }); sync();
      body.scrollTop = mode === 'session' && !fromNavigation ? 0 : scrolls.get(sessionId + ':' + mode) || 0;
      updateFooter();
      window.lingerInteractions?.view?.(views[mode], sessionId + ':' + mode, {
        force:previousMode !== mode, direction:Object.keys(ids).indexOf(mode) - Object.keys(ids).indexOf(previousMode),
      });
      await pending; if (context.stopped || token !== selection || !opened) return; loadingSelection=0;sync(); updateFooter();
      if (mode === 'session' && !fromNavigation && document.activeElement === title) {
        views.session.querySelector('.lsa-panel > .lsa-form textarea:not(:disabled)')?.focus({preventScroll:true});
      }
    }
    function hide() {
      opening++;
      if (!opened) return;
      for (const view of Object.values(views)) window.lingerInteractions?.cancelView?.(view);
      scrolls.set(sessionId + ':' + mode, body.scrollTop); opened = false; selection++; stopViews(); shell.close(); launcher.setAttribute('aria-expanded', 'false');
      if (!context.stopped && !context.frozen && !chat.hidden) (launcher.getClientRects().length ? launcher : more).focus({ preventScroll: true });
    }
    function close({ fromHistory = false, afterClose: next = null } = {}) {
      if (next) afterClose = next; hide();
      if (fromHistory) return finishClose();
      if (closing) return;
      if (!desktop && history.state?.automation?.token === historyToken) { closing = true; history.back(); }
      else finishClose();
    }
    function finishClose() { closing = false; const next = afterClose; afterClose = null; next?.(); }
    async function open(preferred, fromHistory = false) {
      if (context.stopped || context.frozen || chat.hidden) return;
      if (closing) { afterClose = () => open(preferred); return; }
      const id = info().sessionId || '';
      if (!id) return;
      const attempt = ++opening;
      const stillCurrent = () => attempt === opening && !context.stopped && !context.frozen &&
        !chat.hidden && info().sessionId === id;
      if (context.prepareAutomation) {
        try {
          if (await context.prepareAutomation(id) === false || !stillCurrent()) return;
        } catch (error) {
          if (stillCurrent()) context.showAutomationError?.(error);
          return;
        }
      }
      setMore(false);
      if (sessionId !== id) footer.querySelector('#busy-mode-error')?.replaceChildren();
      sessionId = id;
      const selected = preferred && ids[preferred] ? preferred : context.automationMode?.() === 'reply' ? 'reply' : 'session';
      if (!opened) {
        opened = true;
        if (!desktop && !fromHistory) {
          historyToken = crypto.getRandomValues(new Uint32Array(4)).join('-');
          history.pushState({ ...(history.state || {}), automation: { token: historyToken, scope: context.scope, sessionId, mode: selected } }, '', location.href);
        }
        viewport();
        shell.showModal();
        launcher.setAttribute('aria-expanded', 'true');
        title.focus({ preventScroll: true });
      }
      select(selected); refreshState();
      window.lingerAutonomous?.checkActive?.(id).then(() => { if (opened && sessionId === id) updateGoal(); });
    }
    function handleHistory(e) {
      if (desktop) return false;
      const marker = e.state?.automation;
      if (closing) { finishClose(); return true; }
      if (opened && marker?.token !== historyToken) { hide(); return e.state?.view === sessionId; }
      if (!opened && marker?.scope === context.scope && marker.sessionId === info().sessionId) { historyToken = marker.token; open(marker.mode, true); return true; }
      return false;
    }
    on(shell, 'cancel', e => { e.preventDefault(); close(); });
    let backdropDown = false;
    const outside = e => { const r = shell.getBoundingClientRect(); return e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom; };
    on(shell, 'pointerdown', e => { backdropDown = e.target === shell && outside(e); });
    on(shell, 'click', e => { if (backdropDown && e.target === shell && outside(e)) close(); backdropDown = false; });
    on(shell, 'keydown', e => { if (e.key === 'Escape' && !e.isComposing && e.keyCode !== 229) { e.preventDefault(); e.stopImmediatePropagation(); close(); } }, { capture: true });
    on(menu, 'click', e => { if (e.target.closest('button')) setMore(false); });
    on(document, 'pointerdown', e => { if (!menu.hidden && !menu.contains(e.target) && !more.contains(e.target)) setMore(false); });
    on(document, 'keydown', e => { if (e.key === 'Escape' && !menu.hidden) { setMore(false, true); e.preventDefault(); } });
    on(window.visualViewport, 'resize', viewport); on(window.visualViewport, 'scroll', viewport); on(window, 'resize', viewport);
    const observer = new MutationObserver(sync); observer.observe(chat, { childList: true, subtree: true });
    const paintObserver = new MutationObserver(() => { if (opened) updateFooter(); }); paintObserver.observe(body, { childList: true, subtree: true, characterData: true, attributes: true, attributeFilter: ['disabled', 'aria-busy'] });
    const palette=new MutationObserver(()=>{if(opened)updateFooter();});palette.observe(root,{attributes:true,attributeFilter:['class','style','data-theme']});palette.observe(document.documentElement,{attributes:true,attributeFilter:['class','style','data-theme']});
    const visibility = new MutationObserver(() => { shell.inert = root.inert; if (chat.hidden) { setMore(false); if (opened) close(); } else if (opened) updateFooter(); });
    visibility.observe(chat, { attributes: true, attributeFilter: ['hidden'] }); visibility.observe(root, { attributes: true, attributeFilter: ['inert'] });
    signal.addEventListener('abort', () => {
      observer.disconnect(); paintObserver.disconnect(); palette.disconnect();visibility.disconnect(); hide(); shell.remove();launcher.remove();more.remove();menu.remove();delete chat.dataset.chatActions;
      if (!desktop && history.state?.automation?.scope === context.scope) { const state = { ...history.state }; delete state.automation; history.replaceState(state, '', location.href); }
    });
    context.chatAutomation = { open, openReply: () => open('reply'), stopReply, close, refreshState, renderReplySettings, isOpen: () => opened, isClosing: () => closing, handleHistory };
    sync(); select(mode);
  };
})();
