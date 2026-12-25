// Shared by desktop and phone. The top-bar percentage can represent another
// pool, so check the exact native variant and its own shared windows instead.
(function () {
  'use strict';

  function fresh(snapshot, now) {
    // The desktop refreshes every minute. Allow one missed update.
    return snapshot && snapshot.ok !== false && !snapshot.error && snapshot.active !== false &&
      Number.isFinite(snapshot.updatedAt) && snapshot.updatedAt > 0 && now - snapshot.updatedAt < 120000;
  }

  function findModel(rows, id) {
    if (!Array.isArray(rows)) return;
    return rows.find(row => row?.id === id) || rows.find(row => row?.label === id);
  }

  function warning(quota, catalog, id) {
    if (!id) return '';
    const now = Date.now();
    if (!fresh(quota, now) || (catalog?.port && quota.port !== catalog.port)) quota = null;
    const fromQuota = findModel(quota?.models, id);
    const fromPicker = findModel(catalog?.nativeModels || catalog?.models, id);
    const label = fromPicker?.label || fromQuota?.label || (catalog?.model === id ? catalog.modelLabel : '') || '';
    const family = fromPicker?.modelId || fromQuota?.modelId || label || id;
    const pool = /^gemini\b/i.test(family) ? /^gemini[-_]/i
      : /^(claude|gpt)\b/i.test(family) ? /^3p[-_]/i : null;
    const windows = [];
    const pickerNewer = fresh(catalog, now) && Number.isFinite(fromPicker?.usedPercent) &&
      (!Number.isFinite(fromQuota?.usedPercent) || catalog.updatedAt > quota.updatedAt);
    windows.push(pickerNewer ? fromPicker : fromQuota);
    if (pool) {
      for (const group of quota?.usageGroups || []) {
        for (const bucket of group.buckets || []) {
          if (pool.test(bucket.id)) windows.push(bucket);
        }
      }
    }
    const exhausted = windows.filter(row => row?.usedPercent === 100 &&
      (!row.resetsAt || row.resetsAt * 1000 > now));
    if (!exhausted.length) return '';
    const reset = Math.max(...exhausted.map(row => row.resetsAt || 0));
    const when = reset && exhausted.every(row => row.resetsAt)
      ? '，预计 ' + new Date(reset * 1000).toLocaleString('zh-CN', {
          month: 'numeric', day: 'numeric', hour: '2-digit', minute: '2-digit'
        }) + ' 重置' : '';
    return (label || '当前模型') + ' 的基础额度已用完' + when +
      '。本次未发送，请切换模型或等待额度恢复。';
  }

  window.lingerConfirmAntigravitySend = function (quota, catalog, id) {
    const message = warning(quota, catalog, id);
    if (!message) return true;
    // A click gives an explicit reason without trapping the user in a disabled
    // control when a previously exhausted quota resets or becomes unknown.
    // Do not offer a paid-overage bypass or consume the user's draft.
    if (window.lingerInteractions?.notify) {
      window.lingerInteractions.notify(message, 'warning', {
        title: '模型额度不足', autoDismissMs: 6500
      });
    } else {
      window.alert(message);
    }
    return false;
  };
})();
