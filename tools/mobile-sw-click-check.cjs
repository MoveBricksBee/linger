// 手机端 Service Worker「点通知 → 打开会话」的离线检查：把 sw.js 跑在一个假 self 里，
// 模拟 iOS 上会出的几种情况（focus 抛错、窗口晚到、页面 ack、页面来问），断言投递行为。
// 方案见 docs/plans/2026-09-07-mobile-notification-click-deep-link.md §4.4。
// 跑法：node tools/mobile-sw-click-check.cjs
'use strict';
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const src = fs.readFileSync(path.join(__dirname, '..', 'src-tauri', 'src', 'mobile', 'web', 'sw.js'), 'utf8');

let failed = 0;
function check(ok, name, detail) {
  if (!ok) failed += 1;
  console.log((ok ? 'PASS' : 'FAIL'), name, ok || detail === undefined ? '' : JSON.stringify(detail));
}

/** 每个场景一个全新的 SW 世界：假 clients / 假定时器 / 假时钟。 */
function world({ focusThrows = false, openWindowReturnsClient = true, direct = false, blockedWrite = false } = {}) {
  const listeners = {};
  const windows = [];
  const timers = [];
  const opened = [];
  const origin = 'https://mobile.fixture';
  const entry = direct ? '/' : '/phone/';
  const intents = new Map();
  const request = result => {
    const pending = { result };
    queueMicrotask(() => pending.onsuccess());
    return pending;
  };
  const db = {
    async meta() { return { mode: direct ? 'direct' : 'account' }; },
    async get(_table, id) { return intents.get(id); },
    async tx(_tables, _mode, run) {
      if (blockedWrite) throw Error('IndexedDB is unavailable');
      return run({ intents: {
        getAll: () => request([...intents.values()]),
        get: id => request(intents.get(id)),
        put: row => intents.set(row.id, row),
        delete: id => intents.delete(id),
      } });
    },
  };
  let now = 1_000_000, nextId = 0;

  const makeClient = (id, pathname = entry, focused = false) => {
    const client = { id, url: new URL(pathname, origin).href, received: [], focusCalls: 0, focused };
    client.postMessage = (msg) => client.received.push(msg);
    client.focus = async () => {
      client.focusCalls += 1;
      if (focusThrows) throw new TypeError('WindowClient focus failed');
      return client;
    };
    return client;
  };

  const self = {
    addEventListener: (type, fn) => { (listeners[type] = listeners[type] || []).push(fn); },
    skipWaiting: () => {},
    clients: {
      claim: async () => {},
      matchAll: async () => windows.slice(),
      openWindow: async (url) => {
        opened.push(url);
        if (!openWindowReturnsClient) return null;
        const client = makeClient('opened', url);
        windows.push(client);
        return client;
      },
    },
    registration: { showNotification: async () => {} },
  };
  const context = {
    self,
    console,
    URL,
    location: { origin },
    importScripts() {},
    LingerAccountStore: { AccountStore: { open: async () => db }, uid: () => 'click-' + ++nextId },
    setTimeout: (fn, ms) => { timers.push({ fn, ms }); return timers.length; },
    Date: { now: () => now },
  };
  context.globalThis = context;
  vm.createContext(context);
  new vm.Script(src, { filename: 'sw.js' }).runInContext(context);

  const settle = async () => { for (let i = 0; i < 25; i++) await new Promise((r) => setImmediate(r)); };
  const dispatch = async (type, event) => {
    for (const fn of listeners[type] || []) fn(event);
    await settle();
  };

  return {
    windows,
    opened,
    intents,
    makeClient,
    addWindow: (...args) => { const c = makeClient(...args); windows.push(c); return c; },
    advance: (ms) => { now += ms; },
    settle,
    /** 触发下一次已排的定时器（补投间隔），并让后续微任务跑完。 */
    async fireTimer() {
      const t = timers.shift();
      if (!t) return null;
      t.fn();
      await settle();
      return t.ms;
    },
    /** 把剩下的定时器全部按顺序触发。 */
    async fireAllTimers() {
      const fired = [];
      while (timers.length) fired.push(await this.fireTimer());
      return fired;
    },
    pendingTimers: () => timers.map((t) => t.ms),
    async click(sessionId) {
      const waited = [];
      let closed = 0;
      await dispatch('notificationclick', {
        notification: { data: { sessionId, notificationId: 'notice-' + sessionId }, close: () => { closed += 1; } },
        waitUntil: (p) => waited.push(p),
      });
      return { waited, closed: () => closed };
    },
    async pageMessage(data, source) {
      let work;
      await dispatch('message', { data, source, waitUntil: promise => { work = promise; } });
      await work;
    },
    openSessionCount: (client, sid) => client.received.filter((m) => m.type === 'open-session' && m.sessionId === sid).length,
  };
}

(async () => {
  // 场景 1：应用开着但 focus 抛 TypeError（iOS 刚拉起的惰性窗口）——照样投递；页面 ack 后不再补投。
  {
    const w = world({ focusThrows: true });
    const page = w.addWindow('pwa');
    const { waited, closed } = await w.click('s1');
    check(closed() === 1, '1. 点击后先关掉通知');
    check(page.focusCalls === 1, '1. 对已开窗口调了 focus');
    check(w.openSessionCount(page, 's1') === 1, '1. focus 抛错仍立即投出 open-session', page.received);
    check(w.opened.length === 0, '1. 有窗口时不 openWindow', w.opened);
    check(w.pendingTimers().length === 1 && w.pendingTimers()[0] === 1000, '1. 排了第一次补投（1s）', w.pendingTimers());
    // waitUntil 的 promise 要等补投跑完才落定：先挂上观察，ack + 触发定时器之后再看它有没有 reject。
    let rejected = false;
    let settled = false;
    Promise.all(waited).then(() => { settled = true; }, () => { rejected = true; settled = true; });
    await w.pageMessage({ ...page.received[0], type: 'open-session-ack' }, page);
    await w.fireAllTimers();
    await w.settle();
    check(settled && !rejected, '1. waitUntil 的 promise 正常落定、没有 reject', { settled, rejected });
    check(w.openSessionCount(page, 's1') === 1, '1. ack 之后不再补投', page.received);
  }

  // 场景 2：没有 ack 的话，四轮全投（0 / 1 / 2.5 / 5 秒），每轮重新找窗口。
  {
    const w = world();
    const page = w.addWindow('pwa');
    await w.click('s1');
    const fired = await w.fireAllTimers();
    check(fired.join(',') === '1000,1500,2500', '2. 补投间隔 1s / 1.5s / 2.5s（累计 1 / 2.5 / 5 秒）', fired);
    check(w.openSessionCount(page, 's1') === 4, '2. 不 ack 时共投 4 次', page.received.length);
  }

  // 场景 3：应用没开。iOS 可能不给 openWindow 返回窗口，晚到的手机页仍应收到会话。
  {
    const w = world({ openWindowReturnsClient: false });
    await w.click('s1');
    check(w.opened.length === 1 && w.opened[0] === '/phone/', '3. 无窗口时打开中继手机页', w.opened);
    check(w.windows.length === 0, '3. 第 0 轮没有窗口可投');
    const late = w.addWindow('late');
    await w.fireTimer();
    check(w.openSessionCount(late, 's1') === 1, '3. 晚到的窗口在下一轮补投里收到', late.received);
    await w.pageMessage({ ...late.received[0], type: 'open-session-ack' }, late);
    await w.fireAllTimers();
    check(w.openSessionCount(late, 's1') === 1, '3. ack 后停止', late.received.length);
  }

  // 场景 4：页面启动来问 pending-open?：60s 内回 open-session；ack 之后 / 过期之后不回；别的会话的 ack 不影响。
  {
    const w = world({ openWindowReturnsClient: false });
    await w.click('s2');
    const asker = w.makeClient('asker');
    await w.pageMessage({ type: 'pending-open?' }, asker);
    check(w.openSessionCount(asker, 's2') === 1, '4. 有待打开时回 open-session', asker.received);
    await w.pageMessage({ ...asker.received[0], sessionId: 'other', type: 'open-session-ack' }, asker);
    await w.pageMessage({ type: 'pending-open?' }, asker);
    check(w.openSessionCount(asker, 's2') === 2, '4. 别的会话的 ack 不清掉它', asker.received);
    await w.pageMessage({ ...asker.received[0], type: 'open-session-ack' }, asker);
    await w.pageMessage({ type: 'pending-open?' }, asker);
    check(w.openSessionCount(asker, 's2') === 2, '4. ack 之后不再回', asker.received);
    await w.fireAllTimers();

    const w2 = world({ openWindowReturnsClient: false });
    await w2.click('s3');
    w2.advance(60001);
    const late = w2.makeClient('late-asker');
    await w2.pageMessage({ type: 'pending-open?' }, late);
    check(late.received.length === 0, '4. 超过 60s 不回', late.received);
    await w2.fireAllTimers();
  }

  // 场景 5：没有 sessionId 的通知（测试推送）：聚焦 / 打开应用即止，不投消息、不留待打开。
  {
    const w = world();
    const page = w.addWindow('pwa');
    await w.click(null);
    check(page.focusCalls === 1 && page.received.length === 0, '5. 无 sessionId：只聚焦不投消息', page.received);
    check(w.intents.size === 0, '5. 无 sessionId：不保存会话意图');
    check(w.pendingTimers().length === 0, '5. 无 sessionId：不排补投');
    const asker = w.makeClient('asker');
    await w.pageMessage({ type: 'pending-open?' }, asker);
    check(asker.received.length === 0, '5. 无 sessionId：pending-open? 没东西可回');

    const w2 = world();
    await w2.click(null);
    check(w2.opened.length === 1 && w2.opened[0] === '/phone/', '5. 无窗口无 sessionId：打开中继手机页', w2.opened);
  }

  // 场景 6：SW 没有 fetch 处理器（不缓存、不代理），push 处理器仍在。
  {
    check(!src.includes("addEventListener('fetch'"), '6. sw.js 不注册 fetch 处理器');
    check(src.includes("addEventListener('push'"), '6. sw.js 仍处理 push');
  }

  {
    const w = world();
    const homepage = w.addWindow('home', '/', true);
    const phone = w.addWindow('phone', '/phone/');
    await w.click('s7');
    await w.pageMessage({ type: 'pending-open?' }, homepage);
    check(homepage.focusCalls === 0 && homepage.received.length === 0, '7. 中继首页即使有焦点也拿不到会话');
    check(phone.focusCalls === 1 && w.openSessionCount(phone, 's7') === 1, '7. 焦点和会话交给同一个手机页');
    await w.fireAllTimers();
  }

  {
    const w = world({ direct: true, openWindowReturnsClient: false });
    w.addWindow('old-404', '/phone/', true);
    await w.click('s8');
    await w.fireAllTimers();
    const phone = w.addWindow('direct');
    await w.pageMessage({ type: 'pending-open?' }, phone);
    check(w.opened[0] === '/', '8. 直连冷启动打开直连首页', w.opened);
    check(w.openSessionCount(phone, 's8') === 1, '8. 手机页晚于重试窗口启动也能恢复会话', phone.received);
  }

  {
    const w = world({ direct: true, blockedWrite: true });
    await w.click('s9');
    check(w.opened[0] === '/', '9. 写入失败也能打开直连手机页', w.opened);
  }

  {
    const w = world(), phone = w.addWindow('phone');
    await w.click('s10');
    const firstTap = phone.received.at(-1);
    await w.click('s10');
    const secondTap = phone.received.at(-1);
    await w.pageMessage({ ...firstTap, type: 'open-session-ack' }, phone);
    check(w.intents.get(secondTap.notificationId)?.clickId === secondTap.clickId,
      '10. 同一通知再次点击时，第一次的回执不能清掉第二次点击');
    await w.pageMessage({ ...secondTap, type: 'open-session-ack' }, phone);
    await w.fireAllTimers();
    check(w.intents.size === 0, '10. 最新点击收到回执后结算');
  }

  console.log(failed ? `\n${failed} 项失败` : '\n全部通过');
  process.exit(failed ? 1 : 0);
})().catch((e) => {
  console.error('检查脚本本身出错：', e);
  process.exit(1);
});
