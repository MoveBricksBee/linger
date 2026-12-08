// Push lifecycle is paired with a disposable account context. The browser
// subscription is global to the origin; its owner lives in IndexedDB.
'use strict';
window.lingerPush = (() => {
  let registration = null, opts = {}, context = null, epoch = 0, listener = null;
  let subscribed = false, keyStale = false;
  const isIOS = () => /iP(hone|ad|od)/.test(navigator.userAgent) || navigator.platform === 'MacIntel' && navigator.maxTouchPoints > 1;
  const isStandalone = () => navigator.standalone === true || matchMedia('(display-mode: standalone)').matches;
  const capable = () => window.isSecureContext && 'serviceWorker' in navigator && 'PushManager' in window && typeof Notification !== 'undefined';
  const notify = () => opts.onChange?.();
  let flushingReceiptOwner=null;
  async function flushReceipts(owner=context,ticket=epoch){
    if(flushingReceiptOwner===owner||!owner?.noticeReceipts)return;
    flushingReceiptOwner=owner;
    try{
      for(const receipt of await owner.noticeReceipts()){
        live(ticket,owner);if(owner.isCurrent&&!await owner.isCurrent())return;
        try{
          await owner.api('/api/push/receipt',receipt);live(ticket,owner);
          await owner.removeNoticeReceipt(receipt.id);
        }catch(error){
          live(ticket,owner);
          if(/autonomy_stale_notice|autonomy_stale_notice_target|notification_binding_changed/.test(String(error?.message||error)))await owner.removeNoticeReceipt(receipt.id);
          else break;
        }
      }
    }finally{if(flushingReceiptOwner===owner)flushingReceiptOwner=null;}
  }
  window.addEventListener('online',()=>flushReceipts().catch(()=>{}));
  window.addEventListener('focus',()=>flushReceipts().catch(()=>{}));
  function capability() {
    if (!window.isSecureContext) return 'need-https';
    if (isIOS() && !isStandalone()) return 'need-home-screen';
    if (!capable()) return 'unsupported';
    if (Notification.permission === 'denied') return 'denied';
    if (subscribed && !keyStale) return 'subscribed';
    return keyStale ? 'key-changed' : 'ready';
  }
  function stop() {
    epoch++;
    if (listener) navigator.serviceWorker?.removeEventListener('message', listener);
    listener = null; subscribed = false; keyStale = false; opts = {}; context = null;
  }
  function live(ticket, owner) { if (ticket !== epoch || owner !== context) throw Error('account_context_stopped'); }
  async function mutate(owner, ticket, work, held = false) {
    const guarded = async () => {
      live(ticket, owner);
      if (owner?.isCurrent && !await owner.isCurrent()) throw Error('account_context_stopped');
      live(ticket, owner);
      return work();
    };
    const coordinator = window.LingerMobileAccounts?.withNotificationOperation;
    return coordinator ? coordinator(guarded, held) : guarded();
  }
  function bytes(text) { const raw = atob(text.replace(/-/g, '+').replace(/_/g, '/')); return Uint8Array.from(raw, c => c.charCodeAt(0)); }
  function sameKey(a, b) { if (!a || !b) return false; const aa = new Uint8Array(a), bb = new Uint8Array(b); return aa.length === bb.length && aa.every((v, i) => v === bb[i]); }
  const bindingBody = (sub, owner, binding) => ({ ...sub.toJSON(), muted: !!opts.isMuted?.(), userId: owner.userId, workspaceId: owner.workspaceId, bindingGeneration: binding.bindingGeneration });
  async function init(options) {
    stop(); opts = options || {}; context = window.LingerMobileAccounts?.notificationContext();
    const owner = context, ticket = epoch;
    if (!capable() || !owner) { notify(); return capability(); }
    registration = await navigator.serviceWorker.register('/sw.js'); live(ticket, owner);
    listener=event=>{if(event.data?.type==='autonomy-receipt-ready')flushReceipts(owner,ticket).catch(()=>{});};
    navigator.serviceWorker.addEventListener('message',listener);
    flushReceipts(owner,ticket).catch(()=>{});
    return mutate(owner, ticket, async () => {
      const saved = await owner.read(); live(ticket, owner);
      const existing = await registration.pushManager.getSubscription(); live(ticket, owner);
      if (saved.enabled && saved.binding?.endpoint && existing?.endpoint === saved.binding.endpoint) {
        try {
          const info = await owner.api('/api/push/key'); live(ticket, owner);
          if (!sameKey(existing.options.applicationServerKey, bytes(info.publicKey))) keyStale = true;
          else {
            await owner.api('/api/push/subscribe', bindingBody(existing, owner, saved.binding)); live(ticket, owner);
            await owner.write({ ...saved.binding, state: 'active' }); subscribed = true;
          }
        } catch { live(ticket, owner); await owner.write({ ...saved.binding, state: 'needs_retry' }); }
      }
      // Prior explicit intent can restore a subscription without prompting again.
      if (saved.enabled && Notification.permission === 'granted' && !subscribed && !keyStale) { await enableOwned(owner, ticket); live(ticket, owner); }
      notify(); return capability();
    });
  }
  async function enable() {
    const owner = context, ticket = epoch;
    if (!capable() || !owner) return { ok: false, error: '此环境暂不支持推送通知' };
    try {
      // Request permission before waiting for a lock, while the user gesture
      // is still available. The subscription mutation itself is serialized.
      if (Notification.permission !== 'granted' && await Notification.requestPermission() !== 'granted') return { ok: false, error: '通知权限未允许' };
      return await mutate(owner, ticket, () => enableOwned(owner, ticket));
    } catch (error) { return { ok: false, error: error.message || String(error) }; }
  }
  async function enableOwned(owner, ticket) {
    if (!capable() || !owner) return { ok: false, error: '此环境暂不支持推送通知' };
    try {
      let permission = Notification.permission;
      if (permission !== 'granted') permission = await Notification.requestPermission();
      live(ticket, owner);
      if (permission !== 'granted') return { ok: false, error: '通知权限未允许' };
      const info = await owner.api('/api/push/key'); live(ticket, owner);
      registration ||= await navigator.serviceWorker.register('/sw.js'); live(ticket, owner);
      let sub = await registration.pushManager.getSubscription(); live(ticket, owner);
      const old = await owner.read(); live(ticket, owner);
      if (sub && (old.binding?.endpoint !== sub.endpoint || !sameKey(sub.options.applicationServerKey, bytes(info.publicKey)))) {
        if (!await sub.unsubscribe() && await registration.pushManager.getSubscription()) throw Error('旧通知尚未关闭，请重试');
        sub = null;
      }
      if (!sub) sub = await registration.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: bytes(info.publicKey) });
      live(ticket, owner);
      const binding = { ...owner.identity, endpoint: sub.endpoint, bindingGeneration: LingerAccountStore.uid(), state: 'binding' };
      await owner.write(binding, true); live(ticket, owner);
      await owner.api('/api/push/subscribe', bindingBody(sub, owner, binding)); live(ticket, owner);
      await owner.write({ ...binding, state: 'active' }); subscribed = true; keyStale = false; notify();
      return { ok: true };
    } catch (error) {
      if (ticket === epoch && owner === context) { const old = await owner.read(); await owner.write({ ...old.binding, state: 'needs_retry' }).catch(() => {}); subscribed = false; notify(); }
      return { ok: false, error: error.message || String(error) };
    }
  }
  async function detachAccount(options = {}) {
    const owner = context, ticket = epoch, held = options.accountOperationHeld === true;
    if (!capable() || !owner && !held) return;
    return mutate(owner, ticket, () => detachOwned(owner, ticket, held), held);
  }
  async function detachOwned(owner, ticket, allowUnowned = false) {
    registration ||= await navigator.serviceWorker.getRegistration();
    if (!registration) return;
    const sub = await registration.pushManager.getSubscription();
    if (!sub) return;
    if (owner) {
      live(ticket, owner);
      const saved = await owner.read();
      if (saved.binding?.endpoint && (saved.binding.endpoint !== sub.endpoint || !saved.binding.bindingGeneration)) throw Error('notification_binding_changed');
      // An unowned legacy subscription may be removed only by the explicit
      // account transition, after validating the authoritative source owner.
      if (!saved.binding?.endpoint && !allowUnowned) return;
      await owner.write({ ...saved.binding, endpoint: sub.endpoint, state: 'unbinding' });
      // Independent local revocation must run even if the desktop is offline.
      try { await Promise.race([owner.api('/api/push/unsubscribe', { ...owner.identity, endpoint: sub.endpoint, bindingGeneration: saved.binding?.bindingGeneration }), new Promise((_, reject) => setTimeout(() => reject(Error('offline')), 4000))]); } catch {}
    }
    const result = await sub.unsubscribe();
    if (!result && await registration.pushManager.getSubscription()) throw Error('旧账号通知尚未关闭，暂未切换');
    if (owner) { live(ticket, owner); const saved = await owner.read(); await owner.write({ ...saved.binding, state: 'unbound', endpoint: null }); }
    subscribed = false;
    for (const notice of await registration.getNotifications()) notice.close();
    notify();
  }
  async function disable() {
    const owner = context, ticket = epoch;
    if (!owner) return { ok: true };
    try {
      return await mutate(owner, ticket, async () => {
        await detachOwned(owner, ticket);
        const saved = await owner.read(); await owner.write({ ...saved.binding, state: 'disabled' }, false);
        notify(); return { ok: true };
      });
    } catch (error) { return { ok: false, error: error.message }; }
  }
  async function setMuted(muted) {
    const owner = context, ticket = epoch;
    if (!owner) return { ok: true };
    try { return await mutate(owner, ticket, () => owner.api('/api/push/mute', { muted })); } catch (error) { return { ok: false, error: error.message }; }
  }
  async function test() {
    const owner = context, ticket = epoch;
    if (!owner) return { ok: false, error: 'account_context_stopped' };
    try { return await mutate(owner, ticket, () => owner.api('/api/push/test', { delayMs: 5000 })); } catch (error) { return { ok: false, error: error.message }; }
  }
  async function showLocal(title, body, tag, sessionId) {
    const owner = context, ticket = epoch;
    const display = async () => {
      if (ticket !== epoch || owner !== context) return false;
      if (!owner || !capable() || Notification.permission !== 'granted') return false;
      if (owner.isCurrent && !await owner.isCurrent()) return false;
      const saved = await owner.read(); if (ticket !== epoch || owner !== context) return false; if (!saved.enabled || saved.binding?.state !== 'active') return false;
      const data = { ...owner.identity, bindingGeneration: saved.binding.bindingGeneration, notificationId: LingerAccountStore.uid(), sessionId };
      if (registration) { await registration.showNotification(title, { body, tag: JSON.stringify([owner.userId, owner.workspaceId, tag]), data }); return true; }
      return false;
    };
    return navigator.locks?.request ? navigator.locks.request('linger-account-operation-v1', { mode: 'shared' }, display) : display();
  }
  return { init, stop, detachAccount, capability, keyChanged: () => keyStale, enable, disable, setMuted, test, showLocal, isIOS, isStandalone };
})();
