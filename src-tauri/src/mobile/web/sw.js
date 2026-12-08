// Push-only service worker. No fetch handler or offline resource takeover.
'use strict';
importScripts('/account-store.js');
const storage = LingerAccountStore.AccountStore.open().catch(() => null);
const TTL = 60000;
const sameTarget = (a, b) => ['notificationId', 'clickId', 'userId', 'workspaceId', 'sessionId', 'bindingGeneration'].every(key => (a[key] || null) === (b[key] || null));
const read = request => new Promise((resolve, reject) => {
  request.onsuccess = () => resolve(request.result);
  request.onerror = () => reject(request.error);
});
self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', event => event.waitUntil(self.clients.claim()));
self.addEventListener('push', event => {
  const display = async () => {
    let data = {}; try { data = event.data?.json() || {}; } catch {}
    const store = await storage;
    let meta, connection, binding, intent;
    try {
      if (store) {
        [meta, connection] = await Promise.all([store.meta(), store.get('meta', 'connection')]);
        binding = connection?.scope && await store.get('bindings', connection.scope);
        intent = data.userId && await store.get('meta', 'notify:' + data.userId);
      }
    } catch { /* Without readable ownership, only a generic notice is safe. */ }
    const matches = !!(data.userId && data.workspaceId && data.bindingGeneration && connection && meta && connection.revision === meta.revision && connection.userId === data.userId && connection.workspaceId === data.workspaceId && binding?.state === 'active' && binding.bindingGeneration === data.bindingGeneration && intent?.enabled);
    const target = { notificationId: data.notificationId || LingerAccountStore.uid(), userId: data.userId || null, workspaceId: data.workspaceId || null, sessionId: data.sessionId || null, bindingGeneration: data.bindingGeneration || null };
    await self.registration.showNotification(matches ? data.title || 'Linger' : 'Linger', {
      body: matches ? data.body || '' : '账号已切换或通知版本较旧，打开 Linger 查看',
      tag: JSON.stringify([target.userId, target.workspaceId, data.tag || target.sessionId || target.notificationId]), data: target,
    });
    if(matches&&/^notice\/[a-f0-9]{64}$/.test(data.noticeId||'')&&/^[a-f0-9]{64}$/.test(data.targetKey||'')&&store?.queueNoticeReceipt){
      await store.queueNoticeReceipt({...target,noticeId:data.noticeId,targetKey:data.targetKey,id:data.noticeId+':'+data.targetKey,displayedAt:Date.now()});
      for(const client of await self.clients.matchAll({type:'window',includeUncontrolled:true}))client.postMessage({type:'autonomy-receipt-ready'});
    }
  };
  event.waitUntil(self.navigator?.locks?.request
    ? self.navigator.locks.request('linger-account-operation-v1', { mode: 'shared' }, display)
    : display());
});
function isPhoneWindow(client, direct) {
  if (!client?.url) return false;
  const url = new URL(client.url);
  if (url.origin !== location.origin) return false;
  const root = url.pathname === '/' || url.pathname === '/index.html';
  if (direct) return root;
  if (url.pathname === '/phone' || url.pathname === '/phone/') return true;
  return root && !!(url.searchParams.get('k') || url.searchParams.get('session'));
}
async function phoneWindows(direct) {
  const windows = await self.clients.matchAll({ type: 'window', includeUncontrolled: true });
  return windows.filter(client => isPhoneWindow(client, direct));
}
function saveClick(store, target) {
  return store.tx(['intents'], 'readwrite', async ({ intents }) => {
    for (const row of await read(intents.getAll())) {
      if (row.notificationId) intents.delete(row.id);
    }
    intents.put({ ...target, id: target.notificationId, scope: JSON.stringify([location.origin, target.userId, target.workspaceId]) });
  });
}
async function deliver(store, target, direct, clientId) {
  for (const delay of [0, 1000, 1500, 2500]) {
    if (delay) await new Promise(resolve => setTimeout(resolve, delay));
    const saved = await store.get('intents', target.notificationId);
    if (!saved || !sameTarget(saved, target) || Date.now() - saved.createdAt >= TTL) return;
    const windows = await phoneWindows(direct);
    const client = windows.find(client => clientId && client.id === clientId)
      || windows.find(client => client.focused) || windows[0];
    client?.postMessage({ ...target, type: 'open-session' });
  }
}
self.addEventListener('notificationclick', event => {
  event.notification.close();
  const data = event.notification.data;
  const target = { ...data, notificationId: data?.notificationId || LingerAccountStore.uid(), clickId: LingerAccountStore.uid(), createdAt: Date.now() };
  event.waitUntil((async () => {
    const store = await storage;
    let saved = false;
    if (store && target.sessionId) {
      try {
        await saveClick(store, target);
        saved = true;
      } catch { /* Open the app even if the click cannot be saved. */ }
    }
    const direct = (await store?.meta().catch(() => null))?.mode === 'direct';
    const windows = await phoneWindows(direct);
    const client = windows.find(client => client.focused) || windows[0];
    let clientId = client?.id;
    try {
      if (client) await client.focus();
      else clientId = (await self.clients.openWindow(direct ? '/' : '/phone/'))?.id;
    } catch { /* The phone may already be opening the app. */ }
    if (saved) await deliver(store, target, direct, clientId);
  })());
});
self.addEventListener('message', event => {
  const data = event.data || {};
  if (!['open-session-ack', 'pending-open?'].includes(data.type)) return;
  event.waitUntil((async () => {
    const store = await storage;
    if (!store) return;
    if (data.type === 'open-session-ack') {
      if (!data.notificationId) return;
      await store.tx(['intents'], 'readwrite', async ({ intents }) => {
        const saved = await read(intents.get(data.notificationId));
        if (saved && sameTarget(saved, data)) intents.delete(saved.id);
      });
      return;
    }
    const direct = (await store.meta()).mode === 'direct';
    if (!isPhoneWindow(event.source, direct)) return;
    const latest = await store.tx(['intents'], 'readwrite', async ({ intents }) => {
      const rows = (await read(intents.getAll())).filter(row => row.notificationId)
        .sort((a, b) => b.createdAt - a.createdAt);
      const current = rows[0];
      const valid = current?.sessionId && Date.now() - current.createdAt < TTL ? current : null;
      for (const row of rows) if (row !== valid) intents.delete(row.id);
      return valid;
    });
    if (latest) event.source.postMessage({ ...latest, type: 'open-session' });
  })());
});
