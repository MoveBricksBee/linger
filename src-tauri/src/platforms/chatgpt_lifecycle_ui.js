// ChatGPT's desktop preload forwards app-server events to the main renderer.
(async ({ cursor, restore, stopThread, turnId, appServer }) => {
  if (typeof window.electronBridge?.sendMessageFromView !== 'function') return { supported: false };
  async function findAppServer() {
    // Newer clients use the app-host service already connected to this window.
    // Find its loaded exports without relying on bundle names or module IDs.
    for (const script of document.scripts) {
      if (script.type !== 'module' || !script.src.startsWith(location.origin + '/')) continue;
      try {
        const { __webpack_require__: runtime } = await import(script.src);
        for (const { exports } of Object.values(runtime?.c ?? {})) {
          if (!Object.hasOwn(exports ?? {}, 'setAppServices') || !Object.hasOwn(exports, 'appServices')) continue;
          const service = exports.appServices?.appServer;
          if (typeof service?.request === 'function') return service;
        }
      } catch {}
    }
  }
  const service = appServer || stopThread || restore ? await findAppServer() : null;
  function request(method, params) {
    return new Promise(resolve => {
      const id = 'linger-' + crypto.randomUUID();
      const complete = message => { clearTimeout(timer); window.removeEventListener('message', reply); resolve(message); };
      const accept = message => {
        if (message?.type === 'mcp-response' && message.hostId === 'local' &&
            message.message?.id === id) complete(message.message);
      };
      const reply = event => {
        if (event.source === window && event.origin === location.origin) accept(event.data);
      };
      const timer = setTimeout(() => complete({}), 2500);
      window.addEventListener('message', reply);
      const envelope = { hostId: 'local', request: { id, method, params } };
      // Either transport may acknowledge delivery before the response arrives.
      Promise.resolve().then(() => service
        ? service.request({ ...envelope, priority: 'interactive', timeoutMs: 2500 })
        : window.electronBridge.sendMessageFromView({ type: 'mcp-request', ...envelope })
      ).then(accept, () => complete({}));
    });
  }
  if (appServer) return request(appServer.method, appServer.params);
  if (stopThread) {
    if (turnId) {
      const ack = await request('turn/interrupt', { threadId: stopThread, turnId });
      return { supported: true, accepted: !ack.error && ack.result != null };
    }
    const [info, history] = await Promise.all([
      request('thread/read', { threadId: stopThread, includeTurns: false }),
      request('thread/turns/list', { threadId: stopThread, limit: 1, sortDirection: 'desc', itemsView: 'summary' })
    ]);
    const thread = info.result?.thread;
    const turns = history.result?.data;
    if (info.error || history.error || thread?.id !== stopThread || thread.modelProvider !== 'openai'
        || !Array.isArray(turns)) return { supported: true };
    const latest = turns[0];
    const state = thread.status?.type;
    // An unloaded thread can still have an authoritative terminal turn.
    const terminal = latest?.id && ['completed', 'interrupted', 'failed'].includes(latest.status);
    const idle = (state === 'idle' && turns.length === 0) ||
      ((state === 'idle' || state === 'notLoaded') && terminal);
    const active = state === 'active' && latest?.status === 'inProgress';
    return { supported: true, state: idle ? 'idle' : active ? 'active' : 'unconfirmed', turnId: latest?.id };
  }
  if (!window.__lingerLifecycle) {
    const channel = { epoch: crypto.randomUUID(), seq: 0, events: [], closed: new Map() };
    const methods = new Set(['thread/archived', 'thread/unarchived', 'thread/deleted']);
    window.addEventListener('message', event => {
      if (event.source !== window || event.origin !== location.origin) return;
      const message = event.data;
      const threadId = message?.params?.threadId;
      if (message?.type !== 'mcp-notification' || message.hostId !== 'local' ||
          !methods.has(message.method) || typeof threadId !== 'string') return;
      channel.events.push({ seq: ++channel.seq, threadId, method: message.method });
      if (message.method !== 'thread/unarchived') {
        channel.closed.set(threadId, channel.seq);
        if (channel.closed.size > 4096) channel.closed.delete(channel.closed.keys().next().value);
      }
      if (channel.events.length > 4096) channel.events.shift();
    });
    window.__lingerLifecycle = channel;
  }
  const channel = window.__lingerLifecycle;
  if (!restore) {
    if (cursor?.epoch === channel.epoch) channel.events = channel.events.filter(item => item.seq > cursor.seq);
    return { supported: true, epoch: channel.epoch, events: channel.events.slice(0, 256) };
  }
  const { result, error } = await request('thread/unarchive', { threadId: restore });
  return { supported: true, restored: result?.thread?.id === restore, unknown: !result && !error };
})
