'use strict';

const byId = (id) => document.getElementById(id);
const invoke = window.__TAURI_INTERNALS__?.invoke;
const sessionList = byId('sessions');
const transcript = byId('transcript');
const messageList = byId('messages');
const form = byId('reply-form');
const editor = byId('reply');
const send = byId('send');
const config = byId('config');
const drafts = new Map();
const sending = new Set();
const date = new Intl.DateTimeFormat('zh-CN', { month: 'numeric', day: 'numeric', hour: '2-digit', minute: '2-digit' });
let activeId = null;
let shownId = null;
let requestId = null;
let generation = 0;
let refreshes = 0;
let sessionStamp = '';
let transcriptStamp = '';

function el(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

function notice(id, text, failed = false) {
  const node = byId(id);
  node.dataset.error = String(failed);
  if (node.textContent !== text) node.textContent = text;
  if (id === 'view-notice') node.hidden = !text;
}

function syncSend() {
  const busy = sending.has(shownId);
  editor.disabled = busy;
  send.disabled = busy || !requestId || !editor.value.trim();
  send.textContent = busy ? '发送中' : '发送回复';
}

function renderSessions(sessions) {
  const stamp = JSON.stringify([shownId, sessions]);
  if (stamp === sessionStamp) return;
  sessionStamp = stamp;
  const focusedId = sessionList.contains(document.activeElement)
    ? document.activeElement.dataset.sessionId
    : null;
  const rows = sessions.map((session) => {
    const title = session.title || '未命名会话';
    const row = el('li');
    const button = el('button');
    button.type = 'button';
    button.dataset.sessionId = session.id;
    button.setAttribute('aria-current', String(session.id === shownId));
    button.append(el('span', 'session-title', title));
    if (session.pending || session.updatedAt) {
      const description = session.pending ? '待回复' : date.format(session.updatedAt);
      const meta = el('span', 'session-meta', description);
      meta.dataset.pending = String(Boolean(session.pending));
      button.append(meta);
    }
    row.append(button);
    return row;
  });
  sessionList.replaceChildren(...rows);
  if (focusedId) {
    [...sessionList.querySelectorAll('button')].find((button) =>
      button.dataset.sessionId === focusedId)?.focus({ preventScroll: true });
  }
  byId('session-count').textContent = sessions.length ? String(sessions.length) : '';
  byId('empty-sessions').hidden = sessions.length !== 0;
}

function renderMessages(messages, changedSession) {
  const stamp = JSON.stringify([shownId, messages]);
  if (stamp === transcriptStamp) return;
  transcriptStamp = stamp;
  const follow = changedSession || transcript.scrollHeight - transcript.scrollTop - transcript.clientHeight < 100;
  messageList.replaceChildren(...messages.map((message) => {
    const user = message.role === 'user';
    const row = el('li', 'message');
    row.dataset.user = String(user);
    const header = el('div', 'message-header');
    header.append(el('strong', '', user ? '你' : '助手'));
    if (message.ts) header.append(el('time', '', date.format(message.ts)));
    row.append(header, el('div', 'message-body', message.body || ''));
    return row;
  }));
  if (follow) transcript.scrollTop = transcript.scrollHeight;
  byId('empty-transcript').hidden = messages.length !== 0;
  byId('empty-transcript').textContent = shownId ? '暂无会话记录' : '连接 MCP 客户端后，待回复请求会显示在这里。';
}

function render(state) {
  const selected = state.selectedId || null;
  const changedSession = selected !== shownId;
  activeId = selected;
  shownId = selected;
  requestId = state.requestId || null;
  const sessions = state.sessions || [];
  const current = sessions.find((session) => session.id === selected);
  byId('connection').dataset.ready = String(state.bridgeReady);
  notice('connection', state.bridgeReady ? '本地 MCP 已就绪' : 'MCP 暂未连接');
  byId('conversation-title').textContent = current?.title || '会话';
  const badge = byId('request-status');
  badge.hidden = !current || !current.pending;
  badge.textContent = requestId ? '等待回复' : '当前请求不可回复';
  if (changedSession) {
    editor.value = drafts.get(selected) || '';
    notice('reply-notice', '');
  }
  renderSessions(sessions);
  renderMessages(state.messages || [], changedSession);
  form.hidden = !selected || (!requestId && !drafts.has(selected) && !sending.has(selected));
  if (state.mcp) {
    const nextConfig = JSON.stringify({ mcpServers: { linger: state.mcp } }, null, 2);
    if (config.value !== nextConfig) config.value = nextConfig;
    byId('copy-config').disabled = false;
  }
  syncSend();
}

async function refresh() {
  if (!invoke) return;
  const nonce = ++generation;
  refreshes++;
  try {
    const state = await invoke('standalone_state', { sessionId: activeId });
    if (nonce !== generation) return;
    render(state);
    notice('view-notice', '');
  } catch (error) {
    if (nonce !== generation) return;
    notice('view-notice', String(error), true);
    if (!shownId) byId('empty-transcript').textContent = '暂时无法载入会话。';
  } finally {
    refreshes--;
  }
}

sessionList.addEventListener('click', (event) => {
  const button = event.target.closest('button[data-session-id]');
  if (!button || button.dataset.sessionId === activeId) return;
  activeId = button.dataset.sessionId;
  refresh();
});

editor.addEventListener('input', () => {
  if (shownId && editor.value) drafts.set(shownId, editor.value);
  else drafts.delete(shownId);
  syncSend();
});

form.addEventListener('submit', async (event) => {
  event.preventDefault();
  const id = shownId;
  const expected = requestId;
  const text = editor.value;
  if (!invoke || !id || !expected || !text.trim() || sending.has(id)) return;
  sending.add(id);
  notice('reply-notice', '正在发送');
  syncSend();
  try {
    const accepted = await invoke('standalone_reply', { sessionId: id, requestId: expected, text });
    if (!accepted) throw new Error('这条请求已变更，请检查后重试。');
    drafts.delete(id);
    if (shownId === id) {
      editor.value = '';
      notice('reply-notice', '已回复');
    }
  } catch (error) {
    if (shownId === id) notice('reply-notice', String(error), true);
  } finally {
    sending.delete(id);
    syncSend();
    refresh();
  }
});

editor.addEventListener('keydown', (event) => {
  if (event.key === 'Enter' && (event.ctrlKey || event.metaKey) && !event.isComposing) {
    event.preventDefault();
    form.requestSubmit();
  }
});

byId('copy-config').addEventListener('click', async () => {
  try {
    await navigator.clipboard.writeText(config.value);
    notice('copy-notice', '已复制');
  } catch {
    config.focus();
    config.select();
    notice('copy-notice', '配置已选中，可以复制。');
  }
});

if (invoke) {
  refresh();
  window.setInterval(() => {
    if (!refreshes && document.visibilityState === 'visible') refresh();
  }, 1200);
  document.addEventListener('visibilitychange', () => {
    if (!refreshes && document.visibilityState === 'visible') refresh();
  });
} else {
  byId('connection').textContent = '需要桌面应用';
  byId('empty-sessions').hidden = false;
  byId('empty-transcript').textContent = '请启动 Linger 桌面应用以使用本地 MCP。';
}
