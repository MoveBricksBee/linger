// Isolated lifecycle fixtures for push ownership and SW cold-start intents.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const source = name => fs.readFileSync(path.join(__dirname, '../src-tauri/src/mobile/web/', name), 'utf8');
const target = { notificationId: 'notice-a', userId: 'a', workspaceId: 'wa', sessionId: 'same-session', bindingGeneration: 'binding-a' };

function backgroundNotices() {
  const app = source('app.js');
  const start = app.indexOf('  function showBackgroundSystemNotice(');
  const end = app.indexOf('  function detectTurns(', start);
  assert.ok(start >= 0 && end > start);
  const sessions = [];
  vm.runInNewContext(app.slice(start, end) + "showBackgroundSystemNotice(['s1', 's2']);", {
    document: { hidden: true }, sessionTitleOf: id => id,
    window: { lingerPush: { async showLocal(_title, _body, _tag, sessionId) { sessions.push(sessionId); } } },
  });
  assert.deepEqual(sessions, ['s1', 's2'], 'Simultaneous background notices belong to individual sessions');
}

async function serviceWorker() {
  const listeners = {}, rows = new Map(), shown = [], opened = [], sent = [], receipts=[];
  let failed = false;
  rows.set('identity', { revision: 1 }); rows.set('connection', { revision: 1, userId: 'a', workspaceId: 'wa', scope: 'scope-a' });
  rows.set('scope-a', { state: 'active', bindingGeneration: 'binding-a' }); rows.set('notify:a', { enabled: true });
  const request = result => {
    const pending = { result };
    queueMicrotask(() => pending.onsuccess());
    return pending;
  };
  const db = {
    async meta() { if (failed) throw Error('blocked'); return rows.get('identity'); },
    async get(_name, id) { return rows.get(id); },
    async tx(_tables, _mode, run) {
      return run({ intents: {
        getAll: () => request([...rows.values()].filter(row => row.notificationId)),
        get: id => request(rows.get(id)),
        put: row => rows.set(row.id, row),
        delete: id => rows.delete(id),
      } });
    },
    async queueNoticeReceipt(receipt) { receipts.push(receipt); },
  };
  const self = { addEventListener(type, fn) { listeners[type] = fn; },
    registration: { async showNotification(title, options) { shown.push({ title, ...options }); } },
    clients: { async matchAll() { return []; }, async openWindow(url) { opened.push(url); } },
  };
  const ctx = vm.createContext({ self, location: { origin: 'https://fixture' }, importScripts() {}, LingerAccountStore: { AccountStore: { open: async () => db }, uid: () => 'generated' }, setTimeout: fn => queueMicrotask(fn), Date, Promise, JSON });
  vm.runInContext(source('sw.js'), ctx);
  const event = async (type, data) => { let pending; listeners[type]({ ...data, waitUntil(value) { pending = value; } }); await pending; };
  await event('push', { data: { json: () => ({ ...target, title: 'private A', body: 'secret A' }) } });
  assert.equal(shown.at(-1).body, 'secret A');
  const durableNotice={...target,noticeId:'notice/'+'a'.repeat(64),targetKey:'b'.repeat(64),body:'private completion'};
  await event('push',{data:{json:()=>durableNotice}});
  assert.equal(receipts.length,1);assert.equal(receipts[0].noticeId,durableNotice.noticeId);
  assert.equal(receipts[0].body,undefined,'receipt stores identity, never message body');
  rows.set('connection', { revision: 1, userId: 'b', workspaceId: 'wb', scope: 'scope-b' });
  await event('push', { data: { json: () => ({ ...target, title: 'private A', body: 'secret A' }) } });
  assert.equal(shown.at(-1).title, 'Linger'); assert.ok(!shown.at(-1).body.includes('secret'));
  await event('push',{data:{json:()=>durableNotice}});assert.equal(receipts.length,1,'a stale account cannot report a private notice as displayed');
  failed = true;
  await event('push', { data: { json: () => ({ ...target, body: 'secret A' }) } });
  assert.ok(!shown.at(-1).body.includes('secret'), 'unreadable ownership fails to generic notice');
  failed = false;
  await event('notificationclick', { notification: { data: target, close() {} } });
  const saved = rows.get('notice-a');
  assert.deepEqual(opened, ['/phone/']); assert.equal(saved.workspaceId, 'wa');
  await event('message', { data: { ...saved, workspaceId: 'wb', type: 'open-session-ack' } });
  assert.ok(rows.has('notice-a'), 'a same-session ack from B cannot consume A intent');
  await event('message', { data: { ...saved, type: 'open-session-ack' } });
  assert.ok(!rows.has('notice-a'));
}

async function pushLifecycle() {
  const calls = [], writes = [];
  let apiOffline = false, localFails = false, unsubscribeCount = 0, heldRead;
  let subscription = { endpoint: 'https://push/one', options: { applicationServerKey: Uint8Array.of(1).buffer }, toJSON() { return { endpoint: this.endpoint, keys: {} }; }, async unsubscribe() { unsubscribeCount++; if (localFails) return false; subscription = null; return true; } };
  const registration = { pushManager: { async getSubscription() { return subscription; } }, active: { postMessage() {} }, async getNotifications() { return []; }, async showNotification() { calls.push('show'); } };
  let owner = { userId: 'a', workspaceId: 'wa', identity: { userId: 'a', workspaceId: 'wa' },
    async read() { if (heldRead) await heldRead; return { enabled: true, binding: { state: 'active', endpoint: 'https://push/one', bindingGeneration: 'binding-a' } }; },
    async write(row) { writes.push(row); },
    async api(route) { calls.push(route); if (apiOffline) throw Error('offline'); return { publicKey: 'AQ' }; },
  };
  const navigator = { serviceWorker: { async register() { return registration; }, async getRegistration() { return registration; }, addEventListener() {}, removeEventListener() {} } };
  const window = { addEventListener() {}, isSecureContext: true, PushManager: function () {}, LingerMobileAccounts: { notificationContext: () => owner } };
  const ctx = vm.createContext({ window, navigator, Notification: { permission: 'granted' }, matchMedia: () => ({ matches: false }), LingerAccountStore: { uid: () => 'new-generation' }, atob: value => Buffer.from(value, 'base64').toString('binary'), Uint8Array, setTimeout: fn => { const timer = setTimeout(fn, 5); timer.unref(); return timer; } });
  vm.runInContext(source('push.js'), ctx); const push = window.lingerPush;
  await push.init({}); assert.ok(calls.includes('/api/push/subscribe'));
  apiOffline = true;
  await push.detachAccount(); assert.equal(unsubscribeCount, 1, 'offline old desktop cannot skip local unsubscribe');
  assert.equal(writes.at(-1).state, 'unbound');
  subscription = { endpoint: 'https://push/one', async unsubscribe() { unsubscribeCount++; return false; } }; localFails = true;
  await assert.rejects(push.detachAccount(), /旧账号通知尚未关闭/);
  // Stop a context while its local-notice ownership read is awaiting storage.
  apiOffline = false; subscription = null;
  await push.init({});
  let release; heldRead = new Promise(resolve => { release = resolve; });
  const notice = push.showLocal('A', 'private A', 'session', 'same-session');
  push.stop(); owner = { ...owner, userId: 'b' }; release();
  assert.equal(await notice, false); assert.ok(!calls.includes('show'));
  heldRead = null; await push.init({});
  let startDisplay;
  navigator.locks = { request(_name, _options, work) { return new Promise(resolve => { startDisplay = () => resolve(work()); }); } };
  const queued = push.showLocal('B', 'private B', 'session', 'same-session');
  push.stop(); owner = { ...owner, userId: 'c' }; await push.init({});
  startDisplay(); assert.equal(await queued, false, 'a notice waiting for the operation lock keeps its originating owner');
  assert.ok(!calls.includes('show'));

}
async function pushOwnership() {
  let authoritative = 'a', selectedOwner, subscription, unsubscribeCount = 0, releaseMutation;
  const writes = [], calls = [], locks = [];
  const makeSubscription = id => ({ endpoint: 'https://push/' + id, async unsubscribe() { unsubscribeCount++; subscription = null; return true; } });
  const makeOwner = id => ({ userId: id, workspaceId: 'workspace-' + id, identity: { userId: id, workspaceId: 'workspace-' + id },
    async isCurrent() { return authoritative === id; },
    async read() { return { enabled: false, binding: { endpoint: 'https://push/' + id, bindingGeneration: 'binding-' + id, state: 'active' } }; },
    async write(row) { writes.push({ owner: id, row }); }, async api(route, body) { calls.push({ owner: id, route, body }); return { ok: true }; },
  });
  selectedOwner = makeOwner('a'); subscription = makeSubscription('a');
  const registration = { active: { postMessage() {} }, pushManager: { async getSubscription() { return subscription; } }, async getNotifications() { return []; } };
  const navigator = { serviceWorker: { async register() { return registration; }, async getRegistration() { return registration; }, addEventListener() {}, removeEventListener() {} } };
  const window = { addEventListener() {}, isSecureContext: true, PushManager: function () {}, LingerMobileAccounts: {
    notificationContext: () => selectedOwner,
    withNotificationOperation(work, held) {
      locks.push(held ? 'held' : 'exclusive');
      if (releaseMutation === null) return new Promise((resolve, reject) => { releaseMutation = () => Promise.resolve().then(work).then(resolve, reject); });
      return Promise.resolve().then(work);
    },
  } };
  const ctx = vm.createContext({ window, navigator, Notification: { permission: 'granted' }, matchMedia: () => ({ matches: false }), Uint8Array, setTimeout: fn => { const timer = setTimeout(fn, 5); timer.unref(); return timer; } });
  vm.runInContext(source('push.js'), ctx); const push = window.lingerPush;
  await push.init({});
  // No local epoch change: another document alone changed the authority and
  // the origin-global subscription. A late A callback must not touch B.
  authoritative = 'b'; subscription = makeSubscription('b');
  await assert.rejects(push.detachAccount(), /account_context_stopped/);
  assert.equal((await push.enable()).ok, false);
  assert.equal((await push.setMuted(true)).ok, false);
  assert.equal(await push.showLocal('A', 'private A', 'session', 'same-session'), false);
  assert.equal(unsubscribeCount, 0); assert.deepEqual(writes, []); assert.deepEqual(calls, []);
  authoritative = 'a';
  await assert.rejects(push.detachAccount(), /notification_binding_changed/);
  assert.equal(unsubscribeCount, 0, 'matching local epoch alone cannot authorize a different endpoint');
  // Authority is rechecked after the operation lock is acquired, rather than
  // only when a callback first queues its work.
  subscription = makeSubscription('a'); releaseMutation = null;
  const queued = push.detachAccount();
  authoritative = 'b'; subscription = makeSubscription('b'); releaseMutation();
  await assert.rejects(queued, /account_context_stopped/);
  assert.equal(unsubscribeCount, 0);
  releaseMutation = undefined; selectedOwner = makeOwner('b'); await push.init({});
  await push.detachAccount();
  assert.equal(unsubscribeCount, 1, 'the current B owner can still detach its own subscription');
  assert.equal(calls.at(-1).owner, 'b'); assert.equal(calls.at(-1).body.bindingGeneration, 'binding-b');
  assert.equal(writes.at(-1).row.state, 'unbound'); assert.ok(locks.length >= 6);
}
(async () => { backgroundNotices(); await serviceWorker(); await pushLifecycle(); await pushOwnership(); console.log('PASS: per-session background notices, SW body ownership, storage failure, cold-click intent/ack, offline unsubscribe, failed local unsubscribe, stale-tab/queued-mutation/endpoint ownership, late local notice'); })().catch(error => { console.error(error); process.exitCode = 1; });
