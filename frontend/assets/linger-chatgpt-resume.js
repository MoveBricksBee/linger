/* Shared PC/phone recovery HUD bar (manual pause + Plan 1 automatic task recovery).
 * Drafts and attachments stay in their editor; status never mutates message history. */
(function (global) {
  const manualPhases = new Set(['paused', 'resuming', 'unknown']);
  const recoveryPhases = new Set([
    'waiting', 'preparing', 'draft_created', 'dispatched',
    'running', 'unknown', 'paused', 'needs_review', 'completed',
  ]);
  const svgNS = 'http://www.w3.org/2000/svg';
  const iconPaths = {
    pause: 'M9 6v12M15 6v12',
    sync: 'M20 4v6h-6M4 20v-6h6M20 10a8 8 0 0 0-14.3-4.7L4 7m16 10-1.7 1.7A8 8 0 0 1 4 14',
    play: 'M8 5.5v13l10.5-6.5z',
    alert: 'M12 9v4m0 4h.01M10.3 3.9 2.2 18a2 2 0 0 0 1.7 3h16.2a2 2 0 0 0 1.7-3L13.7 3.9a2 2 0 0 0-3.4 0Z',
    check: 'm5 12 4.5 4.5L19 7',
    arrow: 'M5 12h14m-5-5 5 5-5 5',
  };

  function makeSvg(name, cls = 'linger-task-resume__glyph') {
    const svg = document.createElementNS(svgNS, 'svg');
    svg.setAttribute('viewBox', '0 0 24 24');
    svg.setAttribute('class', cls);
    svg.setAttribute('aria-hidden', 'true');
    const path = document.createElementNS(svgNS, 'path');
    path.setAttribute('d', iconPaths[name] || iconPaths.pause);
    svg.append(path);
    return svg;
  }

  function recoveryView(context) {
    const session = context?.session;
    const rec = session?.chatgptTaskRecovery;
    if (!session || !rec?.pauseId || !recoveryPhases.has(rec.phase)) return null;
    if (rec.phase === 'completed' && (!rec.activeSessionId || rec.activeSessionId === session.id)) {
      return null;
    }
    const activeAccount = session.chatgptActiveAccount || context?.chatgptActiveAccount || null;
    return {
      mode: 'recovery',
      sessionId: session.id,
      pauseId: rec.pauseId,
      taskId: rec.taskId || '',
      phase: rec.phase,
      reason: rec.reason || '',
      message: rec.message || '',
      error: rec.error || '',
      nextCheckAt: Number.isFinite(rec.nextCheckAt) ? rec.nextCheckAt : null,
      activeSessionId: rec.activeSessionId || '',
      targetSessionId: rec.targetSessionId || '',
      sourceAccountId: rec.sourceAccountId || session.chatgptClientAccountBinding?.id || '',
      sourceAccountLabel: rec.sourceAccountLabel || session.chatgptBoundAccountLabel || '',
      targetAccountId: rec.targetAccountId || '',
      targetAccountLabel: rec.targetAccountLabel || '',
      activeAccountId: activeAccount?.id || '',
      activeAccountLabel: activeAccount?.label || '',
      attempts: Number(rec.attempts) || 0,
      revision: Number(rec.revision) || 0,
    };
  }

  function view(context) {
    const rec = recoveryView(context);
    if (rec) return rec;
    const session = context?.session, marker = session?.chatgptPausedTurn;
    if (!session || !marker?.id || !manualPhases.has(marker.phase)) return null;
    if (context.blocked || ['replying', 'waitingUser'].includes(context.status)) return null;
    const quota = marker.reason === 'usageLimitExceeded';
    if (quota !== (session.chatgptTransport === 'silent')) return null;
    const latest = session.messages?.findLast(m => m.role === 'user');
    if (latest && latest.id !== marker.userMessageId) return null;
    if (quota && (!latest || !marker.turnId || !marker.warningId || session.chatgptThreadId !== marker.threadId
      || session.messages.at(-1)?.id !== marker.warningId)) return null;
    const boundAccountId = session.chatgptClientAccountBinding?.id || '';
    const boundAccountLabel = session.chatgptBoundAccountLabel || '';
    const activeAccount = session.chatgptActiveAccount || context?.chatgptActiveAccount || null;
    const activeAccountId = activeAccount?.id || '';
    const activeAccountLabel = activeAccount?.label || '';
    return {
      mode: 'manual',
      sessionId: session.id,
      pauseId: marker.id,
      phase: marker.phase,
      quota,
      error: marker.error || '',
      boundAccountId,
      boundAccountLabel,
      activeAccountId,
      activeAccountLabel,
    };
  }

  function formatCountdown(nextCheckAt) {
    if (!Number.isFinite(nextCheckAt)) return '';
    const diffSec = Math.max(0, Math.ceil((nextCheckAt - Date.now()) / 1000));
    if (diffSec === 0) return '即将复查';
    const mins = Math.floor(diffSec / 60);
    const secs = diffSec % 60;
    if (mins > 0) return String(mins).padStart(2, '0') + ':' + String(secs).padStart(2, '0') + ' 后复查';
    return secs + 's 后复查';
  }

  function recoveryTitle(rec) {
    switch (rec.phase) {
      case 'running':
        return rec.message || ((rec.sourceAccountLabel || '原账号') + ' 额度已用完，' + (rec.targetAccountLabel || '备用账号') + ' 已开始续跑');
      case 'dispatched':
        return '已提交，正在确认';
      case 'unknown':
        return '继续结果待核对';
      case 'needs_review':
        return '换号续跑需人工核对';
      case 'completed':
        return '已由接续会话完成';
      case 'paused':
        if (rec.reason === 'model_unavailable') return '模型不可用，已暂停自动续跑';
        if (rec.reason === 'auth_failed') return '账号授权异常，已暂停自动续跑';
        if (rec.reason === 'max_attempts') return '已达自动续跑上限';
        return '自动续跑已暂停';
      case 'preparing':
      case 'draft_created':
        return '正在准备换号续跑…';
      case 'waiting':
      default:
        if (rec.reason === 'all_exhausted') return '额度全部用完，等待恢复';
        if (rec.reason === 'quota_unknown') return '额度无法确认，稍后重试';
        return '等待换号续跑';
    }
  }

  function create({ request, recoveryRequest, onNavigateSession, getContext, timeoutMs = 45000 }) {
    const attempts = new Map();
    const followed = new Set();
    let root, nodes, current, disposed = false, countdownTimer = 0;
    const keyOf = value => (value.mode || 'manual') + ':' + value.sessionId + ':' + value.pauseId;
    const text = (node, value) => { if (node.textContent !== value) node.textContent = value; };

    function ensureShell() {
      if (nodes && nodes.panel.parentElement === root) return;
      const panel = document.createElement('section');
      panel.className = 'linger-task-resume'; panel.setAttribute('aria-label', '恢复已暂停的任务');
      const icon = document.createElement('span'); icon.className = 'linger-task-resume__icon';
      icon.setAttribute('aria-hidden', 'true');
      icon.append(makeSvg('pause'));
      const body = document.createElement('div'); body.className = 'linger-task-resume__body';
      const head = document.createElement('div'); head.className = 'linger-task-resume__head';
      const title = document.createElement('strong'); title.textContent = '任务已暂停';
      const meta = document.createElement('div'); meta.className = 'linger-task-resume__meta';
      head.append(title, meta);
      const note = document.createElement('span'); note.className = 'linger-task-resume__note';
      note.setAttribute('role', 'status'); note.setAttribute('aria-live', 'polite');
      const actions = document.createElement('div'); actions.className = 'linger-task-resume__actions';
      const button = document.createElement('button'); button.type = 'button';
      button.className = 'linger-task-resume__action'; button.addEventListener('click', activate);
      actions.append(button);
      body.append(head, note); panel.append(icon, body, actions); root.replaceChildren(panel);
      nodes = { panel, icon, title, meta, note, actions, button, iconKind: 'pause' };
    }

    function setEmblem(kind, spin = false, pulse = false) {
      if (nodes.iconKind !== kind) {
        nodes.icon.replaceChildren(makeSvg(kind));
        nodes.iconKind = kind;
      }
      nodes.icon.classList.toggle('is-spinning', spin);
      nodes.icon.classList.toggle('is-pulsing', pulse);
    }

    function renderRecovery(rec) {
      ensureShell();
      clearTimeout(countdownTimer);
      const key = keyOf(rec);
      const attempt = attempts.get(key);
      const busy = !!attempt?.busy;

      const spinning = busy || ['waiting', 'preparing', 'draft_created', 'dispatched'].includes(rec.phase);
      const pulsing = rec.phase === 'running';
      const emblem = rec.phase === 'running' ? 'play'
        : rec.phase === 'completed' ? 'check'
        : rec.phase === 'unknown' || rec.phase === 'needs_review' ? 'alert'
        : rec.phase === 'paused' ? 'pause'
        : 'sync';
      setEmblem(emblem, spinning && emblem === 'sync', pulsing);

      text(nodes.title, recoveryTitle(rec));

      const pills = [];
      if (rec.sourceAccountLabel && rec.targetAccountLabel) {
        const handoffPill = document.createElement('span');
        handoffPill.className = 'linger-task-resume__pill is-chain';
        handoffPill.textContent = rec.sourceAccountLabel + ' → ' + rec.targetAccountLabel;
        pills.push(handoffPill);
      } else if (rec.sourceAccountLabel) {
        const accountPill = document.createElement('span');
        accountPill.className = 'linger-task-resume__pill is-account';
        accountPill.textContent = '绑定：' + rec.sourceAccountLabel;
        pills.push(accountPill);
      }
      const countdown = rec.phase === 'waiting' ? formatCountdown(rec.nextCheckAt) : '';
      if (countdown) {
        const timerPill = document.createElement('span');
        timerPill.className = 'linger-task-resume__pill is-timer';
        timerPill.textContent = countdown;
        pills.push(timerPill);
      }
      if (rec.attempts > 0) {
        const attemptPill = document.createElement('span');
        attemptPill.className = 'linger-task-resume__pill';
        attemptPill.textContent = '第 ' + rec.attempts + '/5 次';
        pills.push(attemptPill);
      }
      nodes.meta.replaceChildren(...pills);
      nodes.meta.hidden = pills.length === 0;

      const noteParts = [];
      if (attempt?.error) noteParts.push(attempt.error);
      else if (rec.phase !== 'running' && rec.message) noteParts.push(rec.message);
      if (rec.phase === 'running' && rec.targetAccountLabel) {
        noteParts.push('当前执行账号：' + rec.targetAccountLabel + '，原会话历史完整保留');
      }
      if (rec.error && rec.error !== rec.message && !attempt?.error) noteParts.push(rec.error);
      text(nodes.note, noteParts.filter(Boolean).join(' · ') || 'Linger 正在管理本次换号续跑。');
      nodes.panel.dataset.state = busy ? 'busy' : rec.phase === 'unknown' ? 'unknown'
        : rec.phase === 'running' ? 'running'
        : rec.phase === 'completed' ? 'completed'
        : (attempt?.error || rec.reason === 'model_unavailable' || rec.reason === 'auth_failed') ? 'error'
        : 'paused';

      const makeBtn = (label, handler, variant = 'secondary', dataAction = '') => {
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = variant === 'primary'
          ? 'linger-task-resume__action'
          : variant === 'danger'
            ? 'linger-task-resume__action linger-task-resume__action--danger'
            : 'linger-task-resume__action linger-task-resume__action--secondary';
        btn.textContent = label;
        if (dataAction) btn.dataset.recoveryAction = dataAction;
        btn.disabled = busy;
        btn.addEventListener('click', handler);
        return btn;
      };

      const buttons = [];
      const jumpTarget = rec.activeSessionId && rec.activeSessionId !== rec.sessionId
        ? rec.activeSessionId
        : (rec.targetSessionId && rec.targetSessionId !== rec.sessionId ? rec.targetSessionId : '');

      if (rec.phase === 'waiting') {
        if (recoveryRequest) {
          buttons.push(makeBtn('立即检查', () => runRecoveryAction(rec, 'checkNow'), 'primary', 'checkNow'));
          buttons.push(makeBtn('暂停', () => runRecoveryAction(rec, 'pause'), 'secondary', 'pause'));
          buttons.push(makeBtn('停止', () => runRecoveryAction(rec, 'stop'), 'danger', 'stop'));
        }
      } else if (rec.phase === 'needs_review') {
        if (recoveryRequest) {
          buttons.push(makeBtn('确认并继续', () => runRecoveryAction(rec, 'resume', true), 'primary', 'resume'));
          buttons.push(makeBtn('停止', () => runRecoveryAction(rec, 'stop'), 'danger', 'stop'));
        }
      } else if (rec.phase === 'paused') {
        if (recoveryRequest) {
          if (rec.activeAccountId && rec.activeAccountLabel && rec.activeAccountId !== rec.sourceAccountId) {
            const handoffBtn = makeBtn('用当前账号新建续跑', () => runRecoveryAction(rec, 'handoffToCurrent'), 'primary', 'handoffToCurrent');
            handoffBtn.title = '使用当前默认账号 ' + rec.activeAccountLabel + ' 新建静默会话并交接继续当前任务';
            buttons.push(handoffBtn);
            buttons.push(makeBtn('恢复等待', () => runRecoveryAction(rec, 'resume', true), 'secondary', 'resume'));
          } else {
            buttons.push(makeBtn('恢复等待', () => runRecoveryAction(rec, 'resume', true), 'primary', 'resume'));
          }
          buttons.push(makeBtn('停止', () => runRecoveryAction(rec, 'stop'), 'danger', 'stop'));
        }
      } else if (rec.phase === 'dispatched') {
        if (recoveryRequest) {
          buttons.push(makeBtn('核对状态', () => runRecoveryAction(rec, 'verify'), 'primary', 'verify'));
        }
        if (jumpTarget && onNavigateSession) {
          buttons.push(makeBtn('查看接续会话', () => onNavigateSession(jumpTarget), 'secondary', 'jump'));
        }
        if (recoveryRequest) {
          buttons.push(makeBtn('停止', () => runRecoveryAction(rec, 'stop'), 'danger', 'stop'));
        }
      } else if (rec.phase === 'running') {
        if (jumpTarget && onNavigateSession) {
          buttons.push(makeBtn('查看接续会话', () => onNavigateSession(jumpTarget), 'primary', 'jump'));
        }
        if (recoveryRequest) {
          buttons.push(makeBtn('停止', () => runRecoveryAction(rec, 'stop'), 'danger', 'stop'));
        }
      } else if (rec.phase === 'unknown') {
        if (recoveryRequest) {
          buttons.push(makeBtn('核对状态', () => runRecoveryAction(rec, 'verify'), 'primary', 'verify'));
        }
        if (jumpTarget && onNavigateSession) {
          buttons.push(makeBtn('查看接续会话', () => onNavigateSession(jumpTarget), 'secondary', 'jump'));
        }
      } else if (rec.phase === 'completed' && jumpTarget && onNavigateSession) {
        buttons.push(makeBtn('查看接续会话', () => onNavigateSession(jumpTarget), 'primary', 'jump'));
      }
      nodes.actions.replaceChildren(...buttons);

      // Foreground auto-follow when user is still looking at A and B just started running.
      if (rec.phase === 'running' && jumpTarget && onNavigateSession && !disposed) {
        const followKey = (rec.taskId || rec.pauseId) + ':' + jumpTarget;
        if (!followed.has(followKey)) {
          followed.add(followKey);
          queueMicrotask(() => {
            if (!disposed && getContext()?.session?.id === rec.sessionId) {
              onNavigateSession(jumpTarget);
            }
          });
        }
      }
      if (rec.phase === 'waiting' && Number.isFinite(rec.nextCheckAt) && !disposed) {
        countdownTimer = setTimeout(() => {
          if (!disposed && root?.isConnected) update(root);
        }, 1000);
      }
    }

    async function runRecoveryAction(rec, action, confirmed = false) {
      if (!recoveryRequest || disposed) return;
      const key = keyOf(rec);
      const prev = attempts.get(key);
      if (prev?.busy) return;
      const record = { busy: true, error: '' };
      attempts.set(key, record);
      update(root);
      try {
        const payload = { action, sessionId: rec.sessionId, pauseId: rec.pauseId };
        if (confirmed) payload.confirmed = true;
        const result = await recoveryRequest(payload);
        if (result?.ok === false) {
          record.error = result.error || '操作未成功，请稍后重试';
        } else if (action === 'handoffToCurrent' && result?.targetSessionId && onNavigateSession && !disposed) {
          onNavigateSession(result.targetSessionId);
        }
      } catch (err) {
        record.error = err?.message || String(err);
      } finally {
        record.busy = false;
        if (!disposed && root?.isConnected) update(root);
      }
    }

    async function activateHandoffToCurrent() {
      const selected = view(getContext());
      if (!selected || selected.mode !== 'manual' || !selected.quota || !recoveryRequest || disposed || !current || keyOf(selected) !== keyOf(current)) return;
      const key = keyOf(selected), previous = attempts.get(key);
      if (previous?.busy || previous?.done) return;
      const record = {
        busy: true,
        handoffBusy: true,
        serverPhase: selected.phase,
        unknown: previous?.unknown ?? ['resuming', 'unknown'].includes(selected.phase),
        error: '',
      };
      attempts.set(key, record);
      update(root);
      try {
        const result = await recoveryRequest({
          action: 'handoffToCurrent',
          sessionId: selected.sessionId,
          pauseId: selected.pauseId,
        });
        if (result?.ok === false) {
          record.error = result.error || '新建接续会话失败，请稍后重试';
        } else if (result?.targetSessionId) {
          record.done = true;
          if (!disposed && onNavigateSession) onNavigateSession(result.targetSessionId);
        } else {
          record.error = '已提交换号续跑，请刷新会话查看接续状态';
        }
      } catch (err) {
        record.error = err?.message || String(err);
      } finally {
        record.busy = false;
        record.handoffBusy = false;
        if (!disposed && root?.isConnected) update(root);
      }
    }

    function update(element, context = getContext()) {
      if (disposed || !element) return;
      root = element;
      current = view(context);
      const attempt = current && attempts.get(keyOf(current));
      root.hidden = !current || (current.mode === 'manual' && !!attempt?.done);
      if (root.hidden) {
        clearTimeout(countdownTimer);
        return;
      }
      if (current.mode === 'recovery') {
        renderRecovery(current);
        return;
      }
      if (attempt && !attempt.busy && attempt.serverPhase !== current.phase) {
        attempt.serverPhase = current.phase;
        attempt.unknown = ['resuming', 'unknown'].includes(current.phase);
        attempt.error = '';
      }
      ensureShell();
      const canHandoffToCurrent = Boolean(
        current.quota
        && recoveryRequest
        && current.activeAccountId
        && current.activeAccountLabel
        && current.activeAccountId !== current.boundAccountId
      );
      const busy = !!attempt?.busy;
      const handoffBusy = !!attempt?.handoffBusy;
      const unknown = attempt ? !!attempt.unknown : ['resuming', 'unknown'].includes(current.phase);
      const error = attempt?.error || current.error;

      const pills = [];
      if (current.quota && current.boundAccountLabel) {
        const accountPill = document.createElement('span');
        accountPill.className = 'linger-task-resume__pill is-account';
        accountPill.textContent = '绑定：' + current.boundAccountLabel;
        accountPill.title = '此会话固定绑定账号：' + current.boundAccountLabel;
        pills.push(accountPill);
      }
      if (canHandoffToCurrent && current.activeAccountLabel) {
        const activePill = document.createElement('span');
        activePill.className = 'linger-task-resume__pill is-chain';
        activePill.textContent = '当前可用：' + current.activeAccountLabel;
        activePill.title = '当前默认 ChatGPT 账号：' + current.activeAccountLabel;
        pills.push(activePill);
      }
      nodes.meta.replaceChildren(...pills);
      nodes.meta.hidden = pills.length === 0;

      setEmblem(busy ? 'sync' : unknown ? 'alert' : 'pause', busy, false);
      text(nodes.title, unknown ? '继续结果待确认' : current.quota ? '任务因额度不足暂停' : '任务已暂停');
      const quotaNote = canHandoffToCurrent
        ? ((current.boundAccountLabel ? '此会话固定使用原账号 ' + current.boundAccountLabel + '（已达上限）；' : '此会话固定使用原账号（已达上限）；')
          + '可用当前账号 ' + current.activeAccountLabel + ' 新建会话续跑，原历史完整保留。')
        : (current.boundAccountLabel
          ? '此会话固定使用原账号 ' + current.boundAccountLabel + '，额度恢复后可从中断处继续；未自动重发。'
          : '此会话仍使用原账号，额度恢复后可从中断处继续；未自动重发。');
      text(nodes.note, busy
        ? (handoffBusy ? '正在用当前账号新建接续会话…' : (current.quota && !unknown ? '正在检查额度并恢复任务…' : '正在核对并恢复原会话…'))
        : unknown ? '先核对是否已发送，再继续操作'
        : error || (current.quota ? quotaNote : '沿用原会话，从中断处继续'));
      nodes.panel.dataset.state = busy ? 'busy' : unknown ? 'unknown' : error ? 'error' : 'paused';

      if (canHandoffToCurrent && !unknown) {
        if (!nodes.handoffButton) {
          const handoffBtn = document.createElement('button');
          handoffBtn.type = 'button';
          handoffBtn.className = 'linger-task-resume__action';
          handoffBtn.dataset.recoveryAction = 'handoffToCurrent';
          handoffBtn.addEventListener('click', activateHandoffToCurrent);
          nodes.handoffButton = handoffBtn;
        }
        nodes.handoffButton.disabled = busy;
        nodes.handoffButton.setAttribute('aria-busy', String(handoffBusy));
        text(nodes.handoffButton, handoffBusy ? '正在新建续跑…' : '用当前账号新建续跑');
        nodes.handoffButton.title = '使用当前默认账号 ' + current.activeAccountLabel + ' 新建静默会话并交接继续当前任务';
        nodes.button.className = 'linger-task-resume__action linger-task-resume__action--secondary';
        if (nodes.button.disabled !== busy) nodes.button.disabled = busy;
        if (nodes.button.getAttribute('aria-busy') !== String(busy && !handoffBusy)) {
          nodes.button.setAttribute('aria-busy', String(busy && !handoffBusy));
        }
        text(nodes.button, busy && !handoffBusy ? '正在恢复…' : '重试原账号');
        if (nodes.actions.children.length !== 2
          || nodes.actions.children[0] !== nodes.handoffButton
          || nodes.actions.children[1] !== nodes.button) {
          nodes.actions.replaceChildren(nodes.handoffButton, nodes.button);
        }
      } else {
        nodes.button.className = 'linger-task-resume__action';
        if (nodes.actions.children.length !== 1 || nodes.actions.firstElementChild !== nodes.button) {
          nodes.actions.replaceChildren(nodes.button);
        }
        if (nodes.button.disabled !== busy) nodes.button.disabled = busy;
        if (nodes.button.getAttribute('aria-busy') !== String(busy)) nodes.button.setAttribute('aria-busy', String(busy));
        text(nodes.button, busy ? '正在恢复…' : unknown ? '核对状态' : error && !current.quota ? '重试' : '继续任务');
      }
    }

    async function activate() {
      const selected = view(getContext());
      if (!selected || selected.mode !== 'manual' || disposed || !current || keyOf(selected) !== keyOf(current)) return;
      const key = keyOf(selected), previous = attempts.get(key);
      if (previous?.busy || previous?.done) return;
      const record = { busy: true, serverPhase: selected.phase,
        unknown: previous?.unknown ?? ['resuming', 'unknown'].includes(selected.phase), error: '' };
      attempts.set(key, record); update(root);
      let timer;
      try {
        const result = await Promise.race([
          Promise.resolve().then(() => request({ sessionId: selected.sessionId, pauseId: selected.pauseId, checkOnly: !!record.unknown })),
          new Promise((_, reject) => { timer = setTimeout(() => reject(Error('恢复结果暂未确认，请核对状态')), timeoutMs); }),
        ]);
        if (result?.resumed) record.done = true;
        else if (result?.ready) { record.unknown = false; record.error = selected.quota ? '尚未发送，可再次检查原账号额度并尝试继续' : '尚未发送，可以重试继续任务'; }
        else if (result?.pending || result?.deliveryUnknown) record.unknown = true;
        else if (result?.deliveryRejected) { record.unknown = false; record.error = result.error || '暂时无法继续，请稍后重试'; }
        else { record.unknown = true; record.error = '恢复结果暂未确认，请核对状态'; }
      } catch (error) {
        record.unknown = !error?.deliveryRejected;
        record.error = error?.message || String(error);
      } finally {
        clearTimeout(timer); record.busy = false;
        if (!disposed && root?.isConnected) update(root);
      }
    }
    return {
      update,
      dispose() {
        disposed = true;
        clearTimeout(countdownTimer);
        root = null; nodes = null; attempts.clear(); followed.clear();
      },
    };
  }
  global.lingerChatgptResume = { view, create };
})(typeof window !== 'undefined' ? window : globalThis);
