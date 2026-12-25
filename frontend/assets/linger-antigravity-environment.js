// Shared by the real header and isolated regression fixtures.
export function isAntigravityConnectionError(message) {
  return /本机连接不可用|本机端口.*不可用|主页面不可用|调试端口|未连接|传输已关闭|DevToolsActivePort|CDP/i.test(String(message || ''));
}

export function createAntigravityQuotaEnvironment({
  ref,
  invoke,
  confirm,
  notify,
  publish,
  isActive = () => true,
  isConnectionHandled = () => false,
  initialQuota = null
}) {
  const state = ref({ quota: initialQuota, repairing: false, error: '' });
  let disposed = false;
  const update = patch => { if (!disposed) state.value = { ...state.value, ...patch }; };
  async function request(command, args = {}) {
    let timer;
    try {
      return await Promise.race([Promise.resolve().then(() => invoke(command, args)), new Promise((_, reject) => {
        timer = setTimeout(() => reject(Error('额度修复等待超时，请稍后重试')), 45000);
      })]);
    } finally { clearTimeout(timer); }
  }
  function accept(quota) {
    if (!quota?.antigravity) return;
    update({ quota, ...(quota.antigravity.ok === true && !quota.antigravity.error ? { error: '' } : {}) });
  }
  async function refresh() {
    const quota = await request('linger_antigravity_quota_refresh');
    if (!quota?.antigravity || !quota.antigravity.error &&
        (quota.antigravity.ok !== true || !Number.isFinite(quota.antigravity.updatedAt))) {
      throw Error('未读取到有效 Antigravity 额度，请稍后重试');
    }
    if (!disposed) { accept(quota); publish(quota); }
    return quota.antigravity;
  }
  async function refreshSilently() {
    if (disposed || !isActive()) return null;
    try { return await refresh(); } catch { return null; }
  }
  async function repair() {
    if (disposed || !isActive() || state.value.repairing) return;
    update({ repairing: true, error: '' });
    try {
      let result = await refresh();
      if (result.error && isAntigravityConnectionError(result.error)) {
        if (disposed || !isActive()) return;
        const status = await request('linger_antigravity_environment_status');
        if (status && !status.connected && status.canRepair) {
          if (status.restartRequired && !await confirm('修复额度连接需要重启 Antigravity。正常退出失败时将结束其主进程后重启，正在进行的对话可能中断，未发送内容可能丢失。请先保存内容。是否重启并修复？')) return;
          if (disposed || !isActive()) return;
          const repaired = await request('linger_antigravity_environment_repair', { confirmRestart: !!status.restartRequired });
          if (!repaired?.connected) throw Error(repaired?.message || 'Antigravity 连接修复未完成');
          if (disposed || !isActive()) return;
          result = await refresh();
        } else if (status && !status.connected) {
          throw Error(status.message || result.error);
        }
      }
      if (result.error || result.ok !== true) throw Error(result.error || '未读取到有效 Antigravity 额度');
      if (!disposed) notify('Antigravity 额度已恢复', 'success');
    } catch (error) {
      const message = String(error?.message || error);
      update({ error: message });
      if (!disposed) notify('额度修复未完成：' + message, 'error');
    } finally { update({ repairing: false }); }
  }
  function row() {
    const { quota, repairing, error } = state.value;
    const detail = error || quota?.antigravity?.error || '';
    const deferredToConnection = !repairing && !error && !!detail
      && isAntigravityConnectionError(detail) && isConnectionHandled();
    return {
      id: 'antigravity-quota',
      label: 'Antigravity 额度',
      tone: deferredToConnection ? 'idle' : detail || repairing ? 'warn' : 'ok',
      short: repairing ? '正在修复额度…' : error ? '修复未完成，点击重试' : detail ? '额度读取失败' : '读取正常',
      detail,
      disabled: repairing,
      actionable: !deferredToConnection && !!detail && !repairing,
      actionLabel: error ? '重试' : '修复',
      onClick: repair
    };
  }
  return { state, accept, refresh, refreshSilently, repair, row, dispose() { disposed = true; } };
}

export function createAntigravityEnvironment({
  ref,
  invoke,
  confirm,
  notify,
  onConnected,
  isActive = () => true,
  now = Date.now
}) {
  const state = ref({ status: null, checking: true, preparing: false, repairing: false, autoRepairing: false, error: '', repairError: '' });
  let pending = null, generation = 0, disposed = false;
  let automaticAttempts = 0, automaticNextAt = 0;
  const update = patch => { if (!disposed) state.value = { ...state.value, ...patch }; };
  const request = (command, args, timeout) => new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(command.endsWith('_repair') ? '修复等待超时，请重新检查连接' : '连接检查超时，请重试')), timeout);
    Promise.resolve().then(() => invoke(command, args)).then(resolve, reject).finally(() => clearTimeout(timer));
  });
  async function refresh({ automatic = true } = {}) {
    if (!isActive()) return state.value.status;
    if (disposed || state.value.repairing) return state.value.status;
    if (pending) return pending;
    const revision = ++generation;
    update({ checking: true });
    const operation = (async () => {
      try {
        const status = await request('linger_antigravity_environment_status', {}, 8000);
        if (!status || typeof status.connected !== 'boolean') throw new Error('无法确认 Antigravity 连接状态');
        const wasDisconnected = state.value.status?.connected === false || !!state.value.error || !!state.value.repairError;
        if (revision === generation) update({ status, error: '', ...(status.connected ? { repairError: '' } : {}) });
        if (status.connected) {
          automaticAttempts = 0;
          automaticNextAt = 0;
          if (wasDisconnected) onConnected?.();
        }
        // Cold launch is reversible. Closing an existing window still requires
        // an explicit click and native confirmation; background checks never do it.
        if (automatic && !disposed && isActive() && !status.connected && !status.running && !status.restartRequired
            && status.canRepair && automaticAttempts < 2 && now() >= automaticNextAt) {
          automaticAttempts++;
          automaticNextAt = now() + 60000;
          update({ autoRepairing: true });
          try {
            const result = await request('linger_antigravity_environment_repair', { confirmRestart: false }, 45000);
            if (!result?.connected) throw Error(result?.message || '连接尚未恢复');
            // Verify the actual target after repair instead of trusting a write ACK.
            const verified = await request('linger_antigravity_environment_status', {}, 8000);
            if (!verified?.connected) throw Error('自动恢复后仍无法连接 Antigravity');
            if (revision === generation) update({ status: verified, error: '', repairError: '' });
            automaticAttempts = 0;
            automaticNextAt = 0;
            onConnected?.();
          } catch (error) {
            if (revision === generation) update({ repairError: String(error.message || error) });
          } finally { update({ autoRepairing: false }); }
        }
        return state.value.status;
      } catch (error) {
        if (revision === generation) update({ status: null, error: String(error.message || error) });
        return null;
      } finally {
        if (revision === generation) update({ checking: false });
        if (pending === operation) pending = null;
      }
    })();
    pending = operation;
    return operation;
  }
  async function repair() {
    if (disposed || !isActive() || state.value.repairing || state.value.preparing || state.value.autoRepairing) return;
    // Show feedback immediately, including while checking before confirmation.
    update({ preparing: true });
    const status = await refresh({ automatic: false });
    update({ preparing: false });
    if (disposed || state.value.repairing) return;
    if (!status) { notify('无法确认连接状态，请重新检查', 'error'); return; }
    if (status.connected) {
      onConnected?.();
      notify('Antigravity 已连接，无需修复', 'success');
      return;
    }
    if (!status.canRepair) { notify(status.message || '当前暂时无法修复，请稍后重试', 'warning'); return; }
    update({ repairing: true, error: '', repairError: '' });
    generation++;
    try {
      if (status.restartRequired && !await confirm('修复连接需要重启 Antigravity。正常退出失败时将结束其主进程后重启，正在进行的对话可能中断，未发送内容可能丢失。请先保存内容。是否重启并修复？')) return;
      if (disposed || !isActive()) return;
      const result = await request('linger_antigravity_environment_repair', { confirmRestart: !!status.restartRequired }, 45000);
      if (!result || !result.connected) throw new Error(result?.message || '连接尚未就绪，请重新检查');
      update({ status: result, error: '' });
      onConnected?.();
      if (!disposed) notify('Antigravity 环境已连接', 'success');
    } catch (error) {
      const message = String(error.message || error);
      update({ status: null, error: message, repairError: message });
      if (!disposed) notify('连接修复未完成：' + message, 'error');
    } finally {
      update({ repairing: false, checking: false });
      if (!disposed) await refresh({ automatic: false });
    }
  }
  function row() {
    const { status, checking, preparing, repairing, autoRepairing, error, repairError } = state.value;
    const connected = !!status?.connected;
    const loading = repairing || autoRepairing || preparing || checking && !status && !error;
    const busy = !error && !repairError && status?.busy;
    return {
      id: 'antigravity-connection',
      label: 'Antigravity 连接',
      tone: loading ? 'loading' : connected ? 'ok' : busy ? 'idle' : 'error',
      short: loading ? '正在恢复连接' : connected ? '已连接' : repairError ? '修复未完成，点击重试' : status?.restartRequired ? '需要重启以恢复连接' : status && status.installed === false ? '未检测到 Antigravity' : '当前环境未连接',
      detail: repairError || error || status?.message || '正在检查 Antigravity 桌面连接',
      disabled: repairing || autoRepairing || preparing,
      actionable: !connected && (!!status?.canRepair || !!error),
      actionLabel: status?.restartRequired && status?.canRepair ? '重启并修复' : status?.canRepair ? '重试' : '重新检查',
      onClick: status?.canRepair && !connected ? repair : refresh
    };
  }
  return { state, refresh, repair, row, dispose() { disposed = true; generation++; } };
}
