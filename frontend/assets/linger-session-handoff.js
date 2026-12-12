/* Shared Desktop + Mobile cross-client session handoff controller. */
(() => {
  'use strict';
  if (window.lingerSessionHandoff) return;

  const isDesktop = () => !!window.__TAURI_INTERNALS__?.invoke;
  const OUTBOX_STORAGE_KEY = 'linger.desktopOutbox.v1';

  const CLIENT_ICONS = {
    cursor: ['cursor', false],
    grok: ['grok', false],
    'grok-bot': ['grok', false],
    chatgpt: ['openai', false],
    claude: ['claude-color', true],
    antigravity: ['antigravity-color', true],
    kiro: ['kiro-color', true],
    'kiro-ide': ['kiro-color', true],
  };

  const PHASE_LABELS = {
    prepared: '已准备',
    exporting: '正在导出',
    summary_requested: '等待写摘要',
    summary_needs_confirm: '待确认摘要',
    summary_ready: '摘要已就绪',
    waiting_target: '等待目标就绪',
    delivering: '正在投递',
    delivered: '已投递',
    delivery_unknown: '结果待核对',
    completed: '已完成',
    failed: '转移失败',
    cancelled: '已取消',
  };

  let desktopHooks = null;
  let phoneHooks = null;
  let overlay = null;
  let dialog = null;
  let banner = null;
  let openState = null;
  let activeHandoffs = [];
  let pollTimer = null;
  let eventListening = false;
  let legacyMigrated = false;
  let currentSessionId = '';
  const announcedCompleted = new Set();

  const make = (tag, cls, text) => {
    const el = document.createElement(tag);
    if (cls) el.className = cls;
    if (text != null) el.textContent = text;
    return el;
  };

  const genOpId = (prefix = 'handoff') => {
    const rand = typeof crypto !== 'undefined' && crypto.randomUUID
      ? crypto.randomUUID()
      : Date.now().toString(36) + '-' + Math.random().toString(36).slice(2, 10);
    return prefix + '-' + rand;
  };

  function clientIconNode(groupId) {
    const pair = CLIENT_ICONS[groupId];
    if (!pair) return make('span', 'lsh-group__icon', '');
    if (!isDesktop()) {
      const symbolId = 'client-icon-' + pair[0];
      if (document.getElementById(symbolId)) {
        const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
        svg.setAttribute('class', 'lsh-group__icon');
        svg.setAttribute('viewBox', '0 0 24 24');
        svg.setAttribute('aria-hidden', 'true');
        const use = document.createElementNS('http://www.w3.org/2000/svg', 'use');
        use.setAttribute('href', '#' + symbolId);
        svg.appendChild(use);
        return svg;
      }
    }
    const span = make('span', 'lsh-group__icon ' + (pair[1] ? 'is-color' : 'is-mono'));
    span.style.setProperty('--client-icon', 'url("/assets/client-icons/' + pair[0] + '.svg")');
    span.setAttribute('aria-hidden', 'true');
    return span;
  }

  function showToast(msg, kind = 'info') {
    if (desktopHooks?.toast) desktopHooks.toast(msg, kind);
    else if (phoneHooks?.toast) phoneHooks.toast(msg, { kind });
    else if (window.lingerInteractions?.notify) window.lingerInteractions.notify(msg, kind);
  }

  async function callBackend(payload) {
    if (isDesktop()) {
      return window.__TAURI_INTERNALS__.invoke('session_handoff_request', { request: payload });
    }
    if (phoneHooks?.request) {
      return phoneHooks.request(payload);
    }
    throw new Error('会话转移服务暂不可用');
  }

  function extractLegacyRestoreItems(rawJson) {
    if (!rawJson) return { items: [], cleaned: null };
    let parsed;
    try {
      parsed = JSON.parse(rawJson);
    } catch {
      return { items: [], cleaned: null };
    }
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
      return { items: [], cleaned: null };
    }
    const items = [];
    const cleaned = {};
    let changed = false;
    for (const [sessionId, rows] of Object.entries(parsed)) {
      if (!Array.isArray(rows)) continue;
      const kept = [];
      for (const row of rows) {
        if (row && (row.type === 'restore' || row.targetHandoff)) {
          changed = true;
          const th = row.targetHandoff || {};
          items.push({
            key: row._key ? String(row._key) : null,
            sourceId: String(th.currentId || sessionId || ''),
            targetId: String(th.targetId || ''),
            systemPromptForTarget: String(th.systemPromptForTarget || ''),
            requiresSourceWait: !!th.requiresSourceWait,
            deleteSourceAfterHandoff: !!th.deleteSourceAfterHandoff,
            skipSourceLingerClose: th.skipSourceLingerClose !== false,
            allowEmptySourceMessages: !!th.allowEmptySourceMessages,
          });
        } else {
          kept.push(row);
        }
      }
      if (kept.length) cleaned[sessionId] = kept;
    }
    return { items, cleaned: changed ? cleaned : null };
  }

  async function migrateLegacyOutbox(storage = typeof localStorage !== 'undefined' ? localStorage : null) {
    if (legacyMigrated || !isDesktop() || !storage) return;
    legacyMigrated = true;
    try {
      const raw = storage.getItem(OUTBOX_STORAGE_KEY);
      const { items, cleaned } = extractLegacyRestoreItems(raw);
      if (!items.length) return;
      const res = await callBackend({ op: 'migrate_legacy', items });
      if (res?.ok) {
        if (cleaned && Object.keys(cleaned).length > 0) {
          storage.setItem(OUTBOX_STORAGE_KEY, JSON.stringify(cleaned));
        } else {
          storage.removeItem(OUTBOX_STORAGE_KEY);
        }
        if (Array.isArray(res.migrated) && res.migrated.length > 0) {
          showToast('已将 ' + res.migrated.length + ' 条旧转移任务迁移至后端执行', 'info');
        }
      }
    } catch (err) {
      legacyMigrated = false;
      console.warn('[handoff] migrate legacy outbox failed:', err);
    }
  }

  function isTerminalPhase(phase) {
    return phase === 'completed' || phase === 'failed' || phase === 'cancelled';
  }

  function formatPhase(phase) {
    return PHASE_LABELS[phase] || phase || '未知';
  }

  function jumpToTarget(handoff) {
    if (!handoff?.targetId) return;
    if (desktopHooks?.openTarget) {
      desktopHooks.openTarget(handoff.targetId, handoff.targetEngine);
    } else if (phoneHooks?.openTarget) {
      phoneHooks.openTarget(handoff.targetId, handoff.targetEngine);
    }
  }

  function ensureBannerMount() {
    if (banner && banner.isConnected) return banner;
    const host = isDesktop()
      ? document.querySelector('.linger-ui-main__body') || document.querySelector('.linger-ui-main')
      : document.querySelector('#chat-screen .chat-thread');
    if (!host) return null;
    banner = make('div', 'lsh-banner');
    banner.id = 'linger-session-handoff-banner';
    banner.hidden = true;
    host.prepend(banner);
    return banner;
  }

  function renderBanner() {
    const el = ensureBannerMount();
    if (!el) return;
    const sid = currentSessionId;
    if (!sid) {
      el.hidden = true;
      return;
    }
    const relevant = activeHandoffs.find(
      h => (h.sourceId === sid || h.targetId === sid) && !isTerminalPhase(h.phase)
    );
    if (!relevant) {
      el.hidden = true;
      return;
    }
    el.hidden = false;
    el.className = 'lsh-banner' + (
      relevant.phase === 'delivery_unknown' || relevant.phase === 'summary_needs_confirm'
        ? ' lsh-banner--warn'
        : relevant.phase === 'failed'
          ? ' lsh-banner--error'
          : ''
    );
    const copy = make('div', 'lsh-banner__copy');
    const dirLabel = relevant.sourceId === sid
      ? '正在转移至「' + relevant.targetTitle + '」(' + relevant.targetEngine + ')'
      : '正接收来自「' + relevant.sourceTitle + '」(' + relevant.sourceEngine + ') 的转移';
    copy.append(
      make('div', 'lsh-banner__title', dirLabel + ' · ' + formatPhase(relevant.phase)),
      make('div', 'lsh-banner__detail', relevant.statusMessage || '')
    );
    const actions = make('div', 'lsh-banner__actions');
    appendHandoffActionButtons(actions, relevant, true);
    el.replaceChildren(copy, actions);
  }

  function appendHandoffActionButtons(container, handoff, compact = false) {
    const cls = 'lsh-btn' + (compact ? ' lsh-btn--sm' : '');
    const addBtn = (label, extraCls, onClick) => {
      const btn = make('button', cls + (extraCls ? ' ' + extraCls : ''), label);
      btn.type = 'button';
      btn.addEventListener('click', async e => {
        e.stopPropagation();
        btn.disabled = true;
        try {
          await onClick();
        } finally {
          btn.disabled = false;
        }
      });
      container.append(btn);
    };

    if (handoff.phase === 'summary_requested' || handoff.phase === 'summary_needs_confirm') {
      addBtn('我已确认写完', 'lsh-btn--primary', () =>
        runReconcile(handoff, 'confirm_summary_ready')
      );
    }
    if (handoff.phase === 'delivery_unknown') {
      addBtn('核对回执', 'lsh-btn--primary', () => runReconcile(handoff, null));
      addBtn('确认已送达', '', () => runReconcile(handoff, 'mark_delivered'));
      addBtn('未送达，重试', '', () => runReconcile(handoff, 'retry_send'));
    }
    if (handoff.phase === 'completed') {
      addBtn('前往目标会话', 'lsh-btn--primary', () => {
        closeModal();
        jumpToTarget(handoff);
      });
    }
    if (!isTerminalPhase(handoff.phase)) {
      addBtn(handoff.phase === 'delivery_unknown' ? '强制取消' : '取消', 'lsh-btn--danger', () =>
        runCancel(handoff, handoff.phase === 'delivery_unknown')
      );
    }
  }

  async function runReconcile(handoff, confirmAction) {
    try {
      const res = await callBackend({
        op: 'reconcile',
        handoffId: handoff.id,
        operationId: genOpId('handoff-rec'),
        expectedRevision: handoff.revision,
        confirmAction: confirmAction || undefined,
      });
      const updated = res?.handoff;
      if (updated) {
        upsertHandoff(updated);
        handleCompletionTransition(updated);
      }
      showToast(res?.detail || '已更新转移状态', updated?.phase === 'completed' ? 'success' : 'info');
      await refreshStatus();
    } catch (err) {
      showToast('核对失败：' + (err?.message || String(err)), 'error');
    }
  }

  async function runCancel(handoff, force) {
    try {
      const res = await callBackend({
        op: 'cancel',
        handoffId: handoff.id,
        operationId: genOpId('handoff-cancel'),
        expectedRevision: handoff.revision,
        force: !!force,
      });
      if (res?.handoff) upsertHandoff(res.handoff);
      showToast('已取消转移任务', 'info');
      await refreshStatus();
    } catch (err) {
      showToast('取消失败：' + (err?.message || String(err)), 'error');
    }
  }

  function upsertHandoff(item) {
    if (!item?.id) return;
    const idx = activeHandoffs.findIndex(h => h.id === item.id);
    if (idx >= 0) activeHandoffs[idx] = item;
    else activeHandoffs.unshift(item);
    renderBanner();
    if (openState) renderModal();
  }

  function handleCompletionTransition(handoff, autoSwitch = false) {
    if (!handoff || handoff.phase !== 'completed') return;
    if (announcedCompleted.has(handoff.id)) return;
    announcedCompleted.add(handoff.id);
    showToast('会话已成功转移至「' + handoff.targetTitle + '」', 'success');
    if (autoSwitch && handoff.sourceId === currentSessionId) {
      jumpToTarget(handoff);
    }
  }

  async function refreshStatus() {
    try {
      const res = await callBackend({ op: 'status', limit: 30 });
      if (Array.isArray(res?.handoffs)) {
        const prevMap = new Map(activeHandoffs.map(h => [h.id, h]));
        activeHandoffs = res.handoffs;
        for (const h of activeHandoffs) {
          const prev = prevMap.get(h.id);
          if (prev && !isTerminalPhase(prev.phase) && h.phase === 'completed') {
            handleCompletionTransition(h, true);
          }
        }
        renderBanner();
        if (openState) renderModal();
        schedulePolling();
      }
    } catch {
      // 静默容忍离线抖动
    }
  }

  function schedulePolling() {
    const hasActive = activeHandoffs.some(h => !isTerminalPhase(h.phase));
    if (hasActive && !pollTimer) {
      pollTimer = setInterval(() => {
        refreshStatus();
      }, 2500);
    } else if (!hasActive && !openState && pollTimer) {
      clearInterval(pollTimer);
      pollTimer = null;
    }
  }

  async function ensureDesktopListener() {
    if (eventListening || !isDesktop()) return;
    eventListening = true;
    try {
      const listen = window.__TAURI__?.event?.listen;
      if (typeof listen === 'function') {
        await listen('session-handoff:changed', ev => {
          const h = ev?.payload?.handoff;
          if (!h) return;
          const prev = activeHandoffs.find(item => item.id === h.id);
          upsertHandoff(h);
          if (prev && !isTerminalPhase(prev.phase) && h.phase === 'completed') {
            handleCompletionTransition(h, true);
          }
          schedulePolling();
        });
      }
    } catch {
      eventListening = false;
    }
  }

  function ensureModalDom() {
    if (overlay && overlay.isConnected) return;
    overlay = make('div', 'lsh-overlay' + (isDesktop() ? '' : ' lsh-overlay--mobile'));
    overlay.id = 'linger-session-handoff-overlay';
    overlay.hidden = true;
    overlay.addEventListener('click', e => {
      if (e.target === overlay) closeModal();
    });
    dialog = make('div', 'lsh-dialog' + (isDesktop() ? '' : ' lsh-dialog--mobile'));
    dialog.setAttribute('role', 'dialog');
    dialog.setAttribute('aria-modal', 'true');
    dialog.setAttribute('aria-label', '跨客户端会话转移恢复');
    overlay.append(dialog);
    document.body.append(overlay);
    document.addEventListener('keydown', e => {
      if (e.key === 'Escape' && openState) closeModal();
    });
  }

  function closeModal() {
    openState = null;
    if (overlay) overlay.hidden = true;
    schedulePolling();
  }

  async function loadPreview() {
    if (!openState) return;
    const ticket = ++openState.ticket;
    openState.loading = true;
    openState.error = '';
    renderModal();
    try {
      const preview = await callBackend({
        op: 'preview',
        sourceId: openState.sourceId,
        targetId: openState.targetId || undefined,
        mode: openState.mode || undefined,
        exportDir: openState.exportDir || undefined,
      });
      if (!openState || openState.ticket !== ticket) return;
      openState.preview = preview;
      openState.mode = preview.selectedMode || openState.mode;
      if (preview.selectedTargetId) openState.targetId = preview.selectedTargetId;
      openState.loading = false;
      renderModal();
    } catch (err) {
      if (!openState || openState.ticket !== ticket) return;
      openState.loading = false;
      openState.error = err?.message || String(err);
      renderModal();
    }
  }

  async function nativePickFolder(startDir) {
    if (desktopHooks?.pickFolder) return desktopHooks.pickFolder(startDir);
    if (!isDesktop()) return null;
    return window.__TAURI_INTERNALS__.invoke('pick_folder', {
      title: '选择「转移恢复」中上下文快照的固定保存目录',
      startDir: startDir || null,
    });
  }

  async function pickFixedExportDir() {
    if (!isDesktop()) return;
    try {
      const picked = await nativePickFolder(openState?.preview?.exportDir || null);
      if (!picked) return;
      if (desktopHooks?.saveExportDir) {
        await desktopHooks.saveExportDir(picked);
      }
      if (openState) {
        openState.exportDir = picked;
        await loadPreview();
      }
      showToast('已保存固定上下文导出目录', 'success');
    } catch (err) {
      const msg = err?.message || String(err);
      if (!/cancel/i.test(msg)) showToast('选择目录失败：' + msg, 'error');
    }
  }

  async function clearFixedExportDir() {
    if (!desktopHooks?.saveExportDir) return;
    try {
      await desktopHooks.saveExportDir(undefined);
      if (openState) {
        openState.exportDir = '';
        await loadPreview();
      }
      showToast('已清除固定目录，转移时将再选位置', 'success');
    } catch (err) {
      showToast('清除失败：' + (err?.message || String(err)), 'error');
    }
  }

  async function handleStartTransfer() {
    if (!openState?.preview || !openState.targetId) return;
    let exportDir = openState.exportDir || openState.preview.exportDir || '';
    if (isDesktop() && !exportDir) {
      try {
        exportDir = await nativePickFolder(null);
      } catch (err) {
        const msg = err?.message || String(err);
        if (!/cancel/i.test(msg)) showToast('选择目录失败：' + msg, 'error');
        return;
      }
      if (!exportDir) return;
    }

    openState.submitting = true;
    openState.error = '';
    renderModal();
    try {
      const res = await callBackend({
        op: 'start',
        operationId: genOpId('handoff-start'),
        sourceId: openState.sourceId,
        targetId: openState.targetId,
        mode: openState.mode,
        exportDir: exportDir || undefined,
      });
      const handoff = res?.handoff;
      if (handoff) {
        upsertHandoff(handoff);
        if (handoff.phase === 'completed') {
          closeModal();
          handleCompletionTransition(handoff, true);
          return;
        }
        showToast(handoff.statusMessage || '转移任务已创建', 'success');
        if (openState) {
          openState.submitting = false;
          openState.tab = 'history';
          renderModal();
        }
        schedulePolling();
      }
    } catch (err) {
      if (openState) {
        openState.submitting = false;
        openState.error = err?.message || String(err);
        renderModal();
      }
      showToast('转移失败：' + (err?.message || String(err)), 'error');
    }
  }

  async function handleWriteTargetRules(workspace) {
    try {
      await callBackend({ op: 'write_rules', workspace });
      showToast('已写入目标工作区 Linger 规则', 'success');
      await loadPreview();
    } catch (err) {
      showToast('写入规则失败：' + (err?.message || String(err)), 'error');
    }
  }

  function renderModal() {
    if (!overlay || !dialog || !openState) return;
    overlay.hidden = false;
    const state = openState;
    const preview = state.preview;

    const header = make('div', 'lsh-header');
    const titleWrap = make('div', 'lsh-header__title-wrap');
    titleWrap.append(
      make('h3', 'lsh-header__title', '跨客户端会话转移恢复'),
      make(
        'div',
        'lsh-header__sub',
        preview
          ? '源会话：' + preview.sourceTitle + '（' + preview.sourceEngineLabel + '）'
          : '正在加载会话与客户端能力…'
      )
    );
    const closeBtn = make('button', 'lsh-close', '×');
    closeBtn.type = 'button';
    closeBtn.setAttribute('aria-label', '关闭');
    closeBtn.addEventListener('click', closeModal);
    header.append(titleWrap, closeBtn);

    const tabs = make('div', 'lsh-tabs');
    const activeCount = activeHandoffs.filter(h => !isTerminalPhase(h.phase)).length;
    const tabCompose = make('button', 'lsh-tab' + (state.tab === 'compose' ? ' is-active' : ''), '发起转移');
    tabCompose.type = 'button';
    tabCompose.addEventListener('click', () => { state.tab = 'compose'; renderModal(); });
    const tabHistory = make(
      'button',
      'lsh-tab' + (state.tab === 'history' ? ' is-active' : ''),
      '转移进度与记录' + (activeCount ? ' (' + activeCount + ')' : '')
    );
    tabHistory.type = 'button';
    tabHistory.addEventListener('click', () => { state.tab = 'history'; refreshStatus(); renderModal(); });
    tabs.append(tabCompose, tabHistory);

    const body = make('div', 'lsh-body');

    if (state.error) {
      body.append(make('div', 'lsh-alert lsh-alert--error', state.error));
    }

    if (state.tab === 'history') {
      const list = make('div', 'lsh-history');
      if (!activeHandoffs.length) {
        list.append(make('div', 'lsh-empty', '暂无会话转移记录'));
      } else {
        for (const h of activeHandoffs) {
          const card = make('div', 'lsh-history-card');
          const top = make('div', 'lsh-history-card__top');
          top.append(
            make(
              'div',
              'lsh-history-card__route',
              h.sourceTitle + ' (' + h.sourceEngine + ') → ' + h.targetTitle + ' (' + h.targetEngine + ')'
            ),
            make('span', 'lsh-pill' + (h.phase === 'completed' ? ' lsh-pill--online' : ''), formatPhase(h.phase))
          );
          const msg = make('div', 'lsh-history-card__msg', h.statusMessage || '');
          card.append(top, msg);
          if (h.archivePath) {
            card.append(make('div', 'lsh-target__meta', '归档：' + h.archivePath));
          }
          const act = make('div', 'lsh-history-card__actions');
          appendHandoffActionButtons(act, h, true);
          if (act.childNodes.length) card.append(act);
          list.append(card);
        }
      }
      body.append(list);
      const footer = make('div', 'lsh-footer');
      const closeFoot = make('button', 'lsh-btn', '关闭');
      closeFoot.type = 'button';
      closeFoot.addEventListener('click', closeModal);
      footer.append(closeFoot);
      dialog.replaceChildren(header, tabs, body, footer);
      return;
    }

    if (!preview && state.loading) {
      body.append(make('div', 'lsh-empty', '正在检查各客户端能力与规则状态…'));
      dialog.replaceChildren(header, tabs, body);
      return;
    }

    if (preview) {
      if (!preview.sourceAvailable && preview.sourceUnavailableReason) {
        body.append(make('div', 'lsh-alert lsh-alert--error', '源会话当前不可转移：' + preview.sourceUnavailableReason));
      }

      // 1. 模式选择
      const modeTitle = make('p', 'lsh-section-title', '1. 选择接续方式');
      const modesWrap = make('div', 'lsh-modes');
      for (const m of preview.modes || []) {
        const btn = make(
          'button',
          'lsh-mode' + (state.mode === m.mode ? ' is-active' : '') + (m.available ? '' : ' is-disabled')
        );
        btn.type = 'button';
        btn.disabled = !m.available;
        const radio = document.createElement('input');
        radio.type = 'radio';
        radio.className = 'lsh-mode__radio';
        radio.checked = state.mode === m.mode;
        radio.disabled = !m.available;
        radio.tabIndex = -1;
        const content = make('div', 'lsh-mode__content');
        content.append(
          make('div', 'lsh-mode__title', m.title),
          make('div', 'lsh-mode__desc', m.description)
        );
        if (!m.available && m.reason) {
          content.append(make('div', 'lsh-mode__reason', m.reason));
        }
        btn.append(radio, content);
        if (m.available) {
          btn.addEventListener('click', () => {
            if (state.mode !== m.mode) {
              state.mode = m.mode;
              loadPreview();
            }
          });
        }
        modesWrap.append(btn);
      }
      body.append(modeTitle, modesWrap);

      // 2. 固定导出目录（决策 3）
      const dirTitle = make('p', 'lsh-section-title', '2. 交接存档固定目录');
      const dirCard = make('div', 'lsh-dir-card');
      const dirPath = make('div', 'lsh-dir-card__path');
      if (preview.exportDir && !preview.exportDirIsFallback) {
        dirPath.textContent = preview.exportDir;
        dirPath.title = preview.exportDir;
      } else if (preview.exportDir && preview.exportDirIsFallback) {
        dirPath.append(make('span', 'lsh-dir-card__placeholder', '电脑未设固定目录，将归档至默认目录：' + preview.exportDir));
      } else {
        dirPath.append(make('span', 'lsh-dir-card__placeholder', '未设置固定目录（开始转移时将提示选择文件夹）'));
      }
      dirCard.append(dirPath);
      if (isDesktop()) {
        const dirActions = make('div', 'lsh-dir-card__actions');
        const pickBtn = make('button', 'lsh-btn lsh-btn--sm', '选择目录');
        pickBtn.type = 'button';
        pickBtn.addEventListener('click', pickFixedExportDir);
        dirActions.append(pickBtn);
        if (preview.exportDir && !preview.exportDirIsFallback) {
          const clrBtn = make('button', 'lsh-btn lsh-btn--sm lsh-btn--danger', '清除');
          clrBtn.type = 'button';
          clrBtn.addEventListener('click', clearFixedExportDir);
          dirActions.append(clrBtn);
        }
        dirCard.append(dirActions);
      }
      body.append(dirTitle, dirCard);

      // 3. 按客户端分组的目标会话列表
      const targetTitle = make('p', 'lsh-section-title');
      targetTitle.append(
        make('span', '', '3. 选择目标会话（支持跨客户端）'),
        make('span', '', '共 ' + (preview.groups || []).reduce((n, g) => n + g.sessions.length, 0) + ' 个会话')
      );
      const groupsWrap = make('div', 'lsh-groups');
      if (!preview.groups?.length) {
        groupsWrap.append(make('div', 'lsh-empty', '没有其他可用的目标会话'));
      } else {
        for (const group of preview.groups) {
          const gEl = make('div', 'lsh-group');
          const gHead = make('div', 'lsh-group__head');
          gHead.append(
            clientIconNode(group.id),
            make('span', '', group.label),
            make('span', 'lsh-group__count', '(' + group.sessions.length + ')')
          );
          gEl.append(gHead);
          for (const target of group.sessions) {
            const row = make(
              'div',
              'lsh-target' +
                (state.targetId === target.id ? ' is-active' : '') +
                (target.available ? '' : ' is-disabled')
            );
            row.dataset.targetId = target.id;
            row.dataset.engine = target.engine;
            row.setAttribute('role', 'radio');
            row.setAttribute('aria-checked', state.targetId === target.id ? 'true' : 'false');
            row.setAttribute('aria-disabled', target.available ? 'false' : 'true');

            const radio = document.createElement('input');
            radio.type = 'radio';
            radio.className = 'lsh-mode__radio';
            radio.checked = state.targetId === target.id;
            radio.disabled = !target.available;
            radio.tabIndex = -1;

            const info = make('div', 'lsh-target__info');
            const top = make('div', 'lsh-target__top');
            top.append(
              make('span', 'lsh-target__title', target.title),
              make('span', 'lsh-pill', target.engineLabel),
              make(
                'span',
                'lsh-pill' +
                  (target.statusKind === 'online'
                    ? ' lsh-pill--online'
                    : target.statusKind === 'replying'
                      ? ' lsh-pill--replying'
                      : ''),
                target.statusText
              ),
              make(
                'span',
                'lsh-pill ' + (target.deliveryFormat === 'inline' ? 'lsh-pill--inline' : 'lsh-pill--file'),
                target.deliveryFormat === 'inline' ? '已内联' : '文件引用'
              )
            );
            info.append(top);
            if (target.workspace) {
              info.append(make('div', 'lsh-target__meta', target.workspace));
            }
            if (!target.available && target.unavailableReason) {
              const reasonRow = make('div', 'lsh-target__reason');
              reasonRow.append(make('span', '', target.unavailableReason));
              if (target.canWriteRules && target.fixableRulesWorkspace) {
                const fixBtn = make('button', 'lsh-btn lsh-btn--sm', '写入规则');
                fixBtn.type = 'button';
                fixBtn.addEventListener('click', e => {
                  e.stopPropagation();
                  handleWriteTargetRules(target.fixableRulesWorkspace);
                });
                reasonRow.append(fixBtn);
              }
              info.append(reasonRow);
            }

            row.append(radio, info);
            if (target.available) {
              row.addEventListener('click', () => {
                if (state.targetId !== target.id) {
                  state.targetId = target.id;
                  loadPreview();
                }
              });
            }
            gEl.append(row);
          }
          groupsWrap.append(gEl);
        }
      }
      body.append(targetTitle, groupsWrap);

      // 4. 目标消息预览（后端同一函数生成）
      if (state.targetId && preview.previewPrompt) {
        const prevWrap = make('div', 'lsh-preview');
        const prevTitle = make('p', 'lsh-section-title');
        prevTitle.append(
          make('span', '', '4. 实际投递消息预览'),
          preview.deliveryBadge ? make('span', 'lsh-pill ' + (preview.deliveryFormat === 'inline' ? 'lsh-pill--inline' : 'lsh-pill--file'), preview.deliveryBadge) : make('span', '', '')
        );
        const meta = make('div', 'lsh-preview__meta');
        meta.append(
          make('span', '', preview.rulesPath ? '目标规则：' + preview.rulesPath : '目标客户端无需规则文件')
        );
        if (preview.inlineRecommendSummary) {
          body.append(
            make(
              'div',
              'lsh-alert',
              '当前内联正文超过 80,000 字符，已自动规划为 ' +
                preview.inlineChunkCount +
                ' 段依次发送；建议切换为「先写摘要再转移」以获得更佳效果。'
            )
          );
        }
        if (preview.summaryPromptPreview) {
          const sumBox = make('textarea', 'lsh-preview__box');
          sumBox.readOnly = true;
          sumBox.value = preview.summaryPromptPreview;
          prevWrap.append(
            make('p', 'lsh-section-title', '第一步：发给源会话的摘要指令预览'),
            sumBox
          );
        }
        const box = make('textarea', 'lsh-preview__box');
        box.readOnly = true;
        box.value = preview.previewPrompt;
        prevWrap.append(prevTitle, meta, box);
        body.append(prevWrap);
      }
    }

    const selectedTarget = (preview?.groups || [])
      .flatMap(g => g.sessions)
      .find(t => t.id === state.targetId);
    const canStart =
      !!preview?.sourceAvailable &&
      !!selectedTarget?.available &&
      !state.submitting &&
      !state.loading;

    const footer = make('div', 'lsh-footer');
    const cancelBtn = make('button', 'lsh-btn', '取消');
    cancelBtn.type = 'button';
    cancelBtn.addEventListener('click', closeModal);
    const confirmBtn = make(
      'button',
      'lsh-btn lsh-btn--primary',
      state.submitting ? '正在处理…' : '开始转移'
    );
    confirmBtn.type = 'button';
    confirmBtn.disabled = !canStart;
    confirmBtn.addEventListener('click', handleStartTransfer);
    footer.append(cancelBtn, confirmBtn);

    dialog.replaceChildren(header, tabs, body, footer);
  }

  async function openForSession(sourceId) {
    if (!sourceId) {
      showToast('请先选择一个会话', 'warning');
      return;
    }
    currentSessionId = sourceId;
    ensureModalDom();
    if (isDesktop()) {
      ensureDesktopListener();
      migrateLegacyOutbox();
    }
    openState = {
      sourceId,
      targetId: '',
      mode: 'native_archive',
      exportDir: '',
      tab: 'compose',
      preview: null,
      loading: true,
      submitting: false,
      error: '',
      ticket: 0,
    };
    renderModal();
    await Promise.all([loadPreview(), refreshStatus()]);
  }

  window.lingerSessionHandoff = {
    bindDesktop(hooks) {
      desktopHooks = hooks;
      ensureDesktopListener();
      migrateLegacyOutbox();
      refreshStatus();
    },
    bindPhone(hooks) {
      phoneHooks = hooks;
      const existingMenu = document.getElementById?.('chat-actions-menu');
      if (existingMenu && !existingMenu.querySelector?.('.handoff-menu-entry')) {
        window.lingerSessionHandoff.bindMenu(
          { life: hooks?.signal ? { signal: hooks.signal } : undefined },
          existingMenu,
          () => {
            existingMenu.hidden = true;
            document.querySelector?.('.chat-more-entry')?.setAttribute('aria-expanded', 'false');
          }
        );
      }
      refreshStatus();
    },
    bindMenu(context, menu, onBeforeOpen) {
      if (!menu || context?.desktop) return null;
      const existing = menu.querySelector?.('.handoff-menu-entry');
      if (existing) return existing;
      const entry = make('button', 'chat-action-entry handoff-menu-entry');
      entry.type = 'button';
      entry.setAttribute('aria-haspopup', 'dialog');
      const iconWrap = make('span', 'chat-action-icon');
      iconWrap.setAttribute('aria-hidden', 'true');
      iconWrap.innerHTML =
        '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><path d="M7 16V4m0 0L3 8m4-4 4 4M17 8v12m0 0 4-4m-4 4-4-4"/></svg>';
      const textWrap = make('span', 'chat-action-text');
      const label = make('span', 'chat-action-label', '转移恢复');
      const hint = make('span', 'chat-action-hint', '将当前会话跨客户端转移接续');
      textWrap.append(label, hint);
      const arrow = make('span', 'chat-action-arrow');
      arrow.setAttribute('aria-hidden', 'true');
      entry.append(iconWrap, textWrap, arrow);
      entry.addEventListener(
        'click',
        () => {
          onBeforeOpen?.();
          const ctx = context.getAutomationContext?.() || phoneHooks?.context?.() || {};
          openForSession(ctx.sessionId || currentSessionId);
        },
        context?.life?.signal ? { signal: context.life.signal } : undefined
      );
      menu.append(entry);
      return entry;
    },
    setActiveSession(sessionId) {
      currentSessionId = sessionId || '';
      renderBanner();
    },
    open(sourceId) {
      return openForSession(sourceId || currentSessionId);
    },
    close: closeModal,
    refresh: refreshStatus,
    _internal: {
      extractLegacyRestoreItems,
      formatPhase,
      isTerminalPhase,
      CLIENT_ICONS,
    },
  };
})();
