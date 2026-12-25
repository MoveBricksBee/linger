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
  let statusPending = 0;
  let statusError = '';
  const startingSources = new Set();
  const unconfirmedStarts = new Map();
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
    let result;
    if (isDesktop()) {
      result = await window.__TAURI_INTERNALS__.invoke('session_handoff_request', { request: payload });
    } else if (phoneHooks?.request) {
      result = await phoneHooks.request(payload);
    } else {
      throw new Error('会话转移服务暂不可用');
    }
    if (result?.ok === false) throw new Error(result.error || result.detail || '请求未成功，请稍后重试');
    return result;
  }

  // Delivery metadata may be added by the desktop store while hydrating an old queue.
  function legacyRowKey(sessionId, row) {
    if (!row || (row.type !== 'restore' && !row.targetHandoff)) return null;
    return JSON.stringify([sessionId, row._key, row.draft, row.targetHandoff]);
  }

  function extractLegacyRestoreItems(rawJson) {
    const items = [], keys = [];
    let parsed;
    try { parsed = JSON.parse(rawJson); } catch { return { items, keys }; }
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return { items, keys };
    for (const [sessionId, rows] of Object.entries(parsed)) {
      if (!Array.isArray(rows)) continue;
      for (const row of rows) {
        const key = legacyRowKey(sessionId, row);
        if (!key) continue;
        const th = row.targetHandoff || {};
        keys.push(key);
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
      }
    }
    return { items, keys };
  }

  function pruneMigratedRows(queues, keys) {
    if (!queues || typeof queues !== 'object' || Array.isArray(queues)) return false;
    const remaining = new Map();
    for (const key of keys) remaining.set(key, (remaining.get(key) || 0) + 1);
    let changed = false;
    for (const [id, rows] of Object.entries(queues)) {
      if (!Array.isArray(rows)) continue;
      const kept = rows.filter(row => {
        const key = legacyRowKey(id, row);
        const count = remaining.get(key);
        if (!count) return true;
        remaining.set(key, count - 1);
        return false;
      });
      if (kept.length === rows.length) continue;
      changed = true;
      if (kept.length) queues[id] = kept;
      else delete queues[id];
    }
    return changed;
  }

  async function migrateLegacyOutbox() {
    if (legacyMigrated || !isDesktop()) return;
    try {
      // Access to the property itself can throw for a restricted origin.
      const storage = typeof localStorage === 'undefined' ? null : localStorage;
      if (!storage) return;
      legacyMigrated = true;
      const raw = storage.getItem(OUTBOX_STORAGE_KEY);
      const { items, keys } = extractLegacyRestoreItems(raw);
      if (!items.length) return;
      const res = await callBackend({ op: 'migrate_legacy', items });
      if (res?.ok) {
        // Older hosts only report totals. Never guess which rows a partial migration accepted.
        const accepted = Array.isArray(res.migratedIndices)
          ? res.migratedIndices.filter(i => Number.isInteger(i) && i >= 0 && i < keys.length).map(i => keys[i])
          : res.migrated?.length === items.length && !res.skipped?.length ? keys : [];
        const latest = JSON.parse(storage.getItem(OUTBOX_STORAGE_KEY) || '{}');
        if (pruneMigratedRows(latest, accepted)) {
          if (Object.keys(latest).length) storage.setItem(OUTBOX_STORAGE_KEY, JSON.stringify(latest));
          else storage.removeItem(OUTBOX_STORAGE_KEY);
        }
        pruneMigratedRows(desktopHooks?.getOutbox?.(), accepted);
        if (res.skipped?.length) showToast('有 ' + res.skipped.length + ' 条旧转移未迁移，已保留在待发队列', 'info');
        if (Array.isArray(res.migrated) && res.migrated.length > 0) {
          showToast('已将 ' + res.migrated.length + ' 条旧转移任务迁移至后端执行', 'info');
          await refreshStatus();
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

  async function jumpToTarget(handoff) {
    if (!handoff?.targetId) return;
    const hooks = desktopHooks || phoneHooks;
    try {
      await hooks?.openTarget?.(handoff.targetId, handoff.targetEngine, handoff.targetTitle);
    } catch (err) {
      showToast('打开目标会话失败，请从转移记录重试。' + actionError(err), 'error');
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

    if ((handoff.phase === 'summary_requested' || handoff.phase === 'summary_needs_confirm')
        && !handoff.error?.startsWith('pending_summary_send:')) {
      addBtn(handoff.pendingSummary ? '重试保存摘要' : '我已确认写完', 'lsh-btn--primary', () =>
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
    if ((handoff.phase === 'completed' || (handoff.phase === 'cancelled' && handoff.targetCreated)) && handoff.targetId) {
      addBtn('前往目标会话', 'lsh-btn--primary', () => {
        closeModal();
        jumpToTarget(handoff);
      });
    }
    const inFlight = ['delivering', 'delivered'].includes(handoff.phase) ||
      handoff.phase === 'exporting' && handoff.summaryPath;
    if (!inFlight && !isTerminalPhase(handoff.phase)) {
      addBtn(handoff.phase === 'delivery_unknown' ? '强制取消' : '取消', 'lsh-btn--danger', () =>
        runCancel(handoff, handoff.phase === 'delivery_unknown')
      );
    }
  }

  async function runReconcile(handoff, confirmAction) {
    const scope = phoneHooks;
    try {
      const res = await callBackend({
        op: 'reconcile',
        handoffId: handoff.id,
        operationId: genOpId('handoff-rec'),
        expectedRevision: handoff.revision,
        confirmAction: confirmAction || undefined,
      });
      if (scope !== phoneHooks) return;
      if (!res?.handoff?.id) throw new Error(res?.error || '未收到核对结果');
      const updated = upsertHandoff(res.handoff);
      if (updated.phase === 'completed') {
        handleCompletionTransition(updated, true);
      } else {
        notifyPhase(updated, res.detail);
      }
    } catch (err) {
      if (scope === phoneHooks) showToast('核对失败：' + actionError(err), 'error');
    } finally {
      if (scope === phoneHooks) await refreshStatus();
    }
  }

  async function runCancel(handoff, force) {
    const scope = phoneHooks;
    try {
      const res = await callBackend({
        op: 'cancel',
        handoffId: handoff.id,
        operationId: genOpId('handoff-cancel'),
        expectedRevision: handoff.revision,
        force: !!force,
      });
      if (scope !== phoneHooks) return;
      if (!res?.handoff?.id) throw new Error(res?.error || '未收到取消结果');
      const updated = upsertHandoff(res.handoff);
      if (updated.phase === 'cancelled') showToast(updated.statusMessage || '已取消转移任务', 'info');
      else if (updated.phase === 'completed') handleCompletionTransition(updated, true);
      else notifyPhase(updated);
    } catch (err) {
      if (scope === phoneHooks) showToast('取消失败：' + actionError(err), 'error');
    } finally {
      if (scope === phoneHooks) await refreshStatus();
    }
  }

  function actionError(err) {
    const message = err?.message || String(err);
    return message.includes('handoff_revision_conflict') ? '任务进度已变化，请按最新状态重试' : message;
  }

  function notifyPhase(handoff, detail) {
    const kind = handoff.phase === 'failed' ? 'error'
      : ['delivery_unknown', 'summary_needs_confirm'].includes(handoff.phase) ? 'warning' : 'info';
    showToast(handoff.statusMessage || handoff.error || detail || formatPhase(handoff.phase), kind);
  }

  function newestRecord(previous, incoming) {
    if (!previous) return incoming;
    if (previous.revision > incoming.revision) return previous;
    if (previous.revision === incoming.revision && isTerminalPhase(previous.phase) && !isTerminalPhase(incoming.phase)) {
      return previous;
    }
    return incoming;
  }

  function historyLabel() {
    const count = activeHandoffs.filter(h => !isTerminalPhase(h.phase)).length;
    return '转移进度与记录' + (count ? ' (' + count + ')' : '');
  }

  function renderStatus() {
    renderBanner();
    schedulePolling();
    if (!openState) return;
    if (openState.tab === 'history') {
      renderModal();
      return;
    }
    // A status poll must not replace a live picker, an IME composition or
    // text being read/selected. Only the count and availability may change.
    const tab = dialog?.querySelector?.('[data-role=handoff-history-tab]');
    const label = historyLabel();
    if (tab && tab.textContent !== label) tab.textContent = label;
    const submit = dialog?.querySelector?.('.lsh-footer .lsh-btn--primary');
    if (submit) {
      submit.disabled = !canStartTransfer(openState);
      updateFooterHint(openState);
    }
  }

  function upsertHandoff(item) {
    if (!item?.id) return;
    const idx = activeHandoffs.findIndex(h => h.id === item.id);
    const previous = activeHandoffs[idx];
    const newest = newestRecord(previous, item);
    if (previous && newest === previous) return previous;
    // An older snapshot may predate the entire task, not just its revision.
    ++statusTicket;
    if (idx >= 0) activeHandoffs[idx] = newest;
    else activeHandoffs.unshift(newest);
    renderStatus();
    return newest;
  }

  function completedWithSourceWarning(handoff) {
    return handoff?.phase === 'completed' && handoff.sourceClosed === false && Boolean(handoff.error);
  }

  function handleCompletionTransition(handoff, autoSwitch = false) {
    if (!handoff || handoff.phase !== 'completed' || announcedCompleted.has(handoff.id)) return;
    announcedCompleted.add(handoff.id);
    if (completedWithSourceWarning(handoff)) {
      showToast(handoff.statusMessage || '已投递，但源会话未完成收尾，无需重发', 'warning');
    } else {
      showToast('会话已成功转移至「' + handoff.targetTitle + '」', 'success');
    }
    if (autoSwitch && handoff.sourceId === currentSessionId && handoff.targetId) {
      if (openState?.sourceId === handoff.sourceId) closeModal();
      jumpToTarget(handoff);
    }
  }

  async function refreshStatus() {
    const ticket = ++statusTicket;
    statusPending = ticket;
    try {
      const res = await callBackend({ op: 'status', limit: 30 });
      if (ticket !== statusTicket) return;
      if (!Array.isArray(res?.handoffs)) throw new Error(res?.error || '未收到转移记录');
      const prevMap = new Map(activeHandoffs.map(h => [h.id, h]));
      const next = res.handoffs.map(h => newestRecord(prevMap.get(h.id), h));
      const changed = statusError || next.length !== activeHandoffs.length || next.some((h, i) => {
        const old = activeHandoffs[i];
        return old.id !== h.id || old.revision !== h.revision || old.phase !== h.phase ||
          old.statusMessage !== h.statusMessage || old.targetId !== h.targetId || old.targetTitle !== h.targetTitle;
      });
      statusError = '';
      activeHandoffs = next;
      for (const h of next) {
        const prev = prevMap.get(h.id);
        if (prev && !isTerminalPhase(prev.phase) && h.phase === 'completed') {
          handleCompletionTransition(h, true);
        }
      }
      if (changed) renderStatus();
      else schedulePolling();
    } catch (err) {
      if (ticket !== statusTicket) return;
      const message = actionError(err);
      if (message !== statusError) {
        statusError = message;
        if (openState?.tab === 'history') renderModal();
      }
      schedulePolling();
    } finally {
      if (statusPending === ticket) statusPending = 0;
    }
  }

  function schedulePolling() {
    const hasActive = activeHandoffs.some(h => !isTerminalPhase(h.phase));
    const needed = hasActive || !!statusError && !!openState;
    if (needed && !pollTimer) {
      pollTimer = setInterval(() => {
        if (!statusPending) refreshStatus();
      }, 2500);
    } else if (!needed && pollTimer) {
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
          const updated = upsertHandoff(h);
          if (prev && !isTerminalPhase(prev.phase) && updated?.phase === 'completed') {
            handleCompletionTransition(updated, true);
          }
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
    if (!openState) return;
    closePicker(false, true);
    phoneHooks?.hideChatPanel?.('handoff');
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
    state.previewError = '';
    const ticket = ++state.ticket;
    const requestedSpec = state.targetCreate;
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
      if (!Array.isArray(preview?.modes) || !Array.isArray(preview?.groups) ||
          preview.groups.some(g => !Array.isArray(g?.sessions))) {
        throw new Error(preview?.error || '未收到完整的会话预览');
      }
      if (preview.sourceId && preview.sourceId !== state.sourceId) throw new Error('源会话已变化');
      if (payload.targetId && preview.selectedTargetId && preview.selectedTargetId !== payload.targetId) {
        throw new Error('目标会话已变化，请重新选择');
      }
      openState.preview = preview;
      openState.mode = preview.selectedMode || openState.mode;
      openState.targetMode = preview.targetMode || openState.targetMode || 'existing';
      if (openState.targetMode === 'existing') {
        openState.targetId = preview.selectedTargetId || '';
      }
      // Advanced edits replace the spec without starting another preview.
      if (openState.targetMode === 'create_new' && state.targetCreate === requestedSpec) {
        openState.targetCreate = preview.selectedCreateSpec || null;
      }
      openState.loading = false;
      renderModal();
      if (openState.advancedOpen && openState.targetMode === 'create_new') {
        ensureModelCatalog();
      }
    } catch (err) {
      if (openState !== state || state.ticket !== ticket) return;
      state.loading = false;
      // Retain the controls for recovery but invalidate all delivery content.
      state.previewError = actionError(err);
      renderModal(true);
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

  function changeTargetWorkspace(state, workspace) {
    const current = state.targetCreate || {};
    if (workspace === current.workspace) return;
    state.targetCreate = { ...current, workspace, model: '', mode: '', effort: '', maxMode: false, modelParams: [] };
    state.modelCatalogKey = '';
    state.modelCatalog = null;
    return loadPreview();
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
      await changeTargetWorkspace(state, picked);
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

  function canStartTransfer(state) {
    const preview = state?.preview;
    if (!preview?.sourceAvailable || state.loading || state.previewError || state.submitting || state.writingRules ||
        startingSources.has(state.sourceId) || state.sourceId !== currentSessionId) return false;
    if (!preview.modes?.some(option => option.mode === state.mode && option.available)) return false;
    if (activeHandoffs.some(h => !isTerminalPhase(h.phase) &&
        (h.sourceId === state.sourceId || h.targetId === state.sourceId))) return false;
    if (state.targetMode === 'create_new') {
      return !!(preview.selectedCreateAvailable && state.targetCreate?.engine && !isAccountBlocked(state));
    }
    return !state.selectionHidden && !!state.targetId && state.targetId === preview.selectedTargetId &&
      preview.groups.some(g => g.sessions.some(t => t.id === state.targetId && t.available)) &&
      !activeHandoffs.some(h => !isTerminalPhase(h.phase) &&
        (h.sourceId === state.targetId || h.targetId === state.targetId));
  }

  async function handleStartTransfer() {
    const state = openState;
    if (!canStartTransfer(state)) return;
    const scope = phoneHooks;
    const isCreateNew = state.targetMode === 'create_new';
    const payload = {
      op: 'start',
      sourceId: state.sourceId,
      targetMode: isCreateNew ? 'create_new' : 'existing',
      targetId: isCreateNew ? undefined : state.targetId,
      targetCreate: isCreateNew ? buildCreateSpecPayload(state) : undefined,
      mode: state.mode,
    };
    startingSources.add(state.sourceId);
    state.submitting = true;
    state.error = '';
    renderModal();
    try {
      let exportDir = state.exportDir || state.preview.exportDir || '';
      if (isDesktop() && !exportDir) {
        exportDir = await nativePickFolder(null);
        if (!exportDir || openState !== state) return;
      }
      if (openState !== state || scope !== phoneHooks || currentSessionId !== state.sourceId) return;
      payload.exportDir = exportDir || undefined;
      // A lost HTTP reply is not evidence that the backend rejected the
      // start. Replay the same operation only for the identical request.
      const key = JSON.stringify(payload);
      const previous = unconfirmedStarts.get(state.sourceId);
      const operationId = previous?.key === key ? previous.operationId : genOpId('handoff-start');
      unconfirmedStarts.set(state.sourceId, { key, operationId });
      let record;
      try {
        const res = await callBackend({ ...payload, operationId });
        record = res?.handoff;
        if (!record?.id || (record.operationId && record.operationId !== operationId) ||
            (record.sourceId && record.sourceId !== state.sourceId)) {
          throw new Error(res?.error || '未收到本次转移状态，请先到转移记录核对');
        }
      } catch (err) {
        if (scope !== phoneHooks) return;
        await refreshStatus();
        record = activeHandoffs.find(h => h.operationId === operationId && h.sourceId === state.sourceId);
        if (!record) throw err;
      }
      if (scope !== phoneHooks) return;
      unconfirmedStarts.delete(state.sourceId);
      const handoff = upsertHandoff(record);
      if (handoff.phase === 'completed') {
        handleCompletionTransition(handoff, openState === state);
        return;
      }
      notifyPhase(handoff);
      if (openState === state) state.tab = 'history';
    } catch (err) {
      if (scope !== phoneHooks) return;
      const message = actionError(err);
      // The backend rechecks Grok on submit. Refresh its card when that
      // check rejects a preview made before logout or an account switch.
      if (openState === state && payload.targetCreate?.engine === 'grok') {
        await loadPreview();
      }
      if (openState === state) state.error = message;
      if (!/cancel/i.test(message)) showToast('转移失败：' + message, 'error');
    } finally {
      if (scope === phoneHooks) startingSources.delete(state.sourceId);
      state.submitting = false;
      if (openState === state) renderModal(state.tab === 'history');
      else if (openState?.sourceId === state.sourceId) renderStatus();
    }
  }

  async function handleWriteTargetRules(workspace) {
    const state = openState;
    if (!state || state.submitting || state.writingRules) return;
    state.writingRules = workspace;
    renderModal();
    try {
      await callBackend({ op: 'write_rules', workspace });
      if (openState !== state) return;
      showToast('已写入目标工作区 Linger 规则', 'success');
      if (!state.submitting) await loadPreview();
    } catch (err) {
      if (openState === state) showToast('写入规则失败：' + actionError(err), 'error');
    } finally {
      state.writingRules = '';
      if (openState === state) renderModal();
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

  function closePicker(restore = true, keepHistory = false) {
    if (!activePicker) return;
    const { tray, trigger, siblings } = activePicker;
    activePicker = null;
    tray.remove();
    for (const [node, wasInert] of siblings) node.inert = wasInert;
    trigger.setAttribute('aria-expanded', 'false');
    trigger.removeAttribute?.('aria-controls');
    if (!keepHistory) phoneHooks?.hideChatPanel?.('handoff-picker');
    if (restore) trigger.focus?.({ preventScroll: true });
  }

  function openPicker(trigger, field, snapshot) {
    const restored = Boolean(snapshot);
    snapshot ||= {};
    if (!openState || trigger.disabled || !trigger.isConnected) return;
    closePicker(false, true);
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
    phoneHooks?.showChatPanel?.('handoff-picker', closePicker);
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
    el.lshOpenPicker = snapshot => openPicker(el, { label, icon, items, value, onPick, searchable }, snapshot);
    el.addEventListener('click', () => el.lshOpenPicker());
    el.addEventListener('keydown', e => {
      if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp') return;
      e.preventDefault();
      el.lshOpenPicker();
    });
    return el;
  }

  function updateFooterHint(state) {
    const hint = dialog.querySelector?.('.lsh-footer__hint');
    if (!hint) return;
    const create = state.targetMode === 'create_new';
    const target = create ? state.preview?.newClients?.find(c => c.defaultEngine === state.targetCreate?.engine ||
      c.variants?.some(v => v.engine === state.targetCreate?.engine))?.label
      : state.preview?.groups.flatMap(g => g.sessions).find(t => t.id === state.targetId)?.title;
    const busy = activeHandoffs.some(h => !isTerminalPhase(h.phase) && (h.sourceId === state.sourceId || h.targetId === state.sourceId));
    const text = state.submitting ? '可关闭后查看进度' : state.loading ? '正在更新预览…'
      : state.previewError ? '请重试预览' : busy ? '已有转移进行中'
      : !create && state.selectionHidden ? '请重新选择会话'
      : target || (create ? '请选择客户端' : '请选择目标会话');
    const showPreview = !state.submitting && !busy && !!dialog.querySelector('.lsh-preview:not([hidden])');
    const label = showPreview ? '预览 · ' + text : text;
    hint.disabled = !showPreview;
    hint.title = label;
    if (hint.textContent !== label) hint.textContent = label;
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
    closePicker(false, !!pickerSnapshot);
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
      make('h3', 'lsh-header__title', '转移会话'),
      make(
        'div',
        'lsh-header__sub',
        preview
          ? preview.sourceEngineLabel + '  ·  ' + preview.sourceTitle
          : state.previewError ? '会话预览不可用' : '正在加载会话与客户端能力…'
      )
    );
    const closeBtn = make('button', 'lsh-close', '×');
    closeBtn.type = 'button';
    closeBtn.setAttribute('aria-label', '关闭');
    closeBtn.addEventListener('click', closeModal);
    header.append(titleWrap, closeBtn);

    const tabs = make('div', 'lsh-tabs');
    const tabCompose = make('button', 'lsh-tab' + (state.tab === 'compose' ? ' is-active' : ''), '发起转移');
    tabCompose.type = 'button';
    tabCompose.dataset.role = 'handoff-compose-tab';
    tabCompose.setAttribute('aria-pressed', String(state.tab === 'compose'));
    tabCompose.addEventListener('click', () => {
      if (state.tab === 'compose' || state.submitting) return;
      state.tab = 'compose';
      renderModal(true);
      loadPreview();
    });
    const tabHistory = make(
      'button',
      'lsh-tab' + (state.tab === 'history' ? ' is-active' : ''),
      historyLabel()
    );
    tabHistory.type = 'button';
    tabHistory.dataset.role = 'handoff-history-tab';
    tabHistory.setAttribute('aria-pressed', String(state.tab === 'history'));
    tabHistory.addEventListener('click', () => {
      if (state.tab === 'history' || state.submitting) return;
      state.tab = 'history';
      renderModal(true);
      refreshStatus();
    });
    tabs.append(tabCompose, tabHistory);

    const body = make('div', 'lsh-body');

    function replacePane(footer) {
      if (state.submitting) {
        tabs.inert = body.inert = true;
        for (const host of [tabs, body]) {
          for (const btn of host.querySelectorAll?.('button') || []) btn.disabled = true;
        }
      }
      dialog.setAttribute('aria-busy', String(state.submitting || state.loading));
      dialog.replaceChildren(header, tabs, body, ...(footer ? [footer] : []));
      if (!resetScroll) {
        body.scrollTop = bodyScroll;
        const groups = body.querySelector?.('.lsh-groups');
        if (groups) groups.scrollTop = groupScroll;
      }
      if (!keepFocus) {
        if (pickerSnapshot) phoneHooks?.hideChatPanel?.('handoff-picker');
        return;
      }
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
      else {
        if (pickerSnapshot) phoneHooks?.hideChatPanel?.('handoff-picker');
        (focused === dialog ? dialog : replacement || closeBtn).focus?.({ preventScroll: true });
      }
    }


    function readFailure(text, retry) {
      const alert = make('div', 'lsh-alert lsh-alert--error lsh-read-error');
      alert.setAttribute('role', 'alert');
      const action = make('button', 'lsh-btn', '重试');
      action.type = 'button';
      action.addEventListener('click', async () => {
        action.disabled = true;
        try { await retry(); } finally { action.disabled = false; }
      });
      alert.append(make('span', '', text), action);
      body.append(alert);
    }

    if (state.tab === 'compose') {
      if (state.previewError) readFailure('预览失败，暂时无法开始转移。' + state.previewError, loadPreview);
      else if (state.error) body.append(make('div', 'lsh-alert lsh-alert--error', state.error));
    } else if (statusError) {
      readFailure('无法更新转移记录。' + statusError + (activeHandoffs.length ? '，下方为上次获取的进度。' : ''), refreshStatus);
    }

    if (state.tab === 'history') {
      const list = make('div', 'lsh-history');
      if (!activeHandoffs.length) {
        if (!statusError) list.append(make('div', 'lsh-empty', '暂无会话转移记录'));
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

      // 选择已有会话或新建目标。
      const totalExisting = (preview.groups || []).reduce((n, g) => n + g.sessions.length, 0);
      const isCreateNew = state.targetMode === 'create_new';
      const targetTitle = make('div', 'lsh-section-title lsh-destination');
      const seg = make('div', 'lsh-seg');
      seg.setAttribute('role', 'group');
      seg.setAttribute('aria-label', '目标类型');
      const segExisting = make(
        'button',
        'lsh-seg__btn' + (!isCreateNew ? ' is-active' : ''),
        '已有会话 (' + totalExisting + ')'
      );
      segExisting.type = 'button';
      segExisting.dataset.targetMode = 'existing';
      segExisting.setAttribute('aria-pressed', String(!isCreateNew));
      segExisting.addEventListener('click', () => {
        if (state.targetMode !== 'existing') {
          state.targetMode = 'existing';
          loadPreview();
        }
      });
      const segCreate = make(
        'button',
        'lsh-seg__btn' + (isCreateNew ? ' is-active' : ''),
        '新建会话'
      );
      segCreate.type = 'button';
      segCreate.dataset.targetMode = 'create_new';
      segCreate.setAttribute('aria-pressed', String(isCreateNew));
      segCreate.addEventListener('click', () => {
        if (state.targetMode !== 'create_new') {
          state.targetMode = 'create_new';
          loadPreview();
        }
      });
      seg.append(segExisting, segCreate);
      targetTitle.append(make('span', '', '转移到'), seg);
      body.append(targetTitle);

      if (!isCreateNew) {
        const groupsWrap = make('div', 'lsh-groups');
        groupsWrap.setAttribute('role', 'radiogroup');
        groupsWrap.setAttribute('aria-label', '已有目标会话');
        const targets = [];
        const groups = [];
        const availableTargets = () => targets.filter(t => !t.row.hidden && t.available).map(t => t.row);
        if (!totalExisting) {
          const empty = make('div', 'lsh-empty', '没有其他可用的已有会话');
          groupsWrap.append(empty);
        } else {
          for (const group of preview.groups) {
            const gEl = make('div', 'lsh-group');
            const gHead = make('div', 'lsh-group__head');
            const count = make('span', 'lsh-group__count');
            const section = { element: gEl, count, visible: 0 };
            groups.push(section);
            gHead.append(clientIconNode(group.id), make('span', '', group.label), count);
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
              row.tabIndex = -1;
              row.setAttribute('role', 'radio');
              row.setAttribute('aria-checked', state.targetId === target.id ? 'true' : 'false');
              row.setAttribute('aria-disabled', target.available ? 'false' : 'true');

              const radio = make('span', 'lsh-mode__radio');
              radio.setAttribute('aria-hidden', 'true');
              radio.append(pickerIcon('check'));

              const info = make('div', 'lsh-target__info');
              const top = make('div', 'lsh-target__top');
              top.append(make('span', 'lsh-target__title', target.title));
              if (target.engineLabel && target.engineLabel !== group.label) {
                top.append(make('span', 'lsh-pill', target.engineLabel));
              }
              if (target.statusText) {
                const style = target.statusKind === 'online' ? ' lsh-pill--online'
                  : target.statusKind === 'replying' ? ' lsh-pill--replying' : '';
                top.append(make('span', 'lsh-pill' + style, target.statusText));
              }
              if (target.deliveryFormat) {
                const inline = target.deliveryFormat === 'inline';
                top.append(make('span', 'lsh-pill ' + (inline ? 'lsh-pill--inline' : 'lsh-pill--file'),
                  inline ? '内联' : '文件引用'));
              }
              info.append(top);
              row.title = [target.title, target.workspace].filter(Boolean).join(' · ');
              if (target.workspace) info.append(make('div', 'lsh-target__meta', target.workspace));
              let fixBtn;
              if (!target.available && target.unavailableReason) {
                const reasonRow = make('div', 'lsh-target__reason');
                reasonRow.append(make('span', '', target.unavailableReason));
                if (target.canWriteRules && target.fixableRulesWorkspace) {
                  const writing = state.writingRules === target.fixableRulesWorkspace;
                  fixBtn = make('button', 'lsh-btn lsh-btn--sm lsh-repair', writing ? '正在写入…' : '写入规则');
                  fixBtn.dataset.role = 'write-rules-' + target.id;
                  fixBtn.title = target.fixableRulesWorkspace;
                  fixBtn.disabled = !!state.writingRules;
                  fixBtn.type = 'button';
                  fixBtn.addEventListener('click', e => {
                    e.stopPropagation();
                    handleWriteTargetRules(target.fixableRulesWorkspace);
                  });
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
                  const choices = availableTargets();
                  const index = choices.indexOf(row);
                  const nextRow = choices[(index + step + choices.length) % choices.length];
                  if (nextRow && nextRow !== row) {
                    nextRow.focus();
                    nextRow.click();
                  }
                });
              }
              const container = fixBtn ? make('div', 'lsh-repair-row') : row;
              if (fixBtn) container.append(row, fixBtn);
              gEl.append(container);
              const search = [group.label, row.title, target.engineLabel, target.engine].join(' ').toLocaleLowerCase();
              targets.push({ row, container, section, search, available: target.available });
            }
            groupsWrap.append(gEl);
          }
        }
        const filterTargets = query => {
          const term = query.trim().toLocaleLowerCase();
          for (const section of groups) section.visible = 0;
          for (const { row, container, section, search } of targets) {
            row.tabIndex = -1;
            row.hidden = container.hidden = !!term && !search.includes(term);
            if (!row.hidden) section.visible++;
          }
          for (const { element, count, visible } of groups) {
            element.hidden = !visible;
            count.textContent = '(' + visible + ')';
          }
          const options = availableTargets();
          const selected = options.find(row => row.dataset.targetId === state.targetId);
          const entry = selected || options[0];
          if (entry) entry.tabIndex = 0;
          state.selectionHidden = !!(term && state.targetId && !selected);
        };
        if (totalExisting > 6) {
          const filter = make('input', 'lsh-target-filter');
          filter.type = 'search';
          filter.dataset.role = 'target-filter';
          filter.placeholder = '搜索会话、项目或客户端';
          filter.setAttribute('aria-label', filter.placeholder);
          filter.value = state.targetFilter || '';
          const empty = make('div', 'lsh-empty', '没有匹配的会话，试试其他关键词或新建会话');
          empty.setAttribute('role', 'status');
          const apply = () => {
            state.targetFilter = filter.value;
            filterTargets(filter.value);
            empty.hidden = groups.some(g => g.visible);
            groupsWrap.scrollTop = 0;
          };
          filter.addEventListener('input', () => {
            apply();
            const box = body.querySelector('.lsh-preview');
            if (box) box.hidden = state.selectionHidden;
            renderStatus();
          });
          filter.addEventListener('keydown', e => {
            if (e.isComposing || e.key !== 'ArrowDown') return;
            e.preventDefault();
            availableTargets().find(el => el.tabIndex === 0)?.focus();
          });
          body.append(filter);
          apply();
          groupsWrap.append(empty);
        } else filterTargets('');
        body.append(groupsWrap);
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
              onPick: workspace => changeTargetWorkspace(state, workspace),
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
                if (currentSpec.engine === 'grok' && !chosenModel && effortChoices?.length) {
                  advGrid.append(make('div', 'lsh-create-hint', '选择具体模型后可设置思考强度'));
                } else if (effortChoices?.length) advGrid.append(renderPicker({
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

      // 接续内容与存档位置
      const modeTitle = make('p', 'lsh-section-title', '接续方式');
      const modesWrap = make('div', 'lsh-modes');
      modesWrap.setAttribute('role', 'group');
      modesWrap.setAttribute('aria-label', '接续方式');
      const modeNames = { native_archive: '原生记录', context_file: '本地记录', context_file_summarize: '助手摘要' };
      const descriptions = make('div', 'lsh-mode__desc');
      descriptions.setAttribute('aria-live', 'polite');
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
        const name = modeNames[m.mode] || m.title;
        btn.title = m.available ? m.description : m.reason || m.title;
        btn.setAttribute('aria-label', m.title);
        btn.append(radio, make('span', 'lsh-mode__title', name));
        if (state.mode === m.mode && m.available) {
          descriptions.append(make('div', '', m.description));
        }
        if (!m.available && m.reason && m.reason !== preview.sourceUnavailableReason) {
          descriptions.append(make('div', 'lsh-mode__reason', name + ' · ' + m.reason));
        }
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
      body.append(modeTitle, modesWrap, descriptions);

      const dirTitle = make('p', 'lsh-section-title', '存档目录');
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

      // 显示后端生成的实际投递内容。
      const hasPreviewTarget = isCreateNew ? !!preview.selectedCreateSpec && !isAccountBlocked(state) : !!state.targetId;
      if (hasPreviewTarget && preview.previewPrompt && !state.previewError && !state.loading) {
        const prevWrap = make('div', 'lsh-preview');
        prevWrap.hidden = !isCreateNew && state.selectionHidden;
        const prevTitle = make('p', 'lsh-section-title');
        prevTitle.append(
          make('span', '', '目标消息预览'),
          preview.deliveryBadge ? make('span', 'lsh-pill ' + (preview.deliveryFormat === 'inline' ? 'lsh-pill--inline' : 'lsh-pill--file'), preview.deliveryBadge) : make('span', '', '')
        );
        const meta = make('div', 'lsh-preview__meta');
        const selected = isCreateNew ? state.targetCreate : preview.groups
          .flatMap(g => g.sessions).find(t => t.id === state.targetId);
        if (selected?.workspace) meta.append(make('span', '', '目标项目 · ' + selected.workspace));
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
          sumBox.setAttribute('aria-label', '源会话摘要指令');
          sumBox.readOnly = true;
          sumBox.value = preview.summaryPromptPreview;
          prevWrap.append(
            make('p', 'lsh-section-title', '第一步：发给源会话的摘要指令预览'),
            sumBox
          );
        }
        const box = make('textarea', 'lsh-preview__box');
        box.setAttribute('aria-label', '目标消息预览');
        box.readOnly = true;
        box.value = preview.previewPrompt;
        prevWrap.append(prevTitle, meta, box);
        body.append(prevWrap);
      }
    }

    const isCreateMode = state.targetMode === 'create_new';
    const canStart = canStartTransfer(state);

    const footer = make('div', 'lsh-footer');
    const cancelBtn = make('button', 'lsh-btn', state.submitting ? '关闭窗口' : '取消');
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
    const hint = make('button', 'lsh-footer__hint');
    hint.type = 'button';
    hint.setAttribute('aria-live', 'polite');
    hint.addEventListener('click', () => {
      const preview = body.querySelector('.lsh-preview:not([hidden])');
      preview?.scrollIntoView({ block: 'start' });
      preview?.querySelector('textarea')?.focus({ preventScroll: true });
    });
    footer.append(hint, cancelBtn, confirmBtn);
    replacePane(footer);
    updateFooterHint(state);
  }

  async function openForSession(sourceId) {
    if (!sourceId) {
      showToast('请先选择一个会话', 'warning');
      return;
    }
    if (openState?.submitting && openState.sourceId === sourceId) return;
    currentSessionId = sourceId;
    ensureModalDom();
    phoneHooks?.showChatPanel?.('handoff', closeModal);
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
      previewError: '',
      selectionHidden: false,
      targetFilter: '',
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
      hooks?.signal?.addEventListener('abort', () => {
        if (phoneHooks !== hooks) return;
        phoneHooks = null;
        ++statusTicket;
        statusPending = 0;
        statusError = '';
        activeHandoffs = [];
        currentSessionId = '';
        announcedCompleted.clear();
        startingSources.clear();
        unconfirmedStarts.clear();
        pendingHandoffActions.clear();
        closeModal();
        renderBanner();
      }, { once: true });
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
      if (openState && openState.sourceId !== currentSessionId) closeModal();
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
