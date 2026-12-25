/* Account coordinator. One active identity per origin; one disposable app
 * context per account/workspace. No credentials in DOM or channel messages. */
(function () {
  'use strict';
  const nativeWindow = window, nativeDocument = document;
  const nativeFetch = window.fetch.bind(window);
  const devicePreferenceKeys = [...window.lingerMobileAppearance.storageKeys,
    'linger.mobile.dnd.v1', 'linger.mobile.sound.v1', 'linger.mobile.sound.profile.v1', 'linger.mobile.client'];
  // Preferences may be unavailable even when IndexedDB works (private mode or
  // blocked site storage). Drafts never rely on this best-effort adapter.
  const memoryPreferences = new Map();
  let persistentPreferences;
  try { persistentPreferences = window.localStorage; } catch {}
  const storage = {
    get length() { try { return persistentPreferences?.length || memoryPreferences.size; } catch { return memoryPreferences.size; } },
    key(index) { try { return persistentPreferences?.key(index) ?? [...memoryPreferences.keys()][index] ?? null; } catch { return [...memoryPreferences.keys()][index] ?? null; } },
    getItem(key) { try { return persistentPreferences?.getItem(key) ?? memoryPreferences.get(key) ?? null; } catch { return memoryPreferences.get(key) ?? null; } },
    setItem(key, value) { memoryPreferences.set(key, String(value)); try { persistentPreferences?.setItem(key, value); } catch {} },
    removeItem(key) { memoryPreferences.delete(key); try { persistentPreferences?.removeItem(key); } catch {} },
  };
  const { AccountStore, VolatileAccountStore, uid, recordKey } = LingerAccountStore;
  let store, template, current, startApp, snapshot, panel, panelError, accountEntry, panelReturnFocus, pendingLogin = null;
  let pendingAccountId = null;
  const panelTitles = {
    menu: '账号', appearance: '外观', alerts: '提醒设置', accounts: '切换账号',
    clientAccounts: '客户端账号',
  };
  let panelPage = 'menu';
  let loginActive = false, pendingLoginActivation = false;
  let operationBusy = false, retryTimer = 0, incomingLogin = null, buildEpoch = 0;
  let incomingSecureDevice = '';
  let refreshVersion = 0, latestRefresh = null, snapshotStore = null;
  let accountRefresh = null, accountRefreshTimer = 0;
  const accountSummaries = new Map();
  const presenceLabels = { online: '在线', offline: '离线', checking: '检测中…', unknown: '状态未知' };
  const tabId = uid(), waits = new Map();
  const TAB_LOCK_PREFIX = 'linger-account-tab-v1:';
  let membershipRegistered = false;
  const channel = typeof BroadcastChannel === 'function' ? new BroadcastChannel('linger-accounts-v1') : null;
  let deviceId;
  try { deviceId = storage.getItem('linger.mobile.client'); if (!deviceId) { deviceId = 'phone-' + uid(); storage.setItem('linger.mobile.client', deviceId); } } catch { deviceId = 'phone-' + uid(); }
  const message = error => String(error?.message || error);
  const post = data => { if (store?.durable !== false) channel?.postMessage({ ...data, tabId }); };
  const timeout = (ms, text) => new Promise((_, reject) => setTimeout(() => reject(Error(text)), ms));
  function report(text) { if (panelError) panelError.textContent = text || ''; }
  function refresh() {
    latestRefresh = loadAccountSnapshot(++refreshVersion, store);
    return latestRefresh;
  }
  async function loadAccountSnapshot(version, sourceStore) {
    const [meta, accounts, operation, imported] = await Promise.all([
      sourceStore.meta(), sourceStore.accounts(), sourceStore.get('meta', 'remote'), sourceStore.get('meta', 'incomingLogin')
    ]);
    const remote = operation || imported;
    const unread = await Promise.all(accounts.map(account => sourceStore.get('meta', 'unread:' + account.id)));
    const latestMeta = await sourceStore.meta();
    if (version !== refreshVersion) return latestRefresh;
    if (sourceStore !== store || meta.revision !== latestMeta.revision ||
        snapshotStore === sourceStore && snapshot && meta.revision < snapshot.meta.revision) return refresh();
    const counts = new Map(unread.filter(Boolean).map(row => [row.accountId, row]));
    if (sourceStore === snapshotStore && meta.revision === snapshot?.meta.revision) {
      // The directory read can finish behind a newer unread write without an
      // identity revision change. Keep that newer result in the same identity.
      for (const account of accounts) {
        const latest = snapshot.unread?.get(account.id), loaded = counts.get(account.id);
        if ((latest?.updatedAt || 0) > (loaded?.updatedAt || 0)) counts.set(account.id, latest);
      }
    }
    snapshot = { meta, accounts, remote, unread: counts };
    snapshotStore = sourceStore;
    render();
    return snapshot;
  }
  function active() { return snapshot?.meta.mode === 'account' ? snapshot.accounts.find(a => a.id === snapshot.meta.activeAccountId) : null; }
  function scopeFor(account, metadata) { return JSON.stringify([location.origin, account?.userId || metadata.userId || 'direct', metadata.workspaceId]); }
  function authPath(path, identity, metadata) {
    const url = new URL(path, location.origin);
    if (url.origin !== location.origin) throw Error('cross_origin_auth_refused');
    if (identity.direct) url.searchParams.set('k', identity.token); else url.searchParams.set('s', identity.token);
    url.searchParams.set('client', deviceId);
    if (!identity.direct && identity.deviceId) url.searchParams.set('device', identity.deviceId);
    if (metadata?.workspaceId && url.pathname !== '/api/connection') {
      url.searchParams.set('workspaceId', metadata.workspaceId);
      url.searchParams.set('generation', metadata.generation);
    }
    return url.pathname + url.search;
  }
  async function inspect(token) {
    let response;
    try { response = await nativeFetch('/_account/me', { headers: { Authorization: 'Bearer ' + token }, cache: 'no-store', signal: AbortSignal.timeout(15000) }); }
    catch { throw Error('network: 暂时无法检查登录态'); }
    if (response.status === 404) throw Error('server_upgrade_required: 中继服务需要升级');
    if (response.status === 401 || response.status === 403) throw Error('credential_invalid: 请重新登录此账号');
    if (!response.ok) throw Error('network: 暂时无法检查登录态');
    const me = await response.json();
    if (me.kind !== 'phone' || !me.userId || !me.email) throw Error('identity_mismatch');
    return me;
  }
  async function connection(identity, signal = AbortSignal.timeout(10000)) {
    const response = await nativeFetch(authPath('/api/connection', identity), { cache: 'no-store', signal });
    if (response.status === 409 || response.status === 503) {
      const result=await response.json().catch(()=>({}));
      const error=Error(result.error==='device_selection_required'?'请选择要连接的电脑':result.error==='selected_device_offline'?'选中的电脑离线，请选择其他电脑':'desktop_offline: 此账号的电脑离线');
      error.devices=result.devices; throw error;
    }
    if (response.status === 503) throw Error('desktop_offline: 此账号的电脑离线');
    if (response.status === 401 || response.status === 403) throw Error(identity.direct ? '配对已失效，请在电脑重新扫码' : 'credential_check_required');
    if (!response.ok) throw Error('desktop_upgrade_required: 电脑端需要升级');
    const meta = await response.json();
    const selected=response.headers?.get('X-Linger-Device');
    if(!identity.direct&&selected&&(selected==='legacy'||/^[A-Za-z0-9_-]{8,128}$/.test(selected)))identity.deviceId=selected;
    if (!meta.workspaceId || !meta.capabilities?.includes('workspace-guard-v1')) throw Error('desktop_upgrade_required: 电脑端需要升级');
    return meta;
  }
  async function readAccountPresence(account, deviceId, signal) {
    const url = authPath('/api/devices', { direct: false, token: account.token });
    try {
      const response = await nativeFetch(url, { cache: 'no-store', signal });
      if (!response.ok) return 'unknown';
      const result = await response.json();
      const devices = result?.devices;
      if (result?.ok !== true || !Array.isArray(devices)
        || !devices.every(device => typeof device?.id === 'string' && typeof device.online === 'boolean')) return 'unknown';
      return devices.some(device => device.online && (!deviceId || device.id === deviceId)) ? 'online' : 'offline';
    } catch { return 'unknown'; }
  }
  async function exclusive(work) {
    if (operationBusy) throw Error('账号操作正在进行');
    if (store?.durable !== false && (!membershipRegistered || !navigator.locks?.query || !channel)) throw Error('此浏览器缺少安全的跨页面账号操作支持，请升级浏览器');
    stopAccountRefresh(true);
    operationBusy = true; render();
    try {
      if (!navigator.locks?.request) return await work();
      const controller = new AbortController(); let acquired = false;
      const timer = setTimeout(() => controller.abort(), 15000);
      try {
        return await navigator.locks.request('linger-account-operation-v1', { mode: 'exclusive', signal: controller.signal }, async () => { acquired = true; clearTimeout(timer); return work(); });
      } catch (error) {
        if (!acquired && controller.signal.aborted) throw Error('另一个页面正在登录或切换账号，请稍后重试，或关闭该页面');
        throw error;
      } finally { clearTimeout(timer); }
    }
    finally { operationBusy = false; render(); scheduleAccountRefresh(); setTimeout(() => resumeNotification().catch(error => report(message(error))), 0); }
  }
  async function registerTab() {
    if (!navigator.locks?.request || !navigator.locks?.query || !channel) return;
    // Joining shares the operation lock, so a tab cannot start editing halfway
    // through another tab's exclusive prepare/commit transaction.
    await navigator.locks.request('linger-account-operation-v1', { mode: 'shared' }, async () => {
      await new Promise((resolve, reject) => {
        // The browser releases this unique lock when the document crashes or
        // closes. Heartbeats are not an authoritative list of live documents.
        navigator.locks.request(TAB_LOCK_PREFIX + tabId, () => {
          membershipRegistered = true; resolve();
          return new Promise(() => {});
        }).catch(reject);
      });
    });
  }
  async function prepareLocal(operationId) {
    if (!current) return;
    current.frozen = true;
    current.root.inert = true;
    try {
      for (const module of ['lingerWorkflows', 'lingerDevTeams', 'lingerAutonomous']) {
        const ready = await window[module]?.prepareAccountSwitch?.();
        if (ready === false) throw Error('其他面板有未保存内容，暂未切换');
      }
      await current.flush();
      current.preparedOperation = operationId;
    } catch (error) { current.frozen = false; current.root.inert = false; throw error; }
  }
  function thaw(operationId) {
    if (!current || current.preparedOperation && current.preparedOperation !== operationId) return;
    current.preparedOperation = null; current.frozen = false; current.root.inert = false;
  }
  async function barrier(operationId, revision) {
    await store.put('meta', { id: 'switch', operationId, sourceRevision: revision, owner: tabId, phase: 'preparing', at: Date.now() });
    await prepareLocal(operationId);
    const membership = store.durable ? await navigator.locks.query() : { held: [] };
    const participants = membership.held.filter(lock => lock.name.startsWith(TAB_LOCK_PREFIX))
      .map(lock => lock.name.slice(TAB_LOCK_PREFIX.length)).filter(id => id !== tabId);
    const replies = new Map();
    let resolve, reject;
    const ready = new Promise((yes, no) => { resolve = yes; reject = no; });
    waits.set(operationId, { participants, replies, resolve, reject });
    post({ type: 'prepare', operationId, revision });
    if (!participants.length) resolve();
    try { await Promise.race([ready, timeout(7000, '其他页面尚未保存草稿，请返回该页处理后重试')]); }
    finally { waits.delete(operationId); }
  }
  async function finishBarrier(operationId, committed) {
    // Identity revision is the commit authority even if this notification or
    // intent cleanup fails. Restored tabs always read it before resuming.
    await store.delete('meta', 'switch').catch(() => {});
    post({ type: committed ? 'commit' : 'abort', operationId });
    if (!committed) thaw(operationId);
  }
  async function transition(change, held = false, expectedRevision = null, remove = null) {
    const work = async () => {
      await refresh();
      const revision = snapshot.meta.revision, operationId = uid();
      if (expectedRevision !== null && revision !== expectedRevision) throw Error('account_revision_conflict');
      let committed = false, stopped = false;
      try {
        await barrier(operationId, revision);
        await window.lingerPush?.detachAccount?.({ accountOperationHeld: true });
        current?.stop(); stopped = true;
        const next = await store.identity(revision, change, remove);
        committed = true; snapshot = next;
        await finishBarrier(operationId, true);
        await rebuild();
        return next;
      } catch (error) {
        await finishBarrier(operationId, committed);
        if (stopped) await rebuild();
        throw error;
      }
    };
    return held ? work() : exclusive(work);
  }
  async function switchAccount(id) {
    return exclusive(async () => {
    await refresh();
    const target = snapshot.accounts.find(a => a.id === id);
    if (!target?.token) throw Error('请重新登录此账号');
    if (snapshot.meta.activeAccountId === id && snapshot.meta.mode === 'account') return;
    let me;
    try { me = await inspect(target.token); }
    catch (error) {
      if (message(error).startsWith('credential_invalid:')) await store.identity(null, (_, accounts) => { const a = accounts.find(a => a.id === id); if (a) a.status = 'reauth_required'; });
      await refresh(); throw error;
    }
    if (target.userId && (me.userId !== target.userId || me.email !== target.email)) throw Error('identity_mismatch');
    await transition((meta, accounts) => {
      const account = accounts.find(a => a.id === id);
      if (!account || account.token !== target.token) throw Error('account_revision_conflict');
      const canonical = accounts.find(a => a.userId === me.userId && a.id !== account.id);
      if (canonical) { canonical.token = account.token; accounts.splice(accounts.indexOf(account), 1); }
      const selected = canonical || account;
      Object.assign(selected, { userId: me.userId, email: me.email, lastUsedAt: Date.now(), lastValidatedAt: Date.now(), status: 'saved' });
      meta.activeAccountId = selected.id; meta.mode = 'account';
    }, true);
    panel?.close();
    });
  }
  async function openDevices(devices) {
    const ctx=current;if(!ctx?.account||ctx.identity.direct)return;
    const id=ctx.account.id,revision=ctx.revision;
    if(ctx.stopped)return;
    const dialog=document.createElement('dialog');dialog.className='account-devices';dialog.setAttribute('aria-label','选择执行电脑');
    const title=document.createElement('h2');title.textContent='选择执行电脑';dialog.append(title);
    const hint=document.createElement('p');hint.textContent='会话、草稿和任务按电脑工作区隔离。切换前会保存当前草稿。';dialog.append(hint);
    for(const device of devices||[]){
      const button=document.createElement('button');button.type='button';button.textContent=(device.name||device.id)+' · '+(device.online?'在线':'离线')+(ctx.identity.deviceId===device.id?' · 当前':'');button.disabled=!device.online;
      button.onclick=async()=>{
        const disabled = [...dialog.querySelectorAll('button')].map(node => [node, node.disabled]);
        disabled.forEach(([node]) => { node.disabled = true; });
        try{await transition((meta,accounts)=>{const row=accounts.find(a=>a.id===id);if(!row||meta.activeAccountId!==id)throw Error('account_context_stopped');row.selectedDeviceId=device.id;},false,revision);dialog.close();panel?.close();}
        catch(error){
          hint.textContent=message(error);
          disabled.forEach(([node, wasDisabled]) => { node.disabled = wasDisabled; });
        }
      };dialog.append(button);
    }
    const close=document.createElement('button');close.type='button';close.textContent='关闭';close.onclick=()=>dialog.close();dialog.append(close);
    dialog.addEventListener('close', () => dialog.remove(), { once: true });
    document.body.append(dialog);dialog.showModal();
  }
  async function saveLogin(payload, held = false, expectedRevision = null) {
    if (!payload.ok || !payload.token) throw Error(payload.error || '登录没有完成');
    const me = await inspect(payload.token);
    await refresh();
    const repairing = pendingLogin;
    const activateAfterLogin = pendingLoginActivation;
    const target = repairing && snapshot.accounts.find(a => a.id === repairing);
    if (target && (target.userId !== me.userId || target.email !== me.email)) throw Error('请登录所选账号');
    const edit = (meta, accounts) => {
      let row = accounts.find(a => a.userId === me.userId);
      if (!row) { row = { id: uid(), userId: me.userId, email: me.email, label: '', lastUsedAt: 0 }; accounts.push(row); }
      Object.assign(row, { token: payload.token, status: 'saved', lastValidatedAt: Date.now() });
      if (!repairing || activateAfterLogin || meta.activeAccountId === row.id) { meta.activeAccountId = row.id; meta.mode = 'account'; row.lastUsedAt = Date.now(); }
    };
    if (target && snapshot.meta.activeAccountId !== target.id && !activateAfterLogin) {
      if (held) await store.identity(expectedRevision, edit); else await exclusive(() => store.identity(expectedRevision, edit));
      await refresh(); cancelLogin();
    } else await transition(edit, held, expectedRevision);
    pendingLogin = null; pendingLoginActivation = false; loginActive = false; panel?.close();
    if (current?.identity.token && !current.metadata.workspaceId) scheduleConnectionRetry(current);
    setTimeout(() => resumeNotification().catch(error => report(message(error))), 0);
  }
  async function resetTarget(email, held = false) {
    await refresh(); const target = snapshot.accounts.find(a => a.email === email.trim().toLowerCase()); if (!target) return;
    const edit = (meta, accounts) => { const row = accounts.find(a => a.id === target.id); row.token = ''; row.status = 'reauth_required'; if (meta.activeAccountId === row.id) meta.activeAccountId = null; };
    if (snapshot.meta.activeAccountId === target.id) await transition(edit, held);
    else if (held) await store.identity(null, edit); else await exclusive(() => store.identity(null, edit));
    await refresh();
  }
  async function recoverRemote(held = false) {
    const work = async () => {
      const intent = await store.get('meta', 'remote');
      if (!intent) {
        const imported = await store.get('meta', 'incomingLogin'); if (!imported) return;
        pendingLogin = null; pendingLoginActivation = false;
        try { await saveLogin(imported.payload, true); }
        catch (error) { if (message(error).startsWith('credential_invalid:')) await store.delete('meta', 'incomingLogin'); throw error; }
        await store.delete('meta', 'incomingLogin'); await refresh(); return;
      }
      if (intent.kind === 'login' && intent.result?.token) {
        pendingLogin = intent.repairAccountId || null;
        pendingLoginActivation = intent.activateOnLogin === true;
        await saveLogin(intent.result, true);
        await store.delete('meta', 'remote'); await refresh(); return;
      }
      await refresh(); const account = snapshot.accounts.find(a => a.id === intent.accountId);
      if (account?.token) {
        try { await inspect(account.token); }
        catch (error) {
          if (!message(error).startsWith('credential_invalid:')) throw error;
          await resetTarget(account.email, true);
        }
      }
      await store.delete('meta', 'remote');
      await refresh();
    };
    return held ? work() : exclusive(work);
  }
  async function accountRequest(path, body, onProgress = () => {}) {
    onProgress('正在等待账号处理…');
    return exclusive(async () => {
      await refresh();
      if (snapshot.remote) throw Error('上一次账号操作结果待核对，请打开账号列表恢复');
      if (snapshot.meta.mode === 'direct') { openRelayLogin(); throw Error('请在中继入口登录账号'); }
      const revision = snapshot.meta.revision;
      const target = snapshot.accounts.find(a => a.email === String(body.email || '').trim().toLowerCase());
      const intent = { id: 'remote', operationId: uid(), kind: path.endsWith('/reset') ? 'reset' : 'login', accountId: target?.id || null, email: body.email, repairAccountId: pendingLogin, activateOnLogin: pendingLoginActivation, sourceRevision: revision };
      const sourceContext = current;
      await store.put('meta', intent);
      try {
        if (target && snapshot.meta.activeAccountId === target.id) { onProgress('正在保存当前账号的草稿…'); await prepareLocal(intent.operationId); }
        onProgress('正在验证账号和密码…');
        const response = await nativeFetch(path, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body), signal: AbortSignal.timeout(20000) });
        let payload;
        try { payload = await response.json(); } catch { throw Error('服务器返回异常（HTTP ' + response.status + '），请稍后重试'); }
        if (!response.ok || !payload.ok) {
          if (response.status >= 400 && response.status < 500) await store.delete('meta', 'remote');
          throw Error(payload.error || '账号请求未完成');
        }
        if (intent.kind === 'login') {
          onProgress('账号密码已验证，正在切换账号…');
          // Keep the issued credential recoverable before validation/activation:
          // the relay may already have revoked this account's previous token.
          await store.put('meta', { ...intent, result: payload });
          await saveLogin(payload, true, revision);
          if (current) {
            current.credentialsVerified = true;
            const gate = current.root.querySelector('#pair-screen'), hint = current.root.querySelector('#account-err');
            if (gate && !gate.hidden && hint) {
              hint.dataset.state = 'pending';
              hint.textContent = '账号密码已验证。' + (hint.textContent.replace(/^[a-z_]+:\s*/, '') || '已保存登录，请保持电脑端 Linger 在线');
            }
          }
        } else await resetTarget(body.email, true);
        await store.delete('meta', 'remote');
        return { ok: true, stored: true };
      } catch (error) {
        if (target && snapshot?.meta.activeAccountId === target.id) {
          await recoverRemote(true).catch(() => {});
        }
        throw error;
      } finally {
        const unresolved = await store.get('meta', 'remote');
        if (sourceContext === current && unresolved?.accountId && unresolved.accountId === current?.account?.id) {
          current.frozen = true; current.root.inert = true;
          if (!panel.open) panel.showModal(); report('账号操作结果待核验，原认证上下文已暂停');
        } else if (sourceContext === current && current?.frozen) thaw(current.preparedOperation);
        await refresh();
      }
    });
  }
  async function forget(id, remove) {
    return exclusive(async () => {
    await refresh(); const account = snapshot.accounts.find(a => a.id === id); if (!account) return;
    const counts = await userCounts(account.userId);
    if (remove && !confirm('从本机移除 ' + account.email + '？将清除 ' + counts.drafts + ' 份草稿和 ' + counts.pending + ' 条待核对记录。')) return;
    let revoked = !account.token;
    const edit = (meta, accounts) => {
      const row = accounts.find(a => a.id === id);
      if (!row || row.token !== account.token) throw Error('account_revision_conflict');
      if (remove) accounts.splice(accounts.indexOf(row), 1); else { row.token = ''; row.status = 'reauth_required'; }
      if (meta.activeAccountId === id) meta.activeAccountId = null;
    };
    // Clear this device's authority even when the revocation endpoint is down.
    const removal = remove ? { userId: account.userId, accountId: account.id } : null;
    if (snapshot.meta.activeAccountId === id) await transition(edit, true, null, removal); else await store.identity(null, edit, removal);
    if (remove && account.userId) {
      const partitionPrefix = JSON.stringify([location.origin, account.userId]).slice(0, -1) + ',';
      for (let index = storage.length - 1; index >= 0; index--) {
        const key = storage.key(index);
        if (key?.startsWith('linger.partition.' + partitionPrefix) || key?.startsWith('linger.autonomous.pending.' + partitionPrefix)) storage.removeItem(key);
      }
    }
    if (account.token) {
      try { const response = await nativeFetch('/_account/logout', { method: 'POST', headers: { Authorization: 'Bearer ' + account.token, 'Content-Type': 'application/json' }, body: '{}', signal: AbortSignal.timeout(10000) }); revoked = response.ok || response.status === 401; } catch {}
    }
    await refresh(); if (!revoked) report('仅已从本机清除，服务端撤销未确认');
    });
  }
  async function userCounts(userId) {
    return store.tx(['drafts', 'conflicts', 'submissions'], 'readonly', async s => {
      const all = name => new Promise((resolve, reject) => { const req = s[name].getAll(); req.onsuccess = () => resolve(req.result); req.onerror = () => reject(req.error); });
      const belongs = row => { try { const part = JSON.parse(row.scope); return part[0] === location.origin && part[1] === userId; } catch { return false; } };
      const drafts = [...await all('drafts'), ...await all('conflicts')].filter(row => belongs(row) && (row.text || row.attachmentIds?.length || row.review));
      const pending = (await all('submissions')).filter(row => belongs(row) && ['prepared', 'unknown', 'queued'].includes(row.state));
      return { drafts: drafts.length, pending: pending.length };
    });
  }
  function cancelLogin() {
    pendingLogin = null; pendingLoginActivation = false; loginActive = false;
    if (!current) return;
    const pair = current.root.querySelector('#pair-screen'), list = current.root.querySelector('#list-screen');
    if (current.identity.token && current.metadata.workspaceId) { pair.hidden = true; list.hidden = false; mountAccountEntry(); }
    else if (current.identity.token) reconcile(true).catch(error => report(message(error)));
  }
  function openRelayLogin() {
    const address = current?.metadata.relayOrigin;
    if (!address) throw Error('缺少中继源地址，请在电脑重新配对');
    const origin = new URL(address);
    const loopback = ['localhost', '127.0.0.1', '[::1]'].includes(origin.hostname);
    if (origin.protocol !== 'https:' && !(origin.protocol === 'http:' && loopback)) {
      throw Error('中继源地址无效，请在电脑重新配对');
    }
    location.assign(origin.origin + '/phone/');
  }
  function showLogin(id = null, activateOnLogin = false) {
    if (current?.identity.direct) { openRelayLogin(); return; }
    const root = current?.root || document.getElementById('app');
    panelReturnFocus = null;
    if (loginActive && pendingLogin === id && !root.querySelector('#pair-screen').hidden) {
      pendingLoginActivation ||= activateOnLogin; panel?.close(); return;
    }
    panel?.close(); pendingLogin = id; pendingLoginActivation = activateOnLogin; loginActive = true;
    clearTimeout(retryTimer); retryTimer = 0;
    root.querySelectorAll('.screen').forEach(screen => { screen.hidden = screen.id !== 'pair-screen'; });
    mountAccountEntry();
    startAccountGate(key => root.querySelector('#' + CSS.escape(key)));
    const row = snapshot?.accounts.find(a => a.id === id);
    root.querySelector('#account-login-email').value = row?.email || '';
    root.querySelector('#account-login-pass').value = '';
    let cancel = root.querySelector('[data-account-cancel]');
    if (!cancel) { cancel = document.createElement('button'); cancel.dataset.accountCancel = ''; cancel.className = 'account-link'; cancel.textContent = '返回当前账号'; root.querySelector('#pair-screen').append(cancel); }
    cancel.onclick = cancelLogin; cancel.hidden = !active();
  }
  function setupPanel() {
    accountEntry = document.createElement('button'); accountEntry.id = 'mobile-account-entry';
    accountEntry.dataset.initial = 'L'; accountEntry.setAttribute('aria-label', '账号菜单');
    accountEntry.innerHTML = '<span class="sr-only">Linger 账号</span>';
    accountEntry.type = 'button'; accountEntry.setAttribute('aria-haspopup', 'dialog');
    accountEntry.setAttribute('aria-controls', 'mobile-account-panel'); accountEntry.setAttribute('aria-expanded', 'false');
    accountEntry.onclick = () => {
      const tools = document.getElementById('list-tools');
      if (tools) tools.open = false;
      openPanel('menu');
    };
    mountAccountEntry();
    panel = document.createElement('dialog'); panel.id = 'mobile-account-panel';
    panel.setAttribute('aria-labelledby', 'mobile-account-title');
    panel.innerHTML = `
      <div class="account-sheet-handle" aria-hidden="true"></div>
      <header class="account-sheet-header">
        <button id="account-menu-back" type="button" aria-label="返回账号菜单" hidden>
          <svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" stroke-width="1.8" aria-hidden="true"><path d="m14 6-6 6 6 6"/></svg>
        </button>
        <h2 id="mobile-account-title" tabindex="-1">账号</h2>
      </header>
      <div class="account-sheet-body">
        <div data-account-page="menu">
          <div class="account-menu-identity">
            <strong data-account-name>Linger 账号</strong>
            <span data-account-email hidden></span>
          </div>
          <nav class="account-menu-links" aria-label="账号菜单">
            <button id="theme-btn" type="button" data-account-open="appearance" aria-controls="theme-sheet">
              <svg class="theme-icon-moon" viewBox="0 0 24 24" width="20" height="20" aria-hidden="true"><path d="M15.5 3.5a8 8 0 1 0 5 12.4A7 7 0 0 1 15.5 3.5Z" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linejoin="round"/></svg>
              <svg class="theme-icon-sun" viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" stroke-width="1.7" aria-hidden="true" hidden><circle cx="12" cy="12" r="4"/><path d="M12 3v2m0 14v2M3 12h2m14 0h2M5.6 5.6 7 7m10 10 1.4 1.4M5.6 18.4 7 17M18.4 5.6 17 7"/></svg>
              <span>外观</span>
            </button>
            <button id="client-accounts-btn" type="button" data-account-open="clientAccounts" aria-controls="client-accounts-page">
              <svg width="20" height="20" aria-hidden="true"><use href="#client-icon-openai"/></svg>
              <span>客户端账号</span>
            </button>
            <button id="alerts-btn" class="bell-btn" type="button" data-account-open="alerts" aria-controls="alerts-sheet">
              <svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true"><path d="M12 3a5 5 0 0 0-5 5v3.6c0 .6-.2 1.2-.6 1.7L5 15.5c-.4.6 0 1.5.8 1.5h12.4c.8 0 1.2-.9.8-1.5l-1.4-2.2a3 3 0 0 1-.6-1.7V8a5 5 0 0 0-5-5Zm0 18a2.5 2.5 0 0 0 2.4-2h-4.8a2.5 2.5 0 0 0 2.4 2Z" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linejoin="round"/></svg>
              <span>提醒设置</span>
            </button>
            <button id="account-switch-btn" type="button" data-account-open="accounts" aria-controls="account-switch-page">
              <svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" stroke-width="1.7" aria-hidden="true"><path d="M4 8h16m-4-4 4 4-4 4M20 16H4m4-4-4 4 4 4"/></svg>
              <span>切换账号</span>
            </button>
          </nav>
        </div>
        <div id="account-switch-page" data-account-page="accounts" hidden>
          <p id="mobile-account-description">切换后查看对应电脑的会话，仅接收该账号通知。</p>
          <div data-account-rows></div>
          <div class="account-panel-actions">
            <button type="button" data-add class="account-add">${accountIcon('plus')}<span>添加账号</span></button>
            <button type="button" data-recover hidden>核验账号状态</button>
            <button type="button" data-temporary hidden>临时只读登录（本次不记住）</button>
          </div>
        </div>
        <section id="client-accounts-page" class="linger-client-accounts-page" data-account-page="clientAccounts" hidden></section>
        <p data-account-error role="alert"></p>
      </div>`;
    document.body.append(panel);
    panelError = panel.querySelector('[data-account-error]');
    mountSettings(document.getElementById('app'));
    panel.querySelector('#account-menu-back').onclick = () => showPanelPage('menu');
    panel.querySelectorAll('[data-account-open]').forEach(button => {
      button.onclick = () => showPanelPage(button.dataset.accountOpen);
    });
    panel.addEventListener('click', event => {
      if (panelPage !== 'appearance') return;
      const choice = event.target.closest('button[data-theme-pref], button[data-palette-choice]');
      if (!choice) return;
      if (choice.dataset.themePref) lingerMobileApplyTheme(choice.dataset.themePref);
      else {
        window.lingerMobileAppearance.selectPalette(choice.dataset.paletteChoice);
        lingerMobileSyncAppearanceControls();
      }
    });
    panel.querySelector('[data-add]').onclick = () => showLogin();
    panel.querySelector('[data-temporary]').onclick = async () => {
      store = new VolatileAccountStore();
      panel.querySelector('[data-temporary]').hidden = true;
      panel.querySelector('[data-add]').disabled = false;
      await refresh(); await rebuild(); panel.close();
    };
    panel.querySelector('[data-recover]').onclick = () => recoverRemote().catch(error => report(message(error)));
    bindAccountDrawer();
    panel.addEventListener('close', () => {
      if (panel.open) return;
      stopAccountRefresh();
      stopClientAccounts();
      accountEntry.setAttribute('aria-expanded', 'false');
      if (!document.getElementById('pair-screen')?.hidden && !panelReturnFocus) return;
      const target = panelReturnFocus?.isConnected && panelReturnFocus.tabIndex >= 0 && panelReturnFocus.getClientRects().length ? panelReturnFocus : accountEntry;
      if (target?.getClientRects().length) target.focus({ preventScroll: true });
    });
  }
  function accountIcon(name) {
    const paths = { plus: '<path d="M12 5v14M5 12h14"/>',
      more: '<circle cx="5" cy="12" r="1"/><circle cx="12" cy="12" r="1"/><circle cx="19" cy="12" r="1"/>',
      check: '<path d="m5 12 4 4L19 6"/>' };
    return '<svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">' + paths[name] + '</svg>';
  }
  function mountAccountEntry() {
    const pair = document.getElementById('pair-screen');
    if (pair && !pair.hidden) { if (!pair.contains(accountEntry)) pair.prepend(accountEntry); return; }
    const brand = document.querySelector('#list-topbar .brand');
    if (brand && !brand.contains(accountEntry)) brand.replaceChildren(accountEntry);
    if (!document.contains(accountEntry)) document.getElementById('app')?.append(accountEntry);
  }
  // The dialog survives rebuilds. Settings controls belong to the cloned app
  // instance so listeners and async results cannot land on the next account.
  function mountSettings(root) {
    const body = panel.querySelector('.account-sheet-body');
    const theme = root.querySelector('#theme-sheet');
    const alerts = root.querySelector('#alerts-sheet');
    const previousSettings = body.querySelectorAll('#theme-sheet, #alerts-sheet');
    const hadFocus = [...previousSettings].some(view => view.contains(document.activeElement));
    previousSettings.forEach(view => view.remove());
    body.insertBefore(theme, panelError);
    body.insertBefore(alerts, panelError);
    theme.hidden = panelPage !== 'appearance';
    alerts.hidden = panelPage !== 'alerts';
    lingerMobileSyncAppearanceControls();
    const trigger = panel.querySelector('#alerts-btn');
    trigger.classList.remove('is-on', 'is-dnd');
    if (hadFocus && panel.open) panel.querySelector('#account-menu-back').focus({ preventScroll: true });
    return { view: alerts, trigger };
  }
  let disposeClientAccounts;
  function stopClientAccounts() {
    disposeClientAccounts?.();
    disposeClientAccounts = null;
  }
  function syncClientAccounts() {
    const visible = panelPage === 'clientAccounts';
    panel.classList.toggle('is-client-accounts', visible);
    if (!visible || !panel.open) {
      stopClientAccounts();
      return;
    }
    if (disposeClientAccounts) return;
    const page = panel.querySelector('#client-accounts-page');
    const context = current;
    if (!context?.metadata.workspaceId || context.stopped || context.frozen) {
      page.textContent = '请先连接配对电脑。';
      return;
    }
    page.replaceChildren();
    const controller = new AbortController();
    const dispose = window.lingerClientAccounts?.mountManagement(page, request =>
      context.api('/api/client-accounts', request, { signal: controller.signal, background: request.action === 'readCurrentQuota' }));
    disposeClientAccounts = () => {
      context.life.signal.removeEventListener('abort', stopClientAccounts);
      controller.abort();
      dispose?.();
    };
    context.life.signal.addEventListener('abort', stopClientAccounts, { once: true });
  }
  function showPanelPage(page, focus = true) {
    const previous = panelPage;
    panelPage = page;
    panel.querySelector('#mobile-account-title').textContent = panelTitles[page];
    panel.querySelectorAll('[data-account-page]').forEach(view => { view.hidden = view.dataset.accountPage !== page; });
    const back = panel.querySelector('#account-menu-back');
    back.hidden = page === 'menu';
    panel.querySelector('.account-sheet-body').scrollTop = 0;
    syncClientAccounts();
    if (page === 'appearance') lingerMobileSyncAppearanceControls();
    if (page === 'alerts') current?.renderAlerts?.();
    if (page === 'accounts') {
      if (panel.open && previous !== page) refreshAccountSummaries();
    } else if (previous === 'accounts') {
      stopAccountRefresh();
    }
    if (focus) {
      const button = page === 'menu'
        ? panel.querySelector('[data-account-open="' + previous + '"]') || panel.querySelector('#theme-btn')
        : back;
      button.focus({ preventScroll: true });
    }
  }
  async function openPanel(page = 'accounts') {
    if (!panel.open) {
      panel.classList.remove('is-gestured');
      panelReturnFocus = page === 'menu' ? accountEntry : document.activeElement;
      showPanelPage(page, false);
      panel.showModal();
      syncClientAccounts();
      accountEntry.setAttribute('aria-expanded', 'true');
      panel.querySelector(page === 'menu' ? '#mobile-account-title' : '#account-menu-back').focus({ preventScroll: true });
    } else if (panelPage !== page && !operationBusy) {
      showPanelPage(page);
    }
    report('');
    try { await refresh(); refreshAccountSummaries(); }
    catch (error) { report(message(error)); }
  }
  function accountListOpen() {
    return panel?.open && panelPage === 'accounts';
  }
  function stopAccountRefresh(keepPresence = false) {
    clearTimeout(accountRefreshTimer);
    accountRefresh?.controller.abort();
    accountRefresh = null;
    for (const summary of accountSummaries.values()) {
      if (summary.state === 'loading') summary.state = 'unavailable';
      if (!keepPresence || summary.presence === 'checking') delete summary.presence;
    }
  }
  function scheduleAccountRefresh() {
    clearTimeout(accountRefreshTimer);
    if (accountListOpen() && navigator.onLine !== false && !nativeDocument.hidden && !operationBusy && !loginActive) {
      accountRefreshTimer = setTimeout(refreshAccountSummaries, 15000);
    }
  }
  function accountSummary(account) {
    const summary = accountSummaries.get(account.id);
    return summary && summary.token === account.token && summary.userId === account.userId
      && summary.deviceId === (account.selectedDeviceId || '') ? summary : null;
  }
  function currentAccountContext(account) {
    return snapshot?.meta.mode === 'account' && account.id === snapshot.meta.activeAccountId
      && current?.account?.id === account.id && current.identity.token === account.token
      && current.revision === snapshot.meta.revision && !current.stopped && !current.frozen ? current : null;
  }
  function presenceDevice(account) {
    return account.selectedDeviceId || currentAccountContext(account)?.identity.deviceId || '';
  }
  function renderAccountPresence(node, account, summary) {
    const presence = account.status !== 'reauth_required' && summary?.presenceDevice === presenceDevice(account)
      ? summary.presence || 'unknown' : 'unknown';
    if (node.dataset.presence === presence) return;
    node.dataset.presence = presence;
    node.textContent = presenceLabels[presence];
  }
  function liveUnreadCount(account) {
    return currentAccountContext(account)?.hooks?.unreadCount?.() ?? null;
  }
  function renderAccountUnread(node, account, sync) {
    const live = liveUnreadCount(account), cached = snapshot.unread?.get(account.id);
    const count = live ?? cached?.count;
    const fresh = live != null || navigator.onLine !== false && account.status !== 'reauth_required'
      && sync?.state === 'fresh' && sync.updatedAt === cached?.updatedAt;
    const loading = live == null && sync?.state === 'loading';
    node.setAttribute('aria-busy', String(loading));
    node.classList.toggle('has-unread', Number.isSafeInteger(count) && count > 0);
    if (Number.isSafeInteger(count) && count >= 0) {
      node.textContent = (fresh ? '' : '上次 ') + (count > 99 ? '99+' : count) + ' 未读';
      node.title = (fresh ? '当前' : '上次同步') + '有 ' + count + ' 个未读会话'
        + (loading ? '，正在同步' : sync?.error ? '；' + sync.error : '');
    } else {
      node.textContent = account.status === 'reauth_required' ? '需重新登录' : loading ? '同步中…' : '未同步';
      node.title = sync?.error || (loading ? '正在同步未读数量' : '未读数量尚未同步');
    }
  }
  function renderAccountSummaries() {
    // Keep row buttons and open management menus intact during network reads.
    for (const row of panel.querySelectorAll('[data-account-row]')) {
      const account = snapshot?.accounts.find(account => account.id === row.dataset.accountRow);
      if (!account) continue;
      const summary = accountSummary(account);
      renderAccountPresence(row.querySelector('.account-presence'), account, summary);
      renderAccountUnread(row.querySelector('.account-unread'), account, summary);
    }
  }
  async function refreshUnreadCache(accountId) {
    const sourceStore = store, revision = snapshot?.meta.revision;
    const [row, meta] = await Promise.all([sourceStore.get('meta', 'unread:' + accountId), sourceStore.meta()]);
    if (sourceStore !== store || revision !== snapshot?.meta.revision) return;
    if (meta.revision !== revision) { await reconcile(); return; }
    if (!row || row.accountId !== accountId || !Number.isSafeInteger(row.count) || row.count < 0) return;
    const previous = snapshot.unread.get(accountId);
    if ((row.updatedAt || 0) >= (previous?.updatedAt || 0)) snapshot.unread.set(accountId, row);
    if (current?.account?.id === accountId && !current.stopped && !current.frozen) current.hooks?.syncUnread?.();
    renderAccountSummaries();
  }
  async function refreshAccountSummaries() {
    if (!accountListOpen()) return;
    const online = navigator.onLine !== false;
    stopAccountRefresh(online);
    if (!online) { renderAccountSummaries(); return; }
    if (nativeDocument.hidden || operationBusy || loginActive || !snapshot) return;
    const run = { controller: new AbortController(), sourceStore: store, revision: snapshot.meta.revision, startedAt: Date.now() };
    accountRefresh = run;
    const valid = () => accountRefresh === run && accountListOpen() && store === run.sourceStore
      && snapshot?.meta.revision === run.revision && !operationBusy;
    const accounts = snapshot.accounts.filter(account => account.token && account.userId && account.status !== 'reauth_required');
    for (const account of accounts) {
      const previous = accountSummary(account), device = presenceDevice(account);
      accountSummaries.set(account.id, {
        token: account.token, userId: account.userId, deviceId: account.selectedDeviceId || '',
        state: liveUnreadCount(account) == null ? 'loading' : 'unavailable',
        presenceDevice: device, presence: (previous?.presenceDevice === device && previous.presence) || 'checking',
      });
    }
    renderAccountSummaries();
    const timer = setTimeout(() => run.controller.abort(), 15000);
    scheduleAccountRefresh();
    try {
      const presenceReads = accounts.map(async account => {
        const summary = accountSummaries.get(account.id);
        const presence = await readAccountPresence(account, summary.presenceDevice, run.controller.signal);
        if (!valid() || summary.presenceDevice !== presenceDevice(account)) return;
        summary.presence = presence;
        renderAccountSummaries();
      });
      const unreadReads = accounts.filter(account => liveUnreadCount(account) == null).map(async account => {
        const sync = accountSummaries.get(account.id);
        try {
          const identity = { direct: false, token: account.token, deviceId: account.selectedDeviceId || '' };
          const metadata = await connection(identity, run.controller.signal);
          if (metadata.userId !== account.userId) throw Error('账号身份不匹配，请重新登录');
          const pair = await run.sourceStore.get('meta', 'e2ee:' + metadata.workspaceId);
          let read = nativeFetch;
          if (pair?.secret) read = (await window.LingerSecure.create(pair.secret, metadata, identity, nativeFetch)).fetch;
          else if (metadata.e2ee?.required) throw Error('此电脑需要重新扫码配对');
          const response = await read(authPath('/api/state', identity, metadata), { cache: 'no-store', signal: run.controller.signal });
          if (!response.ok) throw Error([401, 403].includes(response.status) ? '请重新登录此账号' : '未读数量同步失败');
          const state = await response.json(), statuses = state?.waitSnapshot?.sessionRuntimeStatuses;
          if (!Array.isArray(state?.sessions) || !statuses || typeof statuses !== 'object' || Array.isArray(statuses)) throw Error('未读状态暂不可用');
          const scope = scopeFor(account, metadata);
          const seen = lingerMobileParseSeenTurns(storage.getItem('linger.partition.' + scope + '.linger.mobile.seenTurns.v1'));
          const row = { id: 'unread:' + account.id, accountId: account.id, scope, deviceId: identity.deviceId,
            count: lingerMobileFrameUnreadIds(state, seen).length, updatedAt: run.startedAt };
          if (!valid() || run.controller.signal.aborted) return;
          let saved = false, cacheFailed = false;
          try { saved = await run.sourceStore.cacheUnread(account, row, run.revision); }
          catch { cacheFailed = true; }
          if (!valid()) return;
          if (!saved && !cacheFailed || (snapshot.unread.get(account.id)?.updatedAt || 0) > row.updatedAt) {
            sync.state = 'unavailable'; renderAccountSummaries(); return;
          }
          snapshot.unread.set(account.id, row);
          Object.assign(sync, { state: 'fresh', updatedAt: row.updatedAt, error: cacheFailed ? '当前数量已更新，但未能保存到本机' : '' });
          renderAccountSummaries();
          if (saved) post({ type: 'unread', accountId: account.id });
        } catch (error) {
          if (!valid()) return;
          const reason = message(error) === 'credential_check_required' ? '请重新登录此账号' : message(error).replace(/^[a-z_]+:\s*/, '');
          Object.assign(sync, { state: 'unavailable', error: run.controller.signal.aborted ? '同步超时，稍后重试' : reason });
          renderAccountSummaries();
        }
      });
      await Promise.allSettled([...presenceReads, ...unreadReads]);
    } finally {
      clearTimeout(timer);
      if (accountRefresh === run) accountRefresh = null;
    }
  }
  function bindAccountDrawer() {
    const body = panel.querySelector('.account-sheet-body'), head = panel.querySelector('.account-sheet-header');
    const motionPreference = matchMedia('(prefers-reduced-motion: reduce)');
    let drag = null, closing = false, motion = null;
    function clearMotion() {
      const previous = motion;
      motion = null;
      previous?.cancel();
    }
    function clearDrag() {
      drag = null;
      panel.classList.remove('is-dragging');
      panel.style.removeProperty('transform');
    }
    function finishSlide() {
      clearMotion();
      if (closing && panel.open) panel.close();
      closing = false;
    }
    function slide(close) {
      const from = getComputedStyle(panel).transform;
      panel.classList.add('is-gestured');
      clearDrag();
      clearMotion();
      closing = close;
      if (lingerMobileMotionReduced()) { finishSlide(); return; }
      const animation = panel.animate([{ transform: from }, { transform: close ? 'translateY(100%)' : 'translateY(0)' }], {
        duration: 180, easing: 'cubic-bezier(.22, 1, .36, 1)', fill: 'forwards',
      });
      motion = animation;
      animation.finished.then(() => { if (motion === animation) finishSlide(); }, () => {});
    }
    function dismiss() {
      if (closing || !panel.open) return;
      if (!operationBusy) slide(true);
    }
    const start = (x, y, target) => {
      if (operationBusy || closing || !panel.open || target.closest('button,input,textarea,a,select') || (!head.contains(target) && body.scrollTop > 0)) return;
      drag = { x, y, offset: 0, active: false };
    };
    const move = (x, y, event) => {
      if (!drag) return;
      const dy = y - drag.y, dx = Math.abs(x - drag.x);
      if (!drag.active) {
        if (dy < -8 || dx > Math.max(8, dy)) { drag = null; return; }
        if (dy < 8) return;
        if (!event.cancelable) { drag = null; return; }
        const transform = getComputedStyle(panel).transform;
        drag.startOffset = transform === 'none' ? 0 : new DOMMatrixReadOnly(transform).m42;
        drag.height = panel.offsetHeight;
        drag.active = true;
        panel.classList.add('is-dragging', 'is-gestured');
        clearMotion();
      }
      if (event.cancelable) event.preventDefault();
      drag.offset = Math.max(0, dy + drag.startOffset);
      panel.style.transform = 'translateY(' + drag.offset + 'px)';
    };
    const finish = cancelled => {
      if (!drag) return;
      if (!drag.active) { drag = null; return; }
      slide(!cancelled && !operationBusy && drag.offset >= Math.min(100, drag.height * .25));
    };
    panel.addEventListener('touchstart', event => {
      if (event.touches.length !== 1) { finish(true); return; }
      const touch = event.touches[0]; start(touch.clientX, touch.clientY, event.target);
    }, { passive: true });
    panel.addEventListener('touchmove', event => {
      if (event.touches.length !== 1) { finish(true); return; }
      const touch = event.touches[0]; move(touch.clientX, touch.clientY, event);
    }, { passive: false });
    panel.addEventListener('touchend', () => finish(false));
    panel.addEventListener('touchcancel', () => finish(true));
    head.addEventListener('pointerdown', event => {
      if (event.pointerType !== 'mouse' || event.button !== 0) return;
      start(event.clientX, event.clientY, event.target); if (drag) head.setPointerCapture(event.pointerId);
    });
    head.addEventListener('pointermove', event => { if (event.pointerType === 'mouse') move(event.clientX, event.clientY, event); });
    head.addEventListener('pointerup', event => { if (event.pointerType === 'mouse') finish(false); });
    head.addEventListener('pointercancel', () => finish(true));
    panel.addEventListener('cancel', event => {
      event.preventDefault();
      if (operationBusy || closing) return;
      if (panelPage === 'menu') dismiss();
      else showPanelPage('menu');
    });
    panel.addEventListener('click', event => {
      if (!closing) return;
      event.preventDefault();
      event.stopImmediatePropagation();
    }, true);
    panel.addEventListener('click', event => {
      if (event.target !== panel) return;
      const rect = panel.getBoundingClientRect();
      if (event.clientY < rect.top || event.clientX < rect.left || event.clientX > rect.right) dismiss();
    });
    panel.addEventListener('close', () => {
      if (panel.open) return;
      clearDrag();
      finishSlide();
      panel.classList.remove('is-gestured');
    });
    motionPreference.addEventListener('change', () => {
      if (motionPreference.matches && motion) finishSlide();
    });
  }
  function render() {
    if (!panel || !snapshot) return;
    mountAccountEntry();
    const entry = accountEntry, selected = active();
    const identity = selected?.email || (snapshot.meta.mode === 'direct' ? '直连 · 账号' : 'Linger 账号');
    const entryLabel = identity + (!store.durable ? ' · 临时只读' : '');
    entry.replaceChildren(); const entryText = document.createElement('span'); entryText.className = 'sr-only'; entryText.textContent = entryLabel; entry.append(entryText);
    entry.dataset.initial = (selected?.label || selected?.email || 'L').slice(0, 1).toUpperCase();
    entry.setAttribute('aria-label', '账号菜单，' + entryLabel); entry.title = entryLabel;
    const menuName = panel.querySelector('[data-account-name]');
    const menuEmail = panel.querySelector('[data-account-email]');
    menuName.textContent = selected?.label || entryLabel;
    menuEmail.textContent = selected?.label ? entryLabel : '';
    menuEmail.hidden = !selected?.label;
    panel.querySelector('#account-menu-back').disabled = operationBusy;
    panel.setAttribute('aria-busy', String(operationBusy));
    const rows = panel.querySelector('[data-account-rows]'); rows.replaceChildren();
    const ordered = [...snapshot.accounts].sort((a, b) => Number(b.id === snapshot.meta.activeAccountId) - Number(a.id === snapshot.meta.activeAccountId) || b.lastUsedAt - a.lastUsedAt);
    for (const row of ordered) {
      const isCurrent = row.id === snapshot.meta.activeAccountId && snapshot.meta.mode === 'account';
      const line = document.createElement('div'); line.className = 'account-panel-row'; line.dataset.accountRow = row.id; line.classList.toggle('is-current', isCurrent);
      const pick = document.createElement('button'); pick.type = 'button'; pick.className = 'account-select';
      pick.setAttribute('aria-label', (isCurrent ? '当前账号，' : row.status === 'reauth_required' ? '重新登录，' : '切换到，') + row.email);
      if (isCurrent) pick.setAttribute('aria-current', 'true');
      const avatar = document.createElement('span'); avatar.className = 'account-avatar'; avatar.setAttribute('aria-hidden', 'true'); avatar.textContent = (row.label || row.email).slice(0, 1).toUpperCase();
      const info = document.createElement('div'), email = document.createElement('strong'), status = document.createElement('small');
      info.className = 'account-row-copy'; email.textContent = row.label || row.email;
      status.textContent = pendingAccountId === row.id ? '正在切换…' : row.status === 'reauth_required' ? '登录已失效，轻点重新登录' : isCurrent ? (row.label ? row.email + ' · 当前使用' : '当前使用') : (row.label ? row.email : '轻点切换');
      const rowMeta = document.createElement('div'); rowMeta.className = 'account-row-meta';
      const presence = document.createElement('span'); presence.className = 'account-presence'; presence.id = 'account-presence-' + row.id;
      pick.setAttribute('aria-describedby', presence.id);
      const unread = document.createElement('span'); unread.className = 'account-unread'; unread.dataset.accountUnread = row.id;
      const summaryState = accountSummary(row);
      renderAccountPresence(presence, row, summaryState);
      renderAccountUnread(unread, row, summaryState);
      rowMeta.append(unread, presence); info.append(email, status, rowMeta); pick.append(avatar, info);

      const mark = document.createElement('span'); mark.className = pendingAccountId === row.id ? 'account-switch-spinner' : 'account-check';
      if (isCurrent && pendingAccountId !== row.id) mark.innerHTML = accountIcon('check'); pick.append(mark); line.append(pick);
      const manage = document.createElement('details'); manage.className = 'account-manage';
      const summary = document.createElement('summary'); summary.setAttribute('aria-label', '管理账号，' + row.email); summary.innerHTML = accountIcon('more');
      const actions = document.createElement('div'); actions.className = 'account-row-actions'; manage.append(summary, actions); line.append(manage);
      manage.addEventListener('toggle', () => { if (manage.open) for (const peer of rows.querySelectorAll('.account-manage')) if (peer !== manage) peer.open = false; });
      const bindAction = (button, run, switching = false) => { button.disabled = operationBusy || !!snapshot.remote; button.onclick = async () => { report(''); button.disabled = true; if (switching) { pendingAccountId = row.id; render(); } try { await run(); } catch (error) {
        report(message(error));
        if (error.localDraft && current) {
          const retry = document.createElement('button'); retry.textContent = '丢弃本页未保存内容并重试';
          retry.onclick = async () => { current.skipSave = true; try { await run(); } catch (failure) { report(message(failure)); } finally { if (current) current.skipSave = false; await refresh(); } };
          panelError.append(retry);
        }
      } finally { if (switching) pendingAccountId = null; await refresh(); } }; };
      bindAction(pick, () => row.status === 'reauth_required' ? showLogin(row.id, true) : switchAccount(row.id), true);
      if (isCurrent && row.status !== 'reauth_required') pick.disabled = true;
      const action = (text, run) => { const button = document.createElement('button'); button.type = 'button'; button.textContent = text; if (text === '移除') button.className = 'account-destructive'; bindAction(button, run); actions.append(button); };
      action('备注', async () => {
        const value = prompt('本机备注（最多 60 字）', row.label || ''); if (value === null) return;
        const label = value.trim(); if ([...label].length > 60) throw Error('备注最多 60 字');
        await exclusive(() => store.identity(null, (_, accounts) => { const target = accounts.find(a => a.id === row.id); if (!target) throw Error('account_not_found'); target.label = label; }));
        await refresh();
      });
      action('退出', () => forget(row.id, false)); action('移除', () => forget(row.id, true)); rows.append(line);
    }
    panel.querySelector('[data-add]').disabled = operationBusy || !!snapshot.remote;
    const recover = panel.querySelector('[data-recover]'); recover.hidden = !snapshot.remote; recover.disabled = operationBusy;
  }
  function eventFacade(target, ctx, overrides = {}) {
    return new Proxy(target, {
      get(object, key) {
        if (key in overrides) return overrides[key];
        if (key === 'addEventListener') return (type, fn, options) => {
          const opts = typeof options === 'boolean' ? { capture: options } : { ...options };
          object.addEventListener(type, fn, { ...opts, signal: ctx.life.signal });
        };
        const value = Reflect.get(object, key, object); return typeof value === 'function' ? value.bind(object) : value;
      },
      set(object, key, value) { if (!ctx.stopped) Reflect.set(object, key, value, object); return true; },
    });
  }
  async function makeContext(root, identity, metadata, account, revision, identityEpoch, secureChannel = null) {
    const sourceStore = store;
    const ctx = { root, identity, metadata, account, revision, identityEpoch, clientId: deviceId + ':' + tabId, scope: metadata.workspaceId ? scopeFor(account, metadata) : null, stopped: false, frozen: false, life: new AbortController(), hooks: null, objectUrls: new Set(), versions: new Map(), initialDrafts: new Map(), knownDrafts: new Set(), timerIds: new Set(), intervalIds: new Set(), sources: new Set(), auxiliary: new Map() };
    ctx.reportUnread = count => {
      if (ctx !== current || ctx.stopped || ctx.frozen || !account || !ctx.scope || identity.direct
        || ctx.revision !== snapshot?.meta.revision || !Number.isSafeInteger(count) || count < 0 || ctx.lastUnreadCount === count) return;
      ctx.lastUnreadCount = count;
      const row = { id: 'unread:' + account.id, accountId: account.id, scope: ctx.scope, count, updatedAt: Date.now(), deviceId: identity.deviceId || '' };
      snapshot?.unread?.set(account.id, row);
      if (panel.open) renderAccountSummaries();
      sourceStore.cacheUnread(account, row, ctx.revision).then(saved => {
        if (saved) post({ type: 'unread', accountId: account.id });
        else if (ctx.lastUnreadCount === count) ctx.lastUnreadCount = null;
      }).catch(() => { if (ctx.lastUnreadCount === count) ctx.lastUnreadCount = null; });
    };
    const scopedKey = key => devicePreferenceKeys.includes(key) ? key : 'linger.partition.' + ctx.scope + '.' + key;
    ctx.localStorage = { getItem: key => storage.getItem(scopedKey(key)), setItem: (key, value) => storage.setItem(scopedKey(key), value), removeItem: key => storage.removeItem(scopedKey(key)) };
    ctx.document = eventFacade(document, ctx, { getElementById: id => id === 'app' ? root : root.querySelector('#' + CSS.escape(id)), querySelector: selector => root.querySelector(selector), querySelectorAll: selector => root.querySelectorAll(selector), body: root });
    ctx.window = eventFacade(window, ctx, { document: ctx.document, localStorage: ctx.localStorage, visualViewport: window.visualViewport && eventFacade(window.visualViewport, ctx) });
    ctx.setTimeout = (fn, ms, ...args) => { const id = setTimeout(() => { ctx.timerIds.delete(id); if (!ctx.stopped) fn(...args); }, ms); ctx.timerIds.add(id); return id; };
    ctx.setInterval = (fn, ms, ...args) => { const id = setInterval(() => { if (!ctx.stopped) fn(...args); }, ms); ctx.intervalIds.add(id); return id; };
    ctx.requestAnimationFrame = fn => requestAnimationFrame(at => { if (!ctx.stopped) fn(at); });
    const Source = secureChannel?.Source || EventSource;
    ctx.EventSource = class extends Source { constructor(url) { const target=new URL(url,location.origin);if(target.origin!==location.origin)throw Error('cross_origin_auth_refused');if(identity.deviceId)target.searchParams.set('device',identity.deviceId);super(target.pathname+target.search); ctx.sources.add(this); } };

    ctx.flush = async () => {
      if (!ctx.scope || !ctx.hooks || ctx.skipSave) return;
      const drafts = await ctx.hooks.drafts();
      for (const id of ctx.knownDrafts) if (!drafts.has(id)) drafts.set(id, { text: '', images: [] });
      // Each flush owns its snapshot. An older completion cannot retire a draft
      // that a newer flush is still saving. Failed saves keep their IDs for retry.
      const known = new Set(drafts.keys());
      ctx.knownDrafts = known;
      let result;
      try { result = await store.saveDrafts(ctx.scope, [...drafts], ctx.versions, tabId); }
      catch (error) {
        if (error.name !== 'QuotaExceededError') { error.localDraft = true; throw error; }
        await store.gc(ctx.scope);
        try { result = await store.saveDrafts(ctx.scope, [...drafts], ctx.versions, tabId); }
        catch (failure) { failure.localDraft = true; throw failure; }
      }
      for (const id of result.cleared || []) known.delete(id);
      if (result.conflicts.length) report('草稿存在冲突，已在本机保留副本');
    };
    let saveTimer;
    ctx.scheduleSave = () => { if (ctx.frozen || ctx.stopped) return; clearTimeout(saveTimer); saveTimer = ctx.setTimeout(() => ctx.flush().catch(error => report('草稿未保存：' + message(error))), 250); };
    ctx.prepareSubmission = async (body, sourceDraftId, composerSnapshot) => {
      if (ctx.stopped || ctx.frozen) throw Error('account_transition');
      await ctx.flush();
      if (ctx.stopped || ctx.frozen) throw Error('account_transition');
      return store.prepareSubmission(ctx.scope, body, tabId, ctx.versions, sourceDraftId, composerSnapshot);
    };
    ctx.pendingReplyReceipts = async () => !ctx.scope ? [] : (await store.partition('submissions',ctx.scope))
      .filter(row => !row.noticeDismissed && (['prepared','unknown','queued'].includes(row.state) || row.recoverUntil && (row.state === 'rejected' || row.state === 'accepted' && !row.historyMatched))
        && typeof row.sessionId==='string' && typeof row.requestId==='string' && !row.sessionId.startsWith('__'));
    ctx.replyRecord = requestId => store.get('submissions', recordKey(ctx.scope, requestId));
    ctx.confirmReplyEcho = async (id, session) => {
      if (await store.confirmReplyEcho(ctx.scope, id, session)) await store.gc(ctx.scope);
    };
    ctx.claimReplyRetry = (id, session) => ctx.stopped || ctx.frozen ? false : store.claimReplyRetry(ctx.scope, id, session);
    ctx.failReply = async (id, session, reason, restore) => {
      if (ctx.stopped || ctx.frozen) return {};
      const saved = await store.failReply(ctx.scope, id, session, reason, restore);
      if (saved.revision) ctx.versions.set(session, saved.revision);
      return saved;
    };
    ctx.submissionDraft = async (requestId,sessionId, forDisplay = false) => {
      if(ctx.stopped||ctx.frozen||!ctx.scope)throw Error('account_context_stopped');
      const row=await store.get('submissions',recordKey(ctx.scope,requestId));
      if(!row||row.sessionId!==sessionId)throw Error('原投递的完整内容不可用，请查看原会话，不能用摘要重发');
      if(row.state === 'cancelled' || ['accepted','queued'].includes(row.state) && !forDisplay)throw Error('原投递状态已变化');
      if(typeof row.text!=='string'||!row.text.trim()&&!row.attachmentIds?.length)throw Error('原投递的完整内容不可用，不能用摘要重发');
      const images=await store.images(ctx.scope,row.attachmentIds,ctx.objectUrls);
      if(ctx.stopped||ctx.frozen)throw Error('account_context_stopped');
      return { text: row.text, images, review: row.review, instruction: row.instruction };
    };
    ctx.retireSubmission = async requestId => {
      if(ctx.stopped||ctx.frozen)throw Error('account_context_stopped');
      await store.submissionResult(ctx.scope,requestId,'cancelled');
    };
    ctx.replyReceiptState = async (requestId, sessionId) => {
      const row = await store.get('submissions', recordKey(ctx.scope, requestId));
      return row?.sessionId === sessionId ? (row.noticeDismissed ? 'dismissed' : row.state) : null;
    };
    ctx.dismissReplyReceipt = async (requestId, sessionId) => {
      if(ctx.stopped||ctx.frozen)throw Error('account_context_stopped');
      // A local display decision is not a server ACK. Keep the original intent.
      await store.dismissSubmissionNotice(ctx.scope, requestId, sessionId);
    };
    ctx.fetch = async (input, options = {}) => {
      const url = new URL(input, location.origin), isApi = url.pathname.startsWith('/api/');
      if(isApi&&!identity.direct&&identity.deviceId)url.searchParams.set('device',identity.deviceId);
      if (ctx.stopped || ctx.frozen && isApi && !options.accountMaintenance) throw Error('account_context_stopped');
      if (!store.durable && isApi && options.method === 'POST' && !['/api/view', '/api/visibility', '/api/mirror/get', '/api/mirror/subscribe', '/api/mirror/unsubscribe'].includes(url.pathname)) throw Error('临时会话仅可查看，恢复本地存储后再操作');
      if (isApi && ctx.scope) {
        url.searchParams.set('workspaceId', metadata.workspaceId); url.searchParams.set('generation', metadata.generation);
      }
      const controller = new AbortController();
      const abort = () => controller.abort();
      ctx.life.signal.addEventListener('abort', abort, { once: true }); options.signal?.addEventListener('abort', abort, { once: true });
      if (options.signal?.aborted) controller.abort();
      let body, requestId, outgoing = options.body;
      // A recovery upload can race the original. Only the status GET may
      // settle the local submission after a recovery upload.
      const replyRetry = url.pathname === '/api/reply' && url.searchParams.get('retryOriginal') === '1';
      if (isApi && /\/api\/(reply|compose)$/.test(url.pathname) && options.method === 'POST' && !replyRetry) {
        body = JSON.parse(options.body || '{}'); requestId = body.requestId;
        if (!requestId) { requestId = await ctx.prepareSubmission(body); body.requestId = requestId; outgoing = JSON.stringify(body); }
        await store.submissionResult(ctx.scope, requestId, 'unknown');
      }
      const outboxRetry=isApi&&url.pathname==='/api/outbox/retry'&&options.method==='POST';
      if(outboxRetry)body=JSON.parse(options.body||'{}');
      try {
        const begin = async () => {
          if (isApi && !options.accountMaintenance) {
            const authoritative = await store.meta();
            if (ctx.stopped || ctx.frozen || authoritative.revision !== ctx.revision) {
              ctx.frozen = true; ctx.root.inert = true;
              setTimeout(() => reconcile().catch(error => report(message(error))), 0);
              throw Error('account_context_stopped');
            }
          }
          // Release the shared lock once HTTP starts, so a delayed reply does
          // not block switching. Its outcome stays in the original partition.
          return { response: (isApi && secureChannel ? secureChannel.fetch : nativeFetch)(url.pathname + url.search, { ...options, body: outgoing, signal: controller.signal }) };
        };
        const started = isApi && !options.accountMaintenance && navigator.locks?.request
          ? await navigator.locks.request('linger-account-operation-v1', { mode: 'shared' }, begin)
          : await begin();
        const response = await started.response;
        let result = null;
        if (isApi && response.ok && ['/api/view', '/api/state'].includes(url.pathname)
          && typeof options.onDownloadProgress === 'function' && response.body?.getReader) {
          // History reads wait here before the UI sees the response. Track the
          // real transfer, keeping abort forwarding alive until its body ends.
          // Leave JSON decoding to the caller rather than parsing large images
          // twice; receipt/auth error handling below retains its existing path.
          const reader = response.clone().body.getReader();
          try {
            options.onDownloadProgress();
            while (true) {
              const { done, value } = await reader.read();
              if (done) break;
              if (value.byteLength) options.onDownloadProgress();
            }
          } finally { reader.releaseLock(); }
        } else if (isApi) result = await response.clone().json().catch(() => null);
        // A proxy may throttle before the desktop sees the first upload.
        if (requestId && response.status === 429 && !result) {
          result = { ok: false, deliveryRejected: true, error: '请求过于频繁，请稍后重试（消息内容已保留）' };
        }
        const checkedId = requestId || (url.pathname === '/api/reply-status' && url.searchParams.get('requestId')) || (outboxRetry&&result?.ok&&(result.accepted||result.replacesRequestId)&&body.deliveryId);
        if (checkedId && result && (url.pathname !== '/api/reply-status' || !result.requestId || result.requestId === checkedId)) {
          const transient = url.pathname === '/api/reply' && [408, 429].includes(response.status);
          const definiteFailure = result.deliveryRejected || result.ok === false && !result.deliveryUnknown &&
            (response.ok || requestId && response.status >= 400 && response.status < 500 && response.status !== 404);
          let state = 'unknown';
          if (outboxRetry && result.replacesRequestId || result.deliveryCancelled) state = 'cancelled';
          else if (result.accepted || result.ok && !result.pending && !result.queued && !result.deliveryUnknown) state = 'accepted';
          else if (result.queued) state = 'queued';
          else if (!transient && definiteFailure) state = 'rejected';
          const saved = await store.submissionResult(ctx.scope, checkedId, state, result);
          if (saved?.clearedRevision) ctx.versions.set(saved.sessionId, saved.clearedRevision);
          if (!ctx.stopped && !ctx.frozen) ctx.hooks?.replyReceipt?.(checkedId, saved?.state || state, result);
          if (state === 'accepted') store.gc(ctx.scope).catch(() => {});
        }
        if (ctx.stopped) throw Error('account_context_stopped');
        if (isApi && [401, 403].includes(response.status) && !ctx.authChecking) { ctx.authChecking = true; setTimeout(() => handleAuthFailure(ctx).catch(error => report(message(error))).finally(() => { ctx.authChecking = false; }), 0); }
        if (response.status === 409 && ['workspace_mismatch', 'account_changed'].includes(result?.error)) {
          ctx.frozen = true;
          // Preserve the old partition; never retry it with a new workspace ID.
          report('电脑或账号身份已变化，旧草稿已保留，请重新连接');
          setTimeout(() => reconcile(true).catch(error => report(message(error))), 0);
        }
        return response;
      } catch (error) {
        if (requestId) { await store.submissionResult(ctx.scope, requestId, error.deliveryRejected ? 'rejected' : 'unknown'); error.deliveryUnknown = !error.deliveryRejected; error.requestId = requestId; error.sessionId = body.sessionId; }
        throw error;
      } finally { ctx.life.signal.removeEventListener('abort', abort); options.signal?.removeEventListener('abort', abort); }
    };
    ctx.api = async (path, body, options = {}) => {
      const response = await ctx.fetch(authPath(path, identity, metadata), { ...options, ...(body === undefined ? {} : { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) }) });
      const result = await response.json(); if (!response.ok) throw Error(result.error || 'request_failed'); return result;
    };
    ctx.stop = () => {
      if (ctx.stopped) return;
      ctx.stopped = true; ctx.life.abort(); ctx.sources.forEach(source => { source.onopen = null; source.onerror = null; source.close(); }); ctx.timerIds.forEach(clearTimeout); ctx.intervalIds.forEach(clearInterval); ctx.objectUrls.forEach(URL.revokeObjectURL); ctx.root.inert = true;
      for (const name of ['lingerWorkflows', 'lingerDevTeams', 'lingerAutonomous', 'lingerArtifacts']) window[name]?.resetAccount?.();
      window.lingerPush?.stop?.();
    };
    if (ctx.scope) for (const row of await store.partition('drafts', ctx.scope)) {
      if (row.sessionId.startsWith('__submission__')) continue;
      // Keep every deletion revision for conflict detection when a session is
      // edited again. Only live drafts need to be cleared by a later flush.
      ctx.versions.set(row.sessionId, row.revision);
      if (row.deleted) continue;
      ctx.knownDrafts.add(row.sessionId);
      ctx.initialDrafts.set(row.sessionId, {
        text: row.text, review: row.review, replyOriginId: row.replyOriginId,
        images: await store.images(ctx.scope, row.attachmentIds, ctx.objectUrls),
      });
    }
    if (ctx.scope) {
      const prefix = 'linger.autonomous.pending.' + ctx.scope + '.';
      for (let index = storage.length - 1; index >= 0; index--) {
        const key = storage.key(index); if (!key?.startsWith(prefix)) continue;
        let payload; try { payload = JSON.parse(storage.getItem(key)); } catch { continue; }
        if (!payload?.sessionId) continue;
        await store.put('intents', { id: recordKey(ctx.scope, 'autonomous:' + payload.sessionId), scope: ctx.scope, kind: 'autonomous', payload });
        storage.removeItem(key);
      }
      for (const row of await store.partition('intents', ctx.scope)) if (row.kind === 'autonomous') ctx.auxiliary.set(row.payload.sessionId, row.payload);
    }
    return ctx;
  }
  function gateHasInput(ctx) {
    const gate = ctx.root.querySelector('#pair-screen');
    return !!gate && !gate.hidden && (gate.contains(document.activeElement) && document.activeElement.matches('input, textarea')
      || [...gate.querySelectorAll('input')].some(input => input.value));
  }
  function showPairingError(ctx, error, retry = false, preserveMessage = false) {
    const gate = ctx.root.querySelector('#pair-screen');
    if (!gate) return;
    const hint = gate.querySelector('#account-err');
    if (hint && !preserveMessage) hint.textContent = retry
      ? (ctx.credentialsVerified ? '账号密码已验证。' : '') + message(error).replace(/^[a-z_]+:\s*/, '')
      : message(error);
    let picker = gate.querySelector('[data-choose-device]');
    if (!Array.isArray(error.devices)) { picker?.remove(); return; }
    if (!picker) {
      picker = document.createElement('button');
      picker.type = 'button';
      picker.dataset.chooseDevice = '';
      picker.textContent = '选择执行电脑';
      gate.append(picker);
    }
    picker.onclick = () => {
      if (current === ctx && !ctx.stopped) openDevices(error.devices).catch(failure => report(message(failure)));
    };
  }
  function scheduleConnectionRetry(ctx) {
    clearTimeout(retryTimer); retryTimer = 0;
    if (!ctx || ctx.stopped || !ctx.identity.token || loginActive) return;
    retryTimer = setTimeout(async () => {
      retryTimer = 0;
      if (ctx !== current || ctx.stopped) return;
      try {
        if (operationBusy || panel?.open || loginActive) return;
        // Probe in place. Replacing the app every eight seconds erased a login
        // field mid-keystroke and also invalidated account-row touch targets.
        const metadata = await connection(ctx.identity);
        if (!ctx.identity.direct && metadata.userId !== ctx.account?.userId) throw Error('identity_mismatch: 电脑返回了其他账号的身份');
        if (ctx !== current || ctx.stopped || operationBusy || panel?.open || loginActive || gateHasInput(ctx)) return;
        await reconcile(true);
      } catch (error) {
        if (ctx === current && !ctx.stopped && !operationBusy && !loginActive) {
          showPairingError(ctx, error, true, gateHasInput(ctx));
        }
      } finally { if (ctx === current && !ctx.stopped) scheduleConnectionRetry(ctx); }
    }, 8000);
  }
  async function rebuild() {
    const ticket = ++buildEpoch;
    clearTimeout(retryTimer); await refresh();
    if (ticket !== buildEpoch) return;
    const targetSnapshot = snapshot;
    current?.stop();
    const old = document.getElementById('app'), root = template.cloneNode(true); old.replaceWith(root);
    const alerts = mountSettings(root);
    mountAccountEntry();
    const direct = targetSnapshot.meta.mode === 'direct';
    const account = direct ? null : targetSnapshot.accounts.find(a => a.id === targetSnapshot.meta.activeAccountId);
    const token = direct ? targetSnapshot.meta.directToken : account?.token;
    const preferred = await store.get('meta','e2ee-preferred-device');
    const identity = { direct, token: token || '', deviceId:direct?'':account?.selectedDeviceId||incomingSecureDevice||preferred?.deviceId||'' };
    let metadata = {}, error, secureChannel=null;
    if (token && !direct && account.status === 'reauth_required') error = Error('credential_invalid: 请重新登录此账号');
    if (token && !error) {
      try {
        if (!direct && !account.userId) {
          const me = await inspect(token);
          await store.identity(targetSnapshot.meta.revision, (meta, accounts) => {
            const row = accounts.find(a => a.id === account.id);
            const other = accounts.find(a => a.userId === me.userId && a.id !== account.id);
            if (other) { other.token = token; accounts.splice(accounts.indexOf(row), 1); meta.activeAccountId = other.id; }
            else Object.assign(row, { userId: me.userId, email: me.email, lastValidatedAt: Date.now(), status: 'saved' });
          });
          const legacy = await store.get('meta', 'legacyArchive');
          if (legacy?.ownerAccountId === account.id) await store.put('meta', { ...legacy, ownerUserId: me.userId });
          return rebuild();
        }
        metadata = await connection(identity);
        if (!direct && metadata.userId !== account.userId) throw Error('identity_mismatch: 电脑返回了其他账号的身份');
        if(!direct){
          const pair=await store.get('meta','e2ee:'+metadata.workspaceId);
          if(pair?.secret)secureChannel=await window.LingerSecure.create(pair.secret,metadata,identity,nativeFetch);
          else if(metadata.e2ee?.required)throw Error('此电脑要求端到端加密，请在电脑打开手机配对页并重新扫码');
        }
      }
      catch (failure) {
        error = failure;
        if (!direct && message(failure) === 'credential_check_required') {
          try { await inspect(token); error = Error('电脑端手机同步未启用，请在电脑上检查'); }
          catch (check) {
            error = check;
            if (message(check).startsWith('credential_invalid:')) await store.identity(null, (_, accounts) => { const row = accounts.find(a => a.id === account.id); if (row) row.status = 'reauth_required'; });
          }
        }
      }
    }
    if (ticket !== buildEpoch) return;
    if ((await store.meta()).revision !== targetSnapshot.meta.revision) return rebuild();
    const built = await makeContext(root, identity, metadata, account, targetSnapshot.meta.revision, targetSnapshot.meta.identityEpoch ?? targetSnapshot.meta.revision,secureChannel);
    if (ticket !== buildEpoch) { built.stop(); return; }
    built.accountAlerts = alerts;
    current = built;
    const ownsBuild = () => ticket === buildEpoch && current === built && !built.stopped;
    await store.put('meta', { id: 'connection', revision: targetSnapshot.meta.revision, scope: built.scope, userId: account?.userId || metadata.userId || 'direct', workspaceId: metadata.workspaceId || null });
    if (!ownsBuild()) return;
    window.lingerMobileApi = (...args) => current?.api(...args);
    if (targetSnapshot.remote?.accountId && targetSnapshot.remote.accountId === account?.id && targetSnapshot.remote.result?.token !== token) {
      built.frozen = true;
      error = Error('账号操作结果待核验，请打开账号列表恢复');
    }
    if (!token || error) {
      root.querySelectorAll('.screen').forEach(screen => { screen.hidden = screen.id !== 'pair-screen'; });
      startAccountGate(id => root.querySelector('#' + CSS.escape(id)));
      if (error) {
        showPairingError(built, error);
        if (!message(error).startsWith('desktop_upgrade_required') && !message(error).startsWith('credential_invalid:')) scheduleConnectionRetry(built);
      }
    } else {
      await startApp(built);
      if (!ownsBuild()) return;
    }
    syncClientAccounts();
    render();
    if (accountListOpen()) refreshAccountSummaries();
    setTimeout(() => { if (ownsBuild()) resumeNotification().catch(error => report(message(error))); }, 0);
  }
  function showDraftRecovery(ctx, error) {
    if (document.querySelector('.account-recovery')) return;
    const dialog = document.createElement('dialog'); dialog.className = 'account-drafts account-recovery';
    const title = document.createElement('h2'); title.textContent = '原账号草稿尚未保存';
    const text = document.createElement('p'); text.textContent = (ctx.account?.email || '原工作区') + '：' + message(error) + '。本页已停止远程操作，未保存内容仍保留。'; dialog.append(title, text);
    const action = (label, work) => { const button = document.createElement('button'); button.textContent = label; button.onclick = async () => { try { await work(); } catch (failure) { text.textContent = message(failure); } }; dialog.append(button); };
    action('导出完整草稿', async () => {
      const rows = await ctx.hooks.drafts();
      const blob = new Blob([JSON.stringify({ account: ctx.account?.email, workspaceId: ctx.metadata.workspaceId, drafts: [...rows] }, null, 2)], { type: 'application/json' });
      const url = URL.createObjectURL(blob), link = document.createElement('a'); link.href = url; link.download = 'linger-unsaved-drafts.json'; link.click(); setTimeout(() => URL.revokeObjectURL(url), 1000);
    });
    action('重试保存', async () => { await ctx.flush(); dialog.close(); await rebuild(); });
    action('丢弃未保存内容并跟随当前账号', async () => { dialog.close(); ctx.stop(); await rebuild(); });
    action('保留本页，稍后处理', () => dialog.close());
    dialog.addEventListener('close', () => dialog.remove(), { once: true }); document.body.append(dialog); dialog.showModal();
  }
  async function handleAuthFailure(ctx) {
    if (operationBusy || ctx !== current || ctx.stopped) return;
    if (!ctx.identity.direct) {
      try { await inspect(ctx.identity.token); }
      catch (error) {
        if (!message(error).startsWith('credential_invalid:')) return;
        await store.identity(null, (_, accounts) => { const row = accounts.find(a => a.id === ctx.account.id && a.token === ctx.identity.token); if (row) row.status = 'reauth_required'; });
        await window.lingerPush?.detachAccount?.().catch(() => {});
      }
    }
    await reconcile(true);
  }
  async function reconcile(force = false) {
    if (operationBusy) return;
    const meta = await store.meta();
    if(!force&&loginActive&&current?.scope&&!current.stopped&&!current.frozen&&!current.preparedOperation&&meta.mode==='account'&&meta.activeAccountId===current.account?.id){
      const account=await store.get('accounts',meta.activeAccountId);
      if(account?.token===current.identity.token&&account.userId===current.account.userId&&account.status!=='reauth_required'&&(account.selectedDeviceId||'')===(current.account.selectedDeviceId||'')){
        // Editing an inactive saved account changes the directory revision,
        // but does not change the active transport. Keep an open login form
        // and its in-memory password instead of replacing the app underneath it.
        current.revision=meta.revision;current.identityEpoch=meta.identityEpoch??meta.revision;
        await store.put('meta',{id:'connection',revision:meta.revision,scope:current.scope,userId:account.userId,workspaceId:current.metadata.workspaceId});
        await refresh();return;
      }
    }
    const intent = await store.get('meta', 'switch');
    if (intent && intent.owner !== tabId && Date.now() - intent.at < 30000) return;
    if (current?.preparedOperation && current.revision === meta.revision) {
      // An abandoned initiator cannot keep surviving tabs frozen. Web Locks
      // distinguishes a crashed owner from a merely slow live operation.
      if (navigator.locks?.request) await navigator.locks.request('linger-account-operation-v1', { ifAvailable: true }, async lock => {
        if (!lock) return;
        const latest = await store.meta();
        if (latest.revision === current?.revision) { await store.delete('meta', 'switch'); thaw(current.preparedOperation); }
      });
    }
    if (!force && current?.revision === meta.revision) return;
    if (current && !current.stopped) {
      current.frozen = true; current.root.inert = true;
      try { await current.flush(); } catch (error) { current.root.inert = false; report('原账号草稿未保存，请保留此页面并重试：' + message(error)); showDraftRecovery(current, error); return; }
    }
    await rebuild();
  }
  async function migrate() {
    const meta = await store.meta();
    const hash = new URLSearchParams(location.hash.slice(1)), query = new URLSearchParams(location.search);
    const secureKey=hash.get('e2ee'),secureDevice=hash.get('device');
    if(secureKey&&secureDevice&&/^[a-fA-F0-9]{64}$/.test(secureKey)&&/^[A-Za-z0-9_-]{8,128}$/.test(secureDevice)){
      await store.put('meta',{id:'e2ee:'+secureDevice,secret:secureKey});
      await store.put('meta',{id:'e2ee-preferred-device',deviceId:secureDevice});incomingSecureDevice=secureDevice;
      history.replaceState(null,'',location.pathname);
    }
    const incomingDirect = hash.get('k') || query.get('k');
    const oldDirect = storage.getItem('linger.mobile.token');
    const oldAccount = storage.getItem('linger.mobile.accountSession');
    const incoming = hash.get('s');
    if (meta.migrated && !incomingDirect && !(incoming && query.get('addAccount') === '1')) { history.replaceState(null, '', location.pathname); return; }

    // Import a URL account only once, or after an explicit Add action.
    const directImport = incomingDirect || (!meta.migrated && oldDirect);
    if (meta.migrated && incoming && query.get('addAccount') === '1' && !directImport) incomingLogin = { ok: true, token: incoming };
    if (incomingLogin) await store.put('meta', { id: 'incomingLogin', payload: incomingLogin });
    const candidate = !meta.migrated && !directImport ? incoming || oldAccount : null;
    let me;
    if (candidate) { try { me = await inspect(candidate); } catch (error) { report(message(error)); } }
    const archived = {};
    const shared = new Set(['linger.mobile.token', 'linger.mobile.accountSession', ...devicePreferenceKeys]);
    if (!meta.migrated) for (let index = 0; index < storage.length; index++) {
      const key = storage.key(index);
      if ((key?.startsWith('linger.mobile.') || key?.startsWith('linger.autonomous.pending.')) && !shared.has(key)) archived[key] = storage.getItem(key);
    }
    if (Object.keys(archived).length) await store.put('meta', { id: 'legacyArchive', ownerUserId: me?.userId || null, ownerAccountId: null, items: archived, workspaceUnconfirmed: true });
    await store.identity(null, (next, accounts) => {
      if (candidate && !me && !accounts.some(a => a.token === candidate)) {
        const pending = { id: uid(), userId: null, email: '待验证的原账号', label: '', token: candidate, status: 'saved', lastUsedAt: 0, lastValidatedAt: null };
        accounts.push(pending); next.activeAccountId = pending.id;
      }
      if (me && !accounts.some(a => a.userId === me.userId)) {
        const row = { id: uid(), userId: me.userId, email: me.email, label: '', token: candidate, status: 'saved', lastUsedAt: Date.now(), lastValidatedAt: Date.now() }; accounts.push(row); next.activeAccountId = row.id;
      }
      if (incomingDirect || !next.migrated && oldDirect) { next.mode = 'direct'; next.directToken = incomingDirect || oldDirect; }
      next.migrated = true;
    });
    if (Object.keys(archived).length) {
      const legacy = await store.get('meta', 'legacyArchive');
      if (!legacy.ownerUserId) { legacy.ownerAccountId = (await store.meta()).activeAccountId; await store.put('meta', legacy); }
      for (const key of Object.keys(archived)) storage.removeItem(key);
    }
    storage.removeItem('linger.mobile.accountSession');
    if (incomingDirect || oldDirect) storage.removeItem('linger.mobile.token');
    history.replaceState(null, '', location.pathname);
  }
  if (channel) channel.onmessage = async event => {
    const data = event.data || {}; if (data.tabId === tabId || store?.durable === false) return;
    if (data.type === 'alive') return;
    if (data.type === 'unread') {
      if (snapshot?.accounts.some(account => account.id === data.accountId)) await refreshUnreadCache(data.accountId).catch(() => {});
      return;
    }
    if (data.type === 'prepare') {
      try { await prepareLocal(data.operationId); post({ type: 'ready', operationId: data.operationId, to: data.tabId }); }
      catch (error) { post({ type: 'failed', operationId: data.operationId, to: data.tabId, reason: message(error) }); }
    } else if (data.type === 'ready' || data.type === 'failed') {
      const wait = waits.get(data.operationId); if (!wait || data.to !== tabId) return;
      if (data.type === 'failed') wait.reject(Error(data.reason || '其他页面未保存'));
      else { wait.replies.set(data.tabId, true); if (wait.participants.every(id => wait.replies.has(id))) wait.resolve(); }
    } else if (data.type === 'abort') thaw(data.operationId);
    else if (data.type === 'commit') reconcile().catch(error => report(message(error)));
  };
  setInterval(() => { post({ type: 'alive' }); if (current?.preparedOperation) reconcile().catch(error => report(message(error))); }, 4000);
  nativeWindow.addEventListener('online', refreshAccountSummaries);
  nativeWindow.addEventListener('offline', refreshAccountSummaries);
  nativeWindow.addEventListener('focus', () => {
    reconcile().then(recoverNotification).catch(error => report(message(error)));
    if (panel?.open) refreshAccountSummaries();
  });
  nativeDocument.addEventListener('visibilitychange', () => {
    if (!document.hidden) { post({ type: 'alive' }); reconcile().then(recoverNotification).catch(error => report(message(error))); if (panel?.open) refreshAccountSummaries(); }
    else { stopAccountRefresh(); current?.flush().catch(error => report('草稿未保存：' + message(error))); }
  });
  nativeWindow.addEventListener('pagehide', () => current?.flush().catch(() => {}));
  nativeWindow.addEventListener('pageshow', recoverNotification);
  nativeWindow.addEventListener('online', recoverNotification);
  const serviceWorker = navigator.serviceWorker;
  let notificationRegistration;
  function recoverNotification() {
    if (!store || document.hidden) return;
    (serviceWorker?.controller || notificationRegistration?.active)?.postMessage({ type: 'pending-open?' });
    resumeNotification().catch(error => report(message(error)));
  }
  const handledNotifications = new Set();
  serviceWorker?.addEventListener('controllerchange', recoverNotification);
  serviceWorker?.addEventListener('message', async event => {
    const data = event.data || {};
    const click = data.clickId || data.notificationId;
    if (!store || data.type !== 'open-session' || handledNotifications.has(click)) return;
    handledNotifications.add(click);
    try {
      await window.LingerMobileAccounts.notification(data);
      event.source?.postMessage({ ...data, type: 'open-session-ack' });
    } catch (error) { handledNotifications.delete(click); report(message(error)); }
  });
  let resumingNotification = false, resumeRequested = false;
  async function resumeNotification() {
    if (!store || operationBusy || document.hidden) return;
    if (resumingNotification) { resumeRequested = true; return; }
    resumingNotification = true;
    let retryDelay = null;
    try {
      const data = await store.get('meta', 'pendingNotification'); if (!data) return;
      if (!data.sessionId || Date.now() - data.createdAt > 10 * 60000) { await store.updatePendingNotification(data); return; }
      await refresh();
      if (operationBusy || document.hidden) return;
      // Direct pairing has a connection identity but no saved relay account.
      if (snapshot.meta.mode !== 'direct') {
        const target = snapshot.accounts.find(a => a.userId === data.userId);
        if (!target) { await openPanel(); report('通知已保留，请先添加对应账号'); return; }
        if (active()?.id !== target.id || target.status === 'reauth_required') {
          if (!data.consent) {
            if (!confirm('这条通知属于 ' + target.email + '，切换后查看？')) { await store.updatePendingNotification(data); return; }
            if (!await store.updatePendingNotification(data, { consent: true })) return;
          }
          if (!target.token || target.status === 'reauth_required') { showLogin(target.id, true); return; }
          try { await switchAccount(target.id); }
          catch (error) { await openPanel(); report('通知已保留：' + message(error)); return; }
        }
      }
      const ctx = current;
      if (!ctx?.metadata.workspaceId) { report('通知已保留，等待原电脑上线'); return; }
      const owner = window.LingerMobileAccounts.notificationContext();
      if (!ctx.hooks?.openSession || !(await owner?.isCurrent()) || ctx !== current || ctx.stopped || ctx.frozen || operationBusy) return;
      if (owner.userId !== data.userId || owner.workspaceId !== data.workspaceId) {
        await openPanel(); report('原工作区不可用，请连接原电脑后再打开通知'); return;
      }
      const opened = await ctx.hooks.openSession(data.sessionId, {
        beforeOpen() {
          if (!panel?.open) return;
          panelReturnFocus = null;
          panel.close();
        },
        retry() { resumeNotification().catch(error => report(message(error))); },
      });
      if (opened === null) retryDelay = 1000;
      else await store.updatePendingNotification(data);
    } finally {
      resumingNotification = false;
      if (resumeRequested) retryDelay = 0;
      resumeRequested = false;
      if (retryDelay !== null) setTimeout(() => resumeNotification().catch(error => report(message(error))), retryDelay);
    }
  }
  window.LingerMobileAccounts = {
    async boot(factory) {
      startApp = factory; template = document.getElementById('app').cloneNode(true); setupPanel();
      try {
        store = await AccountStore.open();
        await registerTab();
        if (navigator.locks?.request) await exclusive(migrate); else await migrate();
        await rebuild(); post({ type: 'alive' });
        recoverNotification();
        serviceWorker?.ready.then(registration => {
          notificationRegistration = registration;
          if (!serviceWorker.controller) recoverNotification();
        }).catch(error => report(message(error)));
        if (incomingLogin || await store.get('meta', 'incomingLogin')) {
          incomingLogin = null;
          try { await recoverRemote(); }
          catch (error) { await openPanel(); report('导入登录态已保留，请核验后重试：' + message(error)); }
        }
      }
      catch (error) {
        showPanelPage('accounts', false);
        report('账号仓库不可用，可选择临时只读登录，本次不会记住：' + message(error));
        panel.querySelector('[data-temporary]').hidden = false;
        panel.querySelector('[data-add]').disabled = true;
        if (!panel.open) panel.showModal();
        accountEntry.setAttribute('aria-expanded', 'true');
        panel.querySelector('[data-temporary]').focus({ preventScroll: true });
      }
    },
    saveLogin,
    resetTarget,
    accountRequest,
    open: openPanel,
    activeScope: () => current?.scope,
    auxiliary: {
      pending: id => current?.auxiliary.get(id) || null,
      async persist(payload) {
        const ctx = current;
        if (!ctx?.scope || ctx.stopped || ctx.frozen || !store.durable) throw Error('当前上下文无法持久保存需求，暂未提交');
        await store.put('intents', { id: recordKey(ctx.scope, 'autonomous:' + payload.sessionId), scope: ctx.scope, kind: 'autonomous', payload });
        if (ctx.stopped) throw Error('account_context_stopped');
        ctx.auxiliary.set(payload.sessionId, payload);
      },
      clear(id) {
        const ctx = current; if (!ctx?.scope) return;
        ctx.auxiliary.delete(id);
        store.delete('intents', recordKey(ctx.scope, 'autonomous:' + id)).catch(error => report('需求记录清理未完成：' + message(error)));
      },
    },
    async withNotificationOperation(work, held = false) {
      if (held) {
        if (!operationBusy) throw Error('account_operation_not_held');
        return work();
      }
      if (!store?.durable || !navigator.locks?.request) throw Error('notification_storage_unavailable');
      return navigator.locks.request('linger-account-operation-v1', { mode: 'exclusive' }, work);
    },
    notificationContext() {
      const ctx = current; if (!ctx?.scope || !store?.durable) return null;
      const userId = ctx.account?.userId || ctx.metadata.userId || 'direct';
      const identity = { userId, workspaceId: ctx.metadata.workspaceId, clientId: deviceId };
      const isCurrent = async () => {
        if (ctx.stopped) return false;
        const [meta, connection] = await Promise.all([store.meta(), store.get('meta', 'connection')]);
        if ((meta.identityEpoch ?? meta.revision) !== ctx.identityEpoch) return false;
        if (connection?.revision !== meta.revision || connection?.scope !== ctx.scope) return false;
        if (ctx.identity.direct) return meta.mode === 'direct' && meta.directToken === ctx.identity.token;
        if (meta.mode !== 'account' || meta.activeAccountId !== ctx.account?.id) return false;
        const account = await store.get('accounts', meta.activeAccountId);
        return account?.token === ctx.identity.token;
      };
      return {
        isCurrent,
        ...identity, identity,
        api: (path, body) => ctx.api(path, body, { accountMaintenance: true }),
        async read() { const [binding, intent] = await Promise.all([store.get('bindings', ctx.scope), store.get('meta', 'notify:' + userId)]); return { binding, enabled: intent?.enabled === true }; },
        async noticeReceipts() {
          if(!await isCurrent())throw Error('account_context_stopped');
          const binding=await store.get('bindings',ctx.scope);
          return (await store.noticeReceipts()).filter(r=>r.userId===userId&&r.workspaceId===ctx.metadata.workspaceId&&r.bindingGeneration===binding?.bindingGeneration);
        },
        async removeNoticeReceipt(id) {if(!await isCurrent())throw Error('account_context_stopped');await store.removeNoticeReceipt(id);},
        async write(binding, enabled) {
          if (!await isCurrent()) throw Error('account_context_stopped');
          await store.put('bindings', { ...binding, ...identity, id: ctx.scope, scope: ctx.scope });
          if (typeof enabled === 'boolean') await store.put('meta', { id: 'notify:' + userId, enabled });
        },
      };
    },
    async notification(data) {
      if (!data.sessionId) return;
      if (!data.userId || !data.workspaceId) { await openPanel(); report('通知版本较旧，请选择账号'); return; }
      // Acknowledge SW delivery only after the full intent is durable. Login
      // can complete later without losing the original account/workspace.
      if (await store.stageNotificationOpen(data)) await resumeNotification();

    },
  };
})();
