/* The same provider status and actions appear in the desktop and phone editors. */
(() => {
  const states = {
    archived: { title: '此会话已在 ChatGPT 归档', note: '恢复后可以在原会话继续聊天。', action: 'restore', button: '恢复原会话' },
    unverified: { title: '暂时无法确认原会话', note: '检查 ChatGPT 连接或所属账号后可重试。', action: 'check', button: '重新检查' },
    unavailable: { title: '暂时无法确认原会话', note: '检查 ChatGPT 连接或所属账号后可重试。', action: 'check', button: '重新检查' },
    deleted: { title: '原会话已在 ChatGPT 删除', note: '你可以把草稿和附件带入一个新会话。', action: 'new', button: '带草稿新建会话' },
  };
  const pausing = { title: '正在暂停原会话的自动化', note: '暂停完成后可以继续发送。' };
  const status = row => row?.chatgptLifecycle?.state || 'active';
  const panelInfo = row => {
    const state = status(row);
    if (Object.hasOwn(states, state)) return states[state];
    return Number.isSafeInteger(row?.chatgptLifecycle?.automationPausePending) ? pausing : null;
  };
  const blocked = row => !!panelInfo(row);
  const inMain = row => !['archived', 'unavailable', 'deleted'].includes(status(row));
  const sections = [
    ['archived', '已归档'],
    ['unavailable', '不可用'],
    ['deleted', '待处理草稿'],
  ];
  const node = (tag, css, text) => {
    const el = document.createElement(tag);
    if (css) el.className = css;
    if (text) el.textContent = text;
    return el;
  };

  function panel({ context, request, newSession, refresh }) {
    let host, rendered, active, feedback;
    function update(element, session = context()) {
      if (!element) return;
      host = element;
      const info = panelInfo(session);
      host.hidden = !info;
      if (!info) { rendered = ''; host.replaceChildren(); return; }
      const key = session.id + '/' + status(session) + '/' + session.chatgptLifecycle.revision;
      const busy = active === key;
      const error = feedback?.key === key ? feedback.message : '';
      const signature = JSON.stringify([key, busy, error]);
      if (signature === rendered && host.childElementCount) return;
      rendered = signature;
      const title = node('strong', '', info.title);
      const note = node('span', 'linger-task-resume__note', error || info.note);
      note.setAttribute('role', 'status');
      const body = node('div', 'linger-task-resume__body');
      body.append(title, note);
      const panel = node('section', 'linger-task-resume');
      panel.setAttribute('aria-label', info.title);
      panel.append(body);
      if (!info.action) { host.replaceChildren(panel); return; }
      const button = node('button', 'linger-task-resume__action', busy ? '正在核对…' : info.button);
      button.type = 'button';
      button.disabled = busy;
      button.addEventListener('click', async () => {
        if (active || context()?.id !== session.id || status(context()) !== status(session)) return;
        if (info.action === 'new') { newSession(session); return; }
        active = key;
        feedback = null;
        update(host);
        try {
          const result = await request({ sessionId: session.id, action: info.action, expectedRevision: session.chatgptLifecycle.revision });
          if (result?.ok !== true) throw Error(result?.error || '会话状态暂时无法更新');
          if (result.lifecycle?.state !== 'active' && info.action === 'check') {
            feedback = { key, message: '暂时仍无法确认原会话。' };
          }
          await refresh(session.id);
        } catch (e) {
          feedback = { key, message: e?.message || String(e) };
          try { await refresh(session.id); } catch {}
        } finally {
          active = null;
          if (host?.isConnected) update(host);
        }
      });
      panel.append(button);
      host.replaceChildren(panel);
    }
    return { update };
  }

  function archiveGroups(rows, hasDraft) {
    return sections.map(([state, label]) => ({
      state, label,
      rows: rows.filter(row => status(row) === state && (state !== 'deleted' || hasDraft(row.id))),
    })).filter(group => group.rows.length);
  }

  window.lingerChatgptLifecycle = { status, blocked, inMain, panel, archiveGroups };
})();
