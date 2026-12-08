/* Shared PC/phone recovery control. Drafts and attachments stay in their editor. */
(function (global) {
  const phases = new Set(['paused', 'resuming', 'unknown']);
  function view(context) {
    const session = context?.session, marker = session?.chatgptPausedTurn;
    if (!session || !marker?.id || !phases.has(marker.phase) || session.chatgptTransport === 'silent') return null;
    if (context.blocked || ['replying', 'waitingUser'].includes(context.status)) return null;
    const latest = session.messages?.filter(m => m.role === 'user').at(-1);
    if (latest && latest.id !== marker.userMessageId) return null;
    return { sessionId: session.id, pauseId: marker.id, phase: marker.phase, error: marker.error || '' };
  }
  function create({ request, getContext, timeoutMs = 45000 }) {
    const attempts = new Map();
    let root, nodes, current, disposed = false;
    const keyOf = value => value.sessionId + ':' + value.pauseId;
    const text = (node, value) => { if (node.textContent !== value) node.textContent = value; };
    function update(element, context = getContext()) {
      if (disposed || !element) return;
      root = element;
      current = view(context);
      const attempt = current && attempts.get(keyOf(current));
      root.hidden = !current || !!attempt?.done;
      if (root.hidden) return;
      if (attempt && !attempt.busy && attempt.serverPhase !== current.phase) {
        attempt.serverPhase = current.phase;
        attempt.unknown = ['resuming', 'unknown'].includes(current.phase);
        attempt.error = '';
      }
      if (!nodes || nodes.panel.parentElement !== root) {
        const panel = document.createElement('section');
        panel.className = 'linger-task-resume'; panel.setAttribute('aria-label', '恢复已暂停的任务');
        const icon = document.createElement('span'); icon.className = 'linger-task-resume__icon';
        icon.setAttribute('aria-hidden', 'true'); icon.textContent = 'Ⅱ';
        const body = document.createElement('div'); body.className = 'linger-task-resume__body';
        const title = document.createElement('strong'); title.textContent = '任务已暂停';
        const note = document.createElement('span'); note.className = 'linger-task-resume__note';
        note.setAttribute('role', 'status'); note.setAttribute('aria-live', 'polite');
        const button = document.createElement('button'); button.type = 'button';
        button.className = 'linger-task-resume__action'; button.addEventListener('click', activate);
        body.append(title, note); panel.append(icon, body, button); root.replaceChildren(panel);
        nodes = { panel, title, note, button };
      }
      const busy = !!attempt?.busy;
      const unknown = attempt ? !!attempt.unknown : ['resuming', 'unknown'].includes(current.phase);
      const error = attempt?.error || current.error;
      text(nodes.title, unknown ? '继续结果待确认' : '任务已暂停');
      text(nodes.note, busy ? '正在核对并恢复原会话…' : unknown
        ? '先核对是否已发送，再继续操作' : error || '沿用原会话，从中断处继续');
      nodes.panel.dataset.state = busy ? 'busy' : unknown ? 'unknown' : error ? 'error' : 'paused';
      if (nodes.button.disabled !== busy) nodes.button.disabled = busy;
      if (nodes.button.getAttribute('aria-busy') !== String(busy)) nodes.button.setAttribute('aria-busy', String(busy));
      text(nodes.button, busy ? '正在恢复…' : unknown ? '核对状态' : error ? '重试' : '继续任务');
    }
    async function activate() {
      const selected = view(getContext());
      if (!selected || disposed) return;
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
        else if (result?.ready) { record.unknown = false; record.error = '尚未发送，可以重试继续任务'; }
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
    return { update, dispose() { disposed = true; root = null; nodes = null; attempts.clear(); } };
  }
  global.lingerChatgptResume = { view, create };
})(typeof window !== 'undefined' ? window : globalThis);
