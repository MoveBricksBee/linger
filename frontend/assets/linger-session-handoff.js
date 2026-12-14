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
    creating_target: '正在新建会话',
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
  let activePicker = null;
  let banner = null;
  let openState = null;
  let activeHandoffs = [];
  let pollTimer = null;
  let eventListening = false;
  let legacyMigrated = false;
  let currentSessionId = '';
  let modalOpener = null;
  let statusTicket = 0;
  const pendingHandoffActions = new Set();
  const focusableControls = 'button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';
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
      desktopHooks.openTarget(handoff.targetId, handoff.targetEngine, handoff.targetTitle);
    } else if (phoneHooks?.openTarget) {
      phoneHooks.openTarget(handoff.targetId, handoff.targetEngine, handoff.targetTitle);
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
      h =>
        (h.sourceId === sid || (h.targetId && h.targetId === sid)) &&
        (!isTerminalPhase(h.phase) || (h.phase === 'failed' && h.targetCreateFailed && !h.targetId))
    );
    if (!relevant) {
      el.hidden = true;
      return;
    }
    const presentation = JSON.stringify([
      sid, relevant.id, relevant.revision, relevant.phase, relevant.sourceId, relevant.targetId,
      relevant.sourceTitle, relevant.targetTitle, relevant.sourceEngine, relevant.targetEngine,
      relevant.statusMessage, relevant.targetCreateFailed, pendingHandoffActions.has(relevant.id),
    ]);
    if (!el.hidden && el.dataset.lshPresentation === presentation) return;
    const active = document.activeElement;
    const focusedAction = el.dataset.lshHandoffId === relevant.id && el.contains?.(active)
      ? active?.dataset?.lshAction : null;
    el.dataset.lshPresentation = presentation;
    el.dataset.lshHandoffId = relevant.id;
    el.hidden = false;
    el.className = 'lsh-banner' + (
      relevant.phase === 'delivery_unknown' || relevant.phase === 'summary_needs_confirm'
        ? ' lsh-banner--warn'
        : relevant.phase === 'failed'
          ? ' lsh-banner--error'
          : ''
    );
    const copy = make('div', 'lsh-banner__copy');
    const targetDisplay = relevant.targetTitle || (relevant.targetEngine + '（将自动新建会话）');
    const dirLabel = relevant.sourceId === sid
      ? '正在转移至「' + targetDisplay + '」(' + relevant.targetEngine + ')'
      : '正接收来自「' + relevant.sourceTitle + '」(' + relevant.sourceEngine + ') 的转移';
    copy.append(
      make('div', 'lsh-banner__title', dirLabel + ' · ' + formatPhase(relevant.phase)),
      make('div', 'lsh-banner__detail', relevant.statusMessage || '')
    );
    const actions = make('div', 'lsh-banner__actions');
    appendHandoffActionButtons(actions, relevant, true);
    el.replaceChildren(copy, actions);
    if (focusedAction) {
      [...(actions.querySelectorAll?.('button') || [])]
        .find(button => button.dataset.lshAction === focusedAction)?.focus({ preventScroll: true });
    }
  }

  function appendHandoffActionButtons(container, handoff, compact = false) {
    const cls = 'lsh-btn' + (compact ? ' lsh-btn--sm' : '');
    const addBtn = (label, extraCls, onClick) => {
      const btn = make('button', cls + (extraCls ? ' ' + extraCls : ''), label);
      btn.type = 'button';
      const pending = pendingHandoffActions.has(handoff.id);
      if (compact) {
        // A pending action must remain focusable, but cannot submit again.
        btn.dataset.lshAction = label;
        btn.dataset.lshHandoffId = handoff.id;
        if (pending) btn.setAttribute('aria-disabled', 'true');
      } else {
        btn.disabled = pending;
      }
      btn.addEventListener('click', async e => {
        e.stopPropagation();
        if (pendingHandoffActions.has(handoff.id)) return;
        pendingHandoffActions.add(handoff.id);
        const repaint = () => {
          renderBanner();
          if (openState) renderModal();
        };
        repaint();
        try {
          await onClick();
        } finally {
          pendingHandoffActions.delete(handoff.id);
          repaint();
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
    if (handoff.phase === 'failed' && handoff.targetCreateFailed && !handoff.targetId) {
      addBtn('重试创建目标会话', 'lsh-btn--primary', () =>
        runReconcile(handoff, 'retry_create_target')
      );
    }
    if (handoff.phase === 'completed' && handoff.targetId) {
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
      if (!completedWithSourceWarning(updated)) {
        showToast(res?.detail || '已更新转移状态', updated?.phase === 'completed' ? 'success' : 'info');
      }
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

  function completedWithSourceWarning(handoff) {
    return handoff?.phase === 'completed' && handoff.sourceClosed === false && Boolean(handoff.error);
  }

  function handleCompletionTransition(handoff, autoSwitch = false) {
    if (!handoff || handoff.phase !== 'completed') return;
    if (announcedCompleted.has(handoff.id)) return;
    announcedCompleted.add(handoff.id);
    if (completedWithSourceWarning(handoff)) {
      showToast(handoff.statusMessage || '已投递，但源会话未完成收尾；无需重发', 'warning');
    } else {
      showToast('会话已成功转移至「' + handoff.targetTitle + '」', 'success');
    }
    if (autoSwitch && handoff.sourceId === currentSessionId) {
      jumpToTarget(handoff);
    }
  }

  async function refreshStatus() {
    const ticket = ++statusTicket;
    try {
      const res = await callBackend({ op: 'status', limit: 30 });
      if (ticket !== statusTicket) return;
      if (Array.isArray(res?.handoffs)) {
        const prevMap = new Map(activeHandoffs.map(h => [h.id, h]));
        activeHandoffs = res.handoffs.map(h => {
          const previous = prevMap.get(h.id);
          return previous && previous.revision > h.revision ? previous : h;
        });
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
      if (e.target !== overlay) return;
      if (activePicker) closePicker();
      else closeModal();
    });
    dialog = make('div', 'lsh-dialog' + (isDesktop() ? '' : ' lsh-dialog--mobile'));
    dialog.tabIndex = -1;
    dialog.setAttribute('role', 'dialog');
    dialog.setAttribute('aria-modal', 'true');
    dialog.setAttribute('aria-label', '跨客户端会话转移恢复');
    overlay.append(dialog);
    document.body.append(overlay);
    document.addEventListener('keydown', e => {
      if (!openState || e.defaultPrevented || e.isComposing || activePicker) return;
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        closeModal();
      } else if (e.key === 'Tab') {
        const controls = [...(dialog.querySelectorAll?.(focusableControls) || [])]
          .filter(el => el.tabIndex >= 0 && el.getClientRects().length);
        const first = controls[0];
        const last = controls.at(-1);
        const active = document.activeElement;
        if (!first || !controls.includes(active) || e.shiftKey && active === first || !e.shiftKey && active === last) {
          e.preventDefault();
          (e.shiftKey ? last || dialog : first || dialog).focus({ preventScroll: true });
        }
      }
    });
  }

  function closeModal() {
    closePicker(false);
    openState = null;
    if (overlay) overlay.hidden = true;
    const opener = modalOpener;
    modalOpener = null;
    if (opener?.isConnected && opener.getClientRects?.().length) {
      opener.focus({ preventScroll: true });
    } else if (!isDesktop()) {
      document.querySelector?.('.chat-more-entry')?.focus?.({ preventScroll: true });
    }
    schedulePolling();
  }

  function buildCreateSpecPayload(state) {
    const c = state?.targetCreate;
    if (!c || !c.engine) return undefined;
    const out = { engine: c.engine };
    if (c.workspace) out.workspace = c.workspace;
    if (c.transport) out.transport = c.transport;
    if (c.agentId) out.agentId = c.agentId;
    if (c.agentName) out.agentName = c.agentName;
    if (c.mode) out.mode = c.mode;
    if (c.model) out.model = c.model;
    if (c.effort) out.effort = c.effort;
    if (c.maxMode) out.maxMode = true;
    if (Array.isArray(c.modelParams) && c.modelParams.length) out.modelParams = c.modelParams;
    return out;
  }

  function normalizeComposeCatalog(raw) {
    const models = [];
    const rawModels = Array.isArray(raw?.models) ? raw.models : [];
    for (const item of rawModels) {
      if (typeof item === 'string') {
        if (item.trim()) models.push({ id: item.trim(), label: item.trim(), efforts: [] });
        continue;
      }
      if (!item || typeof item !== 'object') continue;
      const id = String(item.id || item.modelId || item.slug || item.model || item.name || '').trim();
      if (!id) continue;
      const label = String(item.displayName || item.label || item.name || id).trim();
      const rawEfforts = item.reasoningEfforts || item.efforts || item.supportedReasoningEfforts || [];
      const efforts = [];
      if (Array.isArray(rawEfforts)) {
        for (const ef of rawEfforts) {
          if (typeof ef === 'string' && ef.trim()) {
            efforts.push({ id: ef.trim(), label: ef.trim() });
          } else if (ef && typeof ef === 'object') {
            const eid = String(ef.effort || ef.id || ef.value || '').trim();
            if (eid) efforts.push({ id: eid, label: String(ef.label || ef.name || eid).trim() });
          }
        }
      }
      models.push({ id, label, efforts });
    }
    const modes = [];
    const rawModes = Array.isArray(raw?.modes) ? raw.modes : [];
    for (const item of rawModes) {
      if (typeof item === 'string') {
        if (item.trim()) modes.push({ id: item.trim(), label: item.trim() });
        continue;
      }
      if (!item || typeof item !== 'object') continue;
      const id = String(item.id || item.modeId || item.value || '').trim();
      if (!id) continue;
      const label = String(item.name || item.label || id).trim();
      modes.push({ id, label });
    }
    const topEfforts = [];
    if (Array.isArray(raw?.efforts)) {
      for (const ef of raw.efforts) {
        if (typeof ef === 'string' && ef.trim()) topEfforts.push({ id: ef.trim(), label: ef.trim() });
        else if (ef && typeof ef === 'object') {
          const eid = String(ef.effort || ef.id || ef.value || '').trim();
          if (eid) topEfforts.push({ id: eid, label: String(ef.label || ef.name || eid).trim() });
        }
      }
    }
    return {
      loading: false,
      error: raw?.reason || raw?.catalogError || '',
      models,
      modes,
      efforts: topEfforts,
    };
  }

  async function ensureModelCatalog() {
    if (!openState || !openState.advancedOpen || openState.targetMode !== 'create_new') return;
    const state = openState;
    const spec = state.targetCreate;
    if (!spec?.engine || spec.engine === 'grok-bot' || isAccountBlocked(state)) return;
    const key = [spec.engine, spec.transport || '', spec.workspace || ''].join('|');
    if (openState.modelCatalogKey === key && openState.modelCatalog) return;
    openState.modelCatalogKey = key;
    const loading = { loading: true, error: '', models: [], modes: [], efforts: [] };
    state.modelCatalog = loading;
    renderModal();
    try {
      const raw = await callBackend({
        op: 'compose_models',
        engine: spec.engine,
        transport: spec.transport || undefined,
        workspace: spec.workspace || undefined,
      });
      if (openState !== state || state.modelCatalog !== loading) return;
      openState.modelCatalog = normalizeComposeCatalog(raw);
      renderModal();
    } catch (err) {
      if (openState !== state || state.modelCatalog !== loading) return;
      openState.modelCatalog = {
        loading: false,
        error: err?.message || String(err),
        models: [],
        modes: [],
        efforts: [],
      };
      renderModal();
    }
  }

  async function loadPreview() {
    if (!openState) return;
    const state = openState;
    const ticket = ++state.ticket;
    openState.loading = true;
    openState.error = '';
    renderModal();
    try {
      const payload = {
        op: 'preview',
        sourceId: openState.sourceId,
        targetId: openState.targetMode === 'create_new' ? undefined : (openState.targetId || undefined),
        targetMode: openState.targetMode || undefined,
        targetCreate: openState.targetMode === 'create_new' ? buildCreateSpecPayload(openState) : undefined,
        mode: openState.mode || undefined,
        exportDir: openState.exportDir || undefined,
      };
      const preview = await callBackend(payload);
      if (openState !== state || state.ticket !== ticket) return;
      openState.preview = preview;
      openState.mode = preview.selectedMode || openState.mode;
      openState.targetMode = preview.targetMode || openState.targetMode || 'existing';
      if (openState.targetMode === 'existing' && preview.selectedTargetId) {
        openState.targetId = preview.selectedTargetId;
      }
      if (openState.targetMode === 'create_new') {
        openState.targetCreate = preview.selectedCreateSpec || null;
      }
      openState.loading = false;
      renderModal();
      if (openState.advancedOpen && openState.targetMode === 'create_new') {
        ensureModelCatalog();
      }
    } catch (err) {
      if (openState !== state || state.ticket !== ticket) return;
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
    const state = openState;
    try {
      const picked = await nativePickFolder(state?.preview?.exportDir || null);
      if (!picked || openState !== state) return;
      if (desktopHooks?.saveExportDir) {
        await desktopHooks.saveExportDir(picked);
      }
      if (openState === state && state) {
        state.exportDir = picked;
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
    const state = openState;
    try {
      await desktopHooks.saveExportDir(undefined);
      if (openState === state && state) {
        state.exportDir = '';
        await loadPreview();
      }
      showToast('已清除固定目录，转移时将再选位置', 'success');
    } catch (err) {
      showToast('清除失败：' + (err?.message || String(err)), 'error');
    }
  }

  async function pickTargetWorkspaceDir() {
    if (!isDesktop() || !openState) return;
    const state = openState;
    try {
      const startDir = state.targetCreate?.workspace || openState.preview?.defaultWorkspace || null;
      const picked = await window.__TAURI_INTERNALS__.invoke('pick_folder', {
        title: '选择自动新建目标会话的项目目录',
        startDir,
      });
      if (!picked || openState !== state) return;
      state.targetCreate = {
        ...(openState.targetCreate || {}),
        workspace: picked,
      };
      openState.modelCatalogKey = '';
      openState.modelCatalog = null;
      await loadPreview();
    } catch (err) {
      const msg = err?.message || String(err);
      if (!/cancel/i.test(msg)) showToast('选择目录失败：' + msg, 'error');
    }
  }

  function isAccountBlocked(state) {
    const engine = state?.targetCreate?.engine;
    return Boolean(engine && state.preview?.newClients?.some(client =>
      client.accountBlocked && client.defaultEngine === engine));
  }

  async function handleStartTransfer() {
    const state = openState;
    if (!state?.preview || state.loading || state.submitting) return;
    const isCreateNew = state.targetMode === 'create_new';
    if (!isCreateNew && !state.targetId) return;
    if (isCreateNew && (!state.preview.selectedCreateAvailable || !state.targetCreate?.engine || isAccountBlocked(state))) return;
    const payload = {
      op: 'start',
      operationId: genOpId('handoff-start'),
      sourceId: state.sourceId,
      targetMode: isCreateNew ? 'create_new' : 'existing',
      targetId: isCreateNew ? undefined : state.targetId,
      targetCreate: isCreateNew ? buildCreateSpecPayload(state) : undefined,
      mode: state.mode,
    };
    state.submitting = true;
    state.error = '';
    renderModal();
    try {
      let exportDir = state.exportDir || state.preview.exportDir || '';
      if (isDesktop() && !exportDir) {
        exportDir = await nativePickFolder(null);
        if (!exportDir || openState !== state) return;
      }
      const res = await callBackend({ ...payload, exportDir: exportDir || undefined });
      const handoff = res?.handoff;
      if (!handoff) throw new Error('未收到转移任务状态，请先到转移记录核对');
      upsertHandoff(handoff);
      if (handoff.phase === 'completed') {
        const current = openState === state;
        if (current) closeModal();
        handleCompletionTransition(handoff, current);
        return;
      }
      showToast(handoff.statusMessage || '转移任务已创建', 'success');
      if (openState === state) state.tab = 'history';
      schedulePolling();
    } catch (err) {
      const message = err?.message || String(err);
      // The backend rechecks Grok on submit. Refresh its card when that
      // check rejects a preview made before logout or an account switch.
      if (openState === state && payload.targetCreate?.engine === 'grok') {
        await loadPreview();
      }
      if (openState === state) state.error = message;
      if (!/cancel/i.test(message)) showToast('转移失败：' + message, 'error');
    } finally {
      state.submitting = false;
      if (openState === state) renderModal();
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


  const pickerIcons = {
    folder: 'M3 6h6l2 2h10v11H3z',
    model: 'M12 2l1.6 6.4L20 10l-6.4 1.6L12 18l-1.6-6.4L4 10l6.4-1.6L12 2zM19 15v5m-2.5-2.5h5',
    mode: 'M4 7h16M4 17h16M8 4v6m8 4v6',
    effort: 'M13 2 5 13h7l-1 9 8-11h-7z',
    agent: 'M4 5h16v12h-4l-4 3-4-3H4zM9 10h.01m6 0h.01',
    desktop: 'M3 4h18v12H3zM8 21h8m-4-5v5',
    silent: 'M4 4h16v16H4zM8 9l3 3-3 3m5 0h3',
    chevron: 'm6 9 6 6 6-6',
    check: 'm5 12 4 4L19 6',
  };

  function pickerIcon(name, cls = 'lsh-picker-icon') {
    const ns = 'http://www.w3.org/2000/svg';
    const svg = document.createElementNS(ns, 'svg');
    svg.setAttribute('class', cls);
    svg.setAttribute('aria-hidden', 'true');
    svg.setAttribute('viewBox', '0 0 24 24');
    const path = document.createElementNS(ns, 'path');
    path.setAttribute('d', pickerIcons[name]);
    svg.append(path);
    return svg;
  }

  function closePicker(restore = true) {
    if (!activePicker) return;
    const { tray, trigger, siblings } = activePicker;
    activePicker = null;
    tray.remove();
    for (const [node, wasInert] of siblings) node.inert = wasInert;
    trigger.setAttribute('aria-expanded', 'false');
    trigger.removeAttribute?.('aria-controls');
    if (restore) trigger.focus?.({ preventScroll: true });
  }

  function openPicker(trigger, field, snapshot) {
    const restored = Boolean(snapshot);
    snapshot ||= {};
    if (!openState || trigger.disabled || !trigger.isConnected) return;
    closePicker(false);
    const { label, items, value, icon, onPick, searchable } = field;
    const tray = make('div', 'lsh-picker-tray' + (restored ? '' : ' is-entering'));
    const panel = make('div', 'lsh-picker-panel');
    panel.id = 'lsh-picker-panel';
    panel.tabIndex = -1;
    panel.setAttribute('role', 'dialog');
    panel.setAttribute('aria-modal', 'true');
    panel.setAttribute('aria-label', '选择' + label);
    const heading = make('div', 'lsh-picker-header');
    const titles = make('div');
    titles.append(make('div', 'lsh-picker-kicker', '转移设置'), make('h4', 'lsh-picker-title', '选择' + label));
    const exit = make('button', 'lsh-close lsh-picker-close', '×');
    exit.type = 'button';
    exit.setAttribute('aria-label', '关闭选择面板');
    exit.addEventListener('click', () => closePicker());
    heading.append(titles, exit);
    panel.append(heading);
    let search = null;
    if (searchable) {
      search = make('input', 'lsh-picker-search');
      search.type = 'search';
      search.placeholder = icon === 'folder' ? '按项目名或路径筛选' : '筛选选项';
      search.setAttribute('aria-label', search.placeholder);
      search.value = snapshot.query || '';
      panel.append(search);
    }
    const list = make('div', 'lsh-picker-list');
    list.setAttribute('role', 'listbox');
    list.setAttribute('aria-label', label);
    const empty = make('p', 'lsh-picker-empty', '没有匹配的选项');
    empty.setAttribute('role', 'status');
    panel.append(list, empty);
    tray.append(panel);
    const siblings = [...dialog.children].map(node => [node, Boolean(node.inert)]);
    for (const [node] of siblings) node.inert = true;
    dialog.append(tray);
    activePicker = { trigger, tray, siblings, state: openState, search };
    trigger.setAttribute('aria-expanded', 'true');
    trigger.setAttribute('aria-controls', panel.id);
    tray.addEventListener('click', e => { if (e.target === tray) closePicker(); });

    let options = [], cursor = 0;
    const setCursor = (index, focus = false) => {
      if (!options.length) return;
      cursor = Math.max(0, Math.min(index, options.length - 1));
      options.forEach((option, i) => { option.tabIndex = i === cursor ? 0 : -1; });
      if (focus) {
        const option = options[cursor];
        option.focus?.({ preventScroll: true });
        const box = list.getBoundingClientRect?.(), row = option.getBoundingClientRect?.();
        if (box && row) {
          if (row.top < box.top) list.scrollTop -= box.top - row.top;
          else if (row.bottom > box.bottom) list.scrollTop += row.bottom - box.bottom;
        }
      }
    };
    const draw = () => {
      const q = (search?.value || '').trim().toLocaleLowerCase();
      options = [];
      list.replaceChildren();
      for (const item of items) {
        if (q && ![item.label, item.detail, item.value].some(text => String(text || '').toLocaleLowerCase().includes(q))) continue;
        const row = make('button', 'lsh-picker-option');
        row.type = 'button';
        row.dataset.optionValue = item.value;
        row.setAttribute('role', 'option');
        row.setAttribute('aria-selected', String(item.value === value));
        const copy = make('span', 'lsh-picker-option-copy');
        copy.append(make('span', 'lsh-picker-option-name', item.label));
        if (item.detail) copy.append(make('span', 'lsh-picker-option-detail', item.detail));
        row.append(copy, pickerIcon('check', 'lsh-picker-check'));
        row.addEventListener('click', () => {
          closePicker();
          if (item.value !== value) onPick(item.value);
        });
        list.append(row);
        options.push(row);
      }
      list.hidden = !options.length;
      empty.hidden = !!options.length;
      const preferred = options.findIndex(row => row.dataset.optionValue === (snapshot.option ?? value));
      setCursor(preferred < 0 ? 0 : preferred);
    };
    search?.addEventListener('input', draw);
    panel.addEventListener('keydown', e => {
      if (e.isComposing) return;
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        closePicker();
      } else if (e.key === 'Tab') {
        const order = [exit, search, options[cursor]].filter(Boolean);
        const index = order.indexOf(document.activeElement);
        e.preventDefault();
        order[(index < 0 ? (e.shiftKey ? order.length - 1 : 0) : (index + (e.shiftKey ? -1 : 1) + order.length) % order.length)].focus();
      } else if (e.key === 'ArrowDown' || e.key === 'ArrowUp' ||
          (e.target !== search && (e.key === 'Home' || e.key === 'End'))) {
        if (!options.length) return;
        e.preventDefault();
        setCursor(e.key === 'Home' ? 0 : e.key === 'End' ? options.length - 1
          : options.includes(e.target) ? cursor + (e.key === 'ArrowDown' ? 1 : -1) : cursor, true);
      }
    });
    draw();
    if (snapshot.focus === 'search' && search) search.focus?.({ preventScroll: true });
    else if (snapshot.focus === 'close') exit.focus?.({ preventScroll: true });
    else if (options.length) setCursor(cursor, true);
    else exit.focus?.({ preventScroll: true });
  }

  function renderPicker({ role, label, icon, items, value, empty, searchable, onPick }) {
    const el = make('button', 'lsh-picker-trigger');
    el.type = 'button';
    el.dataset.role = role;
    el.setAttribute('aria-haspopup', 'dialog');
    el.setAttribute('aria-expanded', 'false');
    const current = items.find(item => item.value === value);
    const shown = current || items[0];
    el.disabled = !items.length;
    const badge = make('span', 'lsh-picker-badge');
    badge.append(pickerIcon(icon));
    const copy = make('span', 'lsh-picker-copy');
    const caption = make('span', 'lsh-picker-caption', label);
    caption.id = 'lsh-picker-label-' + role;
    const title = make('span', 'lsh-picker-value', shown?.label || empty || '暂无选项');
    title.id = 'lsh-picker-value-' + role;
    copy.append(caption, title);
    if (shown?.detail) {
      const detail = make('span', 'lsh-picker-detail', shown.detail);
      detail.id = 'lsh-picker-detail-' + role;
      copy.append(detail);
      el.setAttribute('aria-describedby', detail.id);
    }
    el.setAttribute('aria-labelledby', caption.id + ' ' + title.id);
    el.title = [shown?.label, shown?.detail].filter(Boolean).join(' · ');
    el.append(badge, copy, pickerIcon('chevron', 'lsh-picker-chevron'));
    el.lshOpenPicker = snapshot => openPicker(el, { label, icon, items, value: shown?.value, onPick, searchable }, snapshot);
    el.addEventListener('click', () => el.lshOpenPicker());
    el.addEventListener('keydown', e => {
      if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp') return;
      e.preventDefault();
      el.lshOpenPicker();
    });
    return el;
  }

  function renderModal(resetScroll = false) {
    if (!overlay || !dialog || !openState) return;
    overlay.hidden = false;
    const oldPicker = activePicker;
    const active = document.activeElement;
    const pickerSnapshot = oldPicker?.state === openState ? {
      query: oldPicker.search?.value,
      option: active?.dataset?.optionValue,
      focus: active === oldPicker.search ? 'search'
        : active?.classList?.contains('lsh-picker-close') ? 'close' : 'option',
    } : null;
    closePicker(false);
    const focused = oldPicker?.trigger || active;
    const keepFocus = dialog.contains?.(focused);
    const targetFocus = focused?.dataset?.targetId;
    const bodyScroll = dialog.querySelector?.('.lsh-body')?.scrollTop || 0;
    const groupScroll = dialog.querySelector?.('.lsh-groups')?.scrollTop || 0;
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
    tabCompose.dataset.role = 'handoff-compose-tab';
    tabCompose.setAttribute('aria-pressed', String(state.tab === 'compose'));
    tabCompose.addEventListener('click', () => {
      if (state.tab === 'compose') return;
      state.tab = 'compose';
      renderModal(true);
    });
    const tabHistory = make(
      'button',
      'lsh-tab' + (state.tab === 'history' ? ' is-active' : ''),
      '转移进度与记录' + (activeCount ? ' (' + activeCount + ')' : '')
    );
    tabHistory.type = 'button';
    tabHistory.dataset.role = 'handoff-history-tab';
    tabHistory.setAttribute('aria-pressed', String(state.tab === 'history'));
    tabHistory.addEventListener('click', () => {
      if (state.tab === 'history') return;
      state.tab = 'history';
      renderModal(true);
      refreshStatus();
    });
    tabs.append(tabCompose, tabHistory);

    const body = make('div', 'lsh-body');

    function replacePane(footer) {
      dialog.replaceChildren(header, tabs, body, ...(footer ? [footer] : []));
      if (!resetScroll) {
        body.scrollTop = bodyScroll;
        const groups = body.querySelector?.('.lsh-groups');
        if (groups) groups.scrollTop = groupScroll;
      }
      if (!keepFocus) return;
      const candidates = [...(dialog.querySelectorAll?.(focusableControls) || [])].filter(el => el.tabIndex >= 0);
      const actionId = focused?.dataset?.lshHandoffId;
      const action = focused?.dataset?.lshAction;
      const replacement = candidates.find(el => {
        if (actionId && action) return el.dataset.lshHandoffId === actionId && el.dataset.lshAction === action;
        if (targetFocus) return el.dataset.targetId === targetFocus;
        if (focused?.dataset?.role) return el.dataset.role === focused.dataset.role;
        if (focused?.dataset?.variantId) return el.dataset.variantId === focused.dataset.variantId;
        return el.tagName === focused.tagName && el.className === focused.className && el.textContent === focused.textContent;
      });
      if (pickerSnapshot && replacement?.lshOpenPicker) replacement.lshOpenPicker(pickerSnapshot);
      else (focused === dialog ? dialog : replacement || closeBtn).focus?.({ preventScroll: true });
    }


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
          const routeWrap = make(
            'div',
            'lsh-history-card__route',
            h.sourceTitle +
              ' (' +
              h.sourceEngine +
              ') → ' +
              (h.targetTitle || h.targetEngine + '（新会话）') +
              ' (' +
              h.targetEngine +
              ')'
          );
          const badges = make('div', 'lsh-history-card__badges');
          if (h.targetCreated || h.targetMode === 'create_new') {
            badges.append(make('span', 'lsh-pill lsh-pill--new', '自动新建'));
          }
          const phaseText = formatPhase(h.phase);
          const phase = make('span', 'lsh-pill' + (h.phase === 'completed' ? ' lsh-pill--online' : ''), phaseText);
          phase.title = phaseText;
          badges.append(phase);
          top.append(routeWrap, badges);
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
      replacePane(footer);
      return;
    }

    if (!preview && state.loading) {
      body.append(make('div', 'lsh-empty', '正在检查各客户端能力与规则状态…'));
      replacePane();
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
        btn.dataset.role = 'handoff-compose-mode-' + m.mode;
        btn.setAttribute('aria-pressed', String(state.mode === m.mode));
        const radio = make('span', 'lsh-mode__radio');
        radio.setAttribute('aria-hidden', 'true');
        radio.append(pickerIcon('check'));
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

      // 3. 目标会话选择（支持「选择已有会话」与「自动新建会话」双模式）
      const totalExisting = (preview.groups || []).reduce((n, g) => n + g.sessions.length, 0);
      const isCreateNew = state.targetMode === 'create_new';
      const targetTitle = make('p', 'lsh-section-title');
      const seg = make('div', 'lsh-seg');
      seg.setAttribute('role', 'tablist');
      const segExisting = make(
        'button',
        'lsh-seg__btn' + (!isCreateNew ? ' is-active' : ''),
        '选择已有会话 (' + totalExisting + ')'
      );
      segExisting.type = 'button';
      segExisting.dataset.targetMode = 'existing';
      segExisting.addEventListener('click', () => {
        if (state.targetMode !== 'existing') {
          state.targetMode = 'existing';
          loadPreview();
        }
      });
      const segCreate = make(
        'button',
        'lsh-seg__btn' + (isCreateNew ? ' is-active' : ''),
        '自动新建会话'
      );
      segCreate.type = 'button';
      segCreate.dataset.targetMode = 'create_new';
      segCreate.addEventListener('click', () => {
        if (state.targetMode !== 'create_new') {
          state.targetMode = 'create_new';
          loadPreview();
        }
      });
      seg.append(segExisting, segCreate);
      targetTitle.append(make('span', '', '3. 选择目标（支持跨客户端）'), seg);
      body.append(targetTitle);

      if (!isCreateNew) {
        const groupsWrap = make('div', 'lsh-groups');
        groupsWrap.setAttribute('role', 'radiogroup');
        groupsWrap.setAttribute('aria-label', '已有目标会话');
        const availableTargets = (preview.groups || []).flatMap(group => group.sessions).filter(target => target.available);
        const tabTarget = availableTargets.find(target => target.id === state.targetId) || availableTargets[0];
        if (!preview.groups?.length) {
          const empty = make('div', 'lsh-empty', '没有其他可用的已有会话');
          groupsWrap.append(empty);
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
              row.tabIndex = tabTarget?.id === target.id ? 0 : -1;
              row.setAttribute('role', 'radio');
              row.setAttribute('aria-checked', state.targetId === target.id ? 'true' : 'false');
              row.setAttribute('aria-disabled', target.available ? 'false' : 'true');

              const radio = make('span', 'lsh-mode__radio');
              radio.setAttribute('aria-hidden', 'true');
              radio.append(pickerIcon('check'));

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
                const selectTarget = () => {
                  if (openState === state && !state.submitting && state.targetId !== target.id) {
                    state.targetId = target.id;
                    loadPreview();
                  }
                };
                row.addEventListener('click', selectTarget);
                row.addEventListener('keydown', e => {
                  if (e.target !== row) return;
                  if ([' ', 'Enter'].includes(e.key)) {
                    e.preventDefault();
                    selectTarget();
                    return;
                  }
                  const step = { ArrowDown: 1, ArrowRight: 1, ArrowUp: -1, ArrowLeft: -1 }[e.key];
                  if (!step) return;
                  e.preventDefault();
                  const index = availableTargets.indexOf(target);
                  const next = availableTargets[(index + step + availableTargets.length) % availableTargets.length];
                  const nextRow = [...groupsWrap.querySelectorAll('[data-target-id]')]
                    .find(candidate => candidate.dataset.targetId === next.id);
                  if (nextRow && nextRow !== row) {
                    nextRow.focus();
                    nextRow.click();
                  }
                });
              }
              gEl.append(row);
            }
            groupsWrap.append(gEl);
          }
        }
        const switchHint = make('div', 'lsh-switch-hint');
        const switchBtn = make('button', 'lsh-btn lsh-btn--sm', '自动新建目标会话');
        switchBtn.type = 'button';
        switchBtn.addEventListener('click', () => {
          state.targetMode = 'create_new';
          loadPreview();
        });
        switchHint.append(make('span', '', '想转移到新客户端？可直接自动创建新会话'), switchBtn);
        body.append(groupsWrap, switchHint);
      } else {
        const newClients = preview.newClients || [];
        const currentSpec = state.targetCreate || preview.selectedCreateSpec || {};
        const selectedClient =
          newClients.find(
            c => !c.accountBlocked && (
              c.defaultEngine === currentSpec.engine ||
              (c.variants || []).some(v => v.engine === currentSpec.engine))
          );

        const grid = make('div', 'lsh-client-grid');
        for (const client of newClients) {
          const isSelected = selectedClient && selectedClient.id === client.id;
          const card = make(
            'button',
            'lsh-client-card' +
              (isSelected ? ' is-active' : '') +
              (client.available ? '' : ' is-unavailable')
          );
          card.type = 'button';
          card.dataset.newClient = client.id;
          card.dataset.role = 'handoff-client-' + client.id;
          card.setAttribute('aria-pressed', String(Boolean(isSelected)));
          if (client.accountBlocked) card.setAttribute('aria-disabled', 'true');
          card.dataset.engine = client.defaultEngine;
          const head = make('div', 'lsh-client-card__head');
          head.append(clientIconNode(client.id), make('span', '', client.label));
          if (isSelected) head.append(pickerIcon('check', 'lsh-picker-icon lsh-client-card__selected'));
          const badges = make('div', 'lsh-client-card__badges');
          badges.append(
            make(
              'span',
              'lsh-pill ' + (client.available && !client.accountBlocked ? 'lsh-pill--online' : 'lsh-pill--warn'),
              client.available && !client.accountBlocked ? '可新建' : client.accountBlocked ? '未确认登录' : '需调整'
            ),
            make(
              'span',
              'lsh-pill ' + (client.deliveryFormat === 'inline' ? 'lsh-pill--inline' : 'lsh-pill--file'),
              client.deliveryFormat === 'inline' ? '已内联' : '文件引用'
            )
          );
          card.append(head, badges);
          if (client.accountBlocked) {
            card.append(make('span', 'lsh-client-card__reason',
              client.unavailableReason || '请先在电脑上登录 Grok CLI'));
          }
          card.addEventListener('click', () => {
            if (client.accountBlocked || state.submitting) return;
            const nextAgent = (client.agents || []).find(a => !a.hasExistingSession);
            state.targetCreate = {
              engine: client.defaultEngine,
              workspace: state.targetCreate?.workspace || preview.defaultWorkspace || '',
              transport: client.defaultTransport || '',
              agentId: nextAgent?.agentId || '',
              agentName: nextAgent?.name || '',
              mode: '',
              model: '',
              effort: '',
              maxMode: false,
              modelParams: [],
            };
            state.modelCatalogKey = '';
            state.modelCatalog = null;
            loadPreview();
          });
          grid.append(card);
        }
        body.append(grid);
        if (!selectedClient && !newClients.some(client => client.available && !client.accountBlocked)) {
          body.append(make('div', 'lsh-alert', '当前没有可自动新建的客户端。请先登录或调整目标客户端。'));
        }

        if (selectedClient) {
          const cfg = make('div', 'lsh-create-card');

          if (!preview.selectedCreateAvailable && preview.selectedCreateReason) {
            cfg.append(make('div', 'lsh-alert', preview.selectedCreateReason));
          }

          const configHeader = make('div', 'lsh-config-header');
          configHeader.append(make('span','lsh-config-kicker','新建目标'),
            make('h4','lsh-config-title','目标会话设置'));
          cfg.prepend(configHeader);

          if (Array.isArray(selectedClient.variants) && selectedClient.variants.length > 1) {
            const vField = make('div', 'lsh-field');
            const label = selectedClient.id === 'chatgpt' ? 'ChatGPT 通道' : '客户端形态';
            vField.append(make('span', 'lsh-field__label', label));
            const pills = make('div', 'lsh-variant-pills');
            pills.setAttribute('role', 'group');
            pills.setAttribute('aria-label', label);
            for (const v of selectedClient.variants) {
              const active = currentSpec.engine === v.engine &&
                (!v.transport || (currentSpec.transport || 'desktop') === v.transport);
              const pill = make('button', 'lsh-variant-pill' + (active ? ' is-active' : '') + (v.available ? '' : ' is-disabled'));
              pill.type = 'button';
              pill.dataset.variantId = v.id;
              pill.setAttribute('aria-pressed', String(active));
              if (v.unavailableReason) pill.title = v.unavailableReason;
              const name = v.label.replace(/^ChatGPT\s+/, '');
              const icon = v.transport === 'silent' || v.engine === 'kiro' ? 'silent' : 'desktop';
              pill.append(pickerIcon(icon), make('span','lsh-variant-name',name),
                pickerIcon('check','lsh-picker-check'));
              pill.addEventListener('click', () => {
                if (active) return;
                state.targetCreate = { ...(state.targetCreate || {}), engine: v.engine,
                  transport: v.transport || '', mode: '', model: '', effort: '' };
                state.modelCatalogKey = '';
                state.modelCatalog = null;
                loadPreview();
              });
              pills.append(pill);
            }
            vField.append(pills);
            cfg.append(vField);
          }

          if (selectedClient.requiresWorkspace) {
            const wsRow = make('div', 'lsh-field__row');
            const choices = preview.workspaceChoices || [];
            const currentWs = currentSpec.workspace || preview.defaultWorkspace || '';
            const items = choices.map(ch => ({
              value: ch.path,
              label: ch.name || ch.path.split(/[\\/]/).filter(Boolean).at(-1) || ch.path,
              detail: ch.path + (currentSpec.engine === 'cursor' && ch.hasCursorWindow ? ' · Cursor 在线' : ''),
            }));
            if (currentWs && !items.some(item => item.value === currentWs)) {
              items.unshift({ value: currentWs, label: currentWs.split(/[\\/]/).filter(Boolean).at(-1) || currentWs, detail: currentWs });
            }
            wsRow.append(renderPicker({
              role: 'target-workspace', label: '目标项目目录', icon: 'folder', items, value: currentWs,
              empty: '暂无已知项目目录', searchable: items.length > 4,
              onPick: workspace => {
                state.targetCreate = { ...(state.targetCreate || {}), workspace };
                state.modelCatalogKey = '';
                state.modelCatalog = null;
                loadPreview();
              },
            }));
            if (isDesktop()) {
              const pickWsBtn = make('button', 'lsh-btn lsh-btn--sm lsh-folder-button', '浏览目录');
              pickWsBtn.type = 'button';
              pickWsBtn.addEventListener('click', pickTargetWorkspaceDir);
              wsRow.append(pickWsBtn);
            }
            cfg.append(wsRow);
          }

          if (selectedClient.id === 'grok-bot') {
            const unbound = (selectedClient.agents || []).filter(a => !a.hasExistingSession);
            if (unbound.length) {
              cfg.append(renderPicker({
                role: 'target-agent', label: 'Bot Agent', icon: 'agent',
                items: unbound.map(a => ({ value: a.agentId, label: a.name || a.agentId, detail: a.agentId })),
                value: currentSpec.agentId || unbound[0].agentId, searchable: unbound.length > 7,
                onPick: agentId => {
                  const hit = unbound.find(a => a.agentId === agentId);
                  state.targetCreate = { ...(state.targetCreate || {}), agentId, agentName: hit?.name || '' };
                  loadPreview();
                },
              }));
            } else {
              const backBtn = make('button', 'lsh-btn lsh-btn--sm', '切回「选择已有会话」');
              backBtn.type = 'button';
              backBtn.addEventListener('click', () => {
                state.targetMode = 'existing';
                loadPreview();
              });
              cfg.append(backBtn);
            }
          }

          if (selectedClient.autoWritesRules && preview.selectedCreateAvailable) {
            cfg.append(make('div', 'lsh-create-hint', '自动新建会话时将同步补齐目标工作区的 Linger 规则文件。'));
          }

          // 折叠高级选项：模型 / 模式 / 思考强度
          if (selectedClient.supportsModelOptions) {
            const advBtn = make('button', 'lsh-advanced-toggle');
            advBtn.type = 'button';
            advBtn.dataset.role = 'advanced-toggle';
            advBtn.setAttribute('aria-expanded', String(state.advancedOpen));
            const advCopy = make('span', 'lsh-advanced-copy');
            advCopy.append(make('span', 'lsh-advanced-title', '高级选项'),
              make('span', 'lsh-advanced-caption', '模型、模式与思考强度'));
            advBtn.append(pickerIcon('mode'), advCopy, pickerIcon('chevron','lsh-picker-chevron'));
            advBtn.addEventListener('click', () => {
              state.advancedOpen = !state.advancedOpen;
              renderModal();
              if (state.advancedOpen) ensureModelCatalog();
            });
            cfg.append(advBtn);

            if (state.advancedOpen) {
              const cat = state.modelCatalog;
              if (!cat || cat.loading) {
                cfg.append(make('div', 'lsh-create-hint', '正在读取目标客户端可选模型…'));
              } else {
                if (cat.error && !cat.models.length && !cat.modes.length) {
                  cfg.append(make('div', 'lsh-create-hint', '未读到可选模型（将沿用客户端默认）：' + cat.error));
                }
                const advGrid = make('div', 'lsh-advanced-grid');
                const optionItems = (rows, label) => [{value:'', label},
                  ...rows.map(row => ({value:row.id, label:row.label}))];
                if (cat.models.length) advGrid.append(renderPicker({
                  role:'target-model', label:'模型', icon:'model', value:currentSpec.model || '',
                  items:optionItems(cat.models,'沿用客户端默认'), searchable:cat.models.length > 7,
                  onPick:model => {
                    state.targetCreate = { ...(state.targetCreate || {}), model, effort:'' };
                    renderModal();
                  },
                }));
                if (cat.modes.length) advGrid.append(renderPicker({
                  role:'target-mode', label:'模式', icon:'mode', value:currentSpec.mode || '',
                  items:optionItems(cat.modes,'沿用客户端默认'),
                  onPick:mode => {
                    state.targetCreate = { ...(state.targetCreate || {}), mode };
                    renderModal();
                  },
                }));
                const chosenModel = cat.models.find(m => m.id === currentSpec.model);
                const effortChoices = chosenModel?.efforts?.length ? chosenModel.efforts : cat.efforts;
                if (effortChoices?.length) advGrid.append(renderPicker({
                  role:'target-effort', label:'思考强度', icon:'effort', value:currentSpec.effort || '',
                  items:optionItems(effortChoices,'沿用默认'),
                  onPick:effort => {
                    state.targetCreate = { ...(state.targetCreate || {}), effort };
                    renderModal();
                  },
                }));
                if (advGrid.childNodes.length) {
                  cfg.append(advGrid);
                }
              }
            }
          }

          body.append(cfg);
        }
      }

      // 4. 目标消息预览（后端同一函数生成）
      const hasPreviewTarget = isCreateNew ? !!preview.selectedCreateSpec && !isAccountBlocked(state) : !!state.targetId;
      if (hasPreviewTarget && preview.previewPrompt) {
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

    const isCreateMode = state.targetMode === 'create_new';
    const selectedTarget = (preview?.groups || [])
      .flatMap(g => g.sessions)
      .find(t => t.id === state.targetId);
    const targetReady = isCreateMode
      ? !!preview?.selectedCreateAvailable && !!state.targetCreate?.engine && !isAccountBlocked(state)
      : !!selectedTarget?.available;
    const canStart =
      !!preview?.sourceAvailable &&
      targetReady &&
      !state.submitting &&
      !state.loading;

    const footer = make('div', 'lsh-footer');
    const cancelBtn = make('button', 'lsh-btn', '取消');
    cancelBtn.type = 'button';
    cancelBtn.addEventListener('click', closeModal);
    const confirmBtn = make(
      'button',
      'lsh-btn lsh-btn--primary',
      state.submitting
        ? (isCreateMode ? '正在新建并转移…' : '正在处理…')
        : (isCreateMode ? '新建会话并转移' : '开始转移')
    );
    confirmBtn.type = 'button';
    confirmBtn.disabled = !canStart;
    confirmBtn.addEventListener('click', handleStartTransfer);
    footer.append(cancelBtn, confirmBtn);

    replacePane(footer);
  }

  async function openForSession(sourceId) {
    if (!sourceId) {
      showToast('请先选择一个会话', 'warning');
      return;
    }
    currentSessionId = sourceId;
    ensureModalDom();
    if (!openState) modalOpener = document.activeElement;
    if (isDesktop()) {
      ensureDesktopListener();
      migrateLegacyOutbox();
    }
    openState = {
      sourceId,
      targetId: '',
      targetMode: '',
      targetCreate: null,
      advancedOpen: false,
      modelCatalogKey: '',
      modelCatalog: null,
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
    dialog.focus?.({ preventScroll: true });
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
