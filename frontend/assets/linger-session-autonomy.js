/* Shared progress row and goal form. Reading either only reads host state. */
(() => {
  'use strict';
  if (window.lingerSessionAutonomy) return;
  const desktop = !!window.__TAURI_INTERNALS__?.invoke;
  const stageNames = ['准备', '执行', '检查', '完成'];
  const stageIndex = { attaching: 0, ready: 0, running: 1, repair: 1, verifying: 2, awaiting_acceptance: 2, completed: 3 };
  const limit = 20_000;
  const imageLimit = 8;
  const imageTotalLimit = 32;
  const imageBase64Cap = 12 * 1024 * 1024;
  const imageAccept = 'image/png,image/jpeg,image/gif,image/webp,image/bmp,image/tiff,.png,.jpg,.jpeg,.gif,.webp,.bmp,.tif,.tiff';
  const imageTypes = {
    'image/png': 'png',
    'image/jpeg': 'jpg',
    'image/jpg': 'jpg',
    'image/gif': 'gif',
    'image/webp': 'webp',
    'image/bmp': 'bmp',
    'image/tiff': 'tiff',
    'image/x-tiff': 'tiff',
  };
  const utf8 = new TextEncoder();
  let owner, ctx = {}, current, schedules = [], scope = '', identity = '', loginRequired = false;
  let panel, form, field, formAttach, hint, formError, concurrencySelect, submit, madeFor, row, label, icon, brief, reader, body, steps, details, goalText, fullGoal, goalImagesRow, summary, planStep, controls, actionError, legacy;
  let concurrencyLimit = 4;
  let opened = false, openTicket = 0, expanded = false, busy = false, pendingCheck = false, connected = navigator.onLine;
  let freshness = 'syncing', capability, capabilityTicket = 0, sessionTicket = 0, accountTicket = 0, readTicket = 0;
  let inFlight, lastSignal = '', stageBefore, editor = '', editorTarget, controlKey, goalImageKey = '', onRegistered, intakeError = false;
  let legacyScope, checkedLegacy, retryFocus, uncertainAction, historyJump;
  let lightbox, lightboxImg, lightboxCaption, lightboxPrev, lightboxNext, lightboxItems = [], lightboxIndex = 0, lightboxOpener = null;
  const draftImages = new Map();
  const pendingImages = new Map();
  const decisionImageOps = new Map();
  const goalImageCache = new Map();

  const node = (tag, className, text) => {
    const el = document.createElement(tag);
    if (className) el.className = className;
    if (text != null) el.textContent = text;
    return el;
  };
  const setText = (el, text) => { if (el.textContent !== text) el.textContent = text; };
  const terminal = goal => ['completed', 'cancelled'].includes(goal?.phase);
  const labelButton = (label, click, action) => {
    const btn = node('button', 'lsa-button', label);
    btn.type = 'button';
    if (action) btn.dataset.control = action;
    btn.addEventListener('click', click);
    return btn;
  };
  const operationId = () => 'session-' + crypto.getRandomValues(new Uint32Array(4)).join('-');
  function request(payload) {
    if (desktop) return window.__TAURI_INTERNALS__.invoke('session_autonomy_request', { request: payload });
    if (!owner || owner.signal?.aborted) return Promise.reject(Error('offline'));
    return owner.request(payload);
  }
  const timedRequest = payload => withDeadline(() => request(payload));
  async function withDeadline(run) {
    let timer;
    try {
      return await Promise.race([run(), new Promise((_, reject) => {
        timer = setTimeout(() => reject(Error('response_timeout')), 12_000);
      })]);
    } finally { clearTimeout(timer); }
  }
  const key = (kind, id = ctx.sessionId, account = identity) => 'linger.goal.' + (owner?.scope || 'desktop') + '.' + account + '.' + id + '.' + kind;
  function read(k, storage = owner?.storage || localStorage) {
    try { return JSON.parse(storage.getItem(k) || 'null'); } catch { return null; }
  }
  function remember(k, value, storage = owner?.storage || localStorage) {
    try {
      if (value == null) storage.removeItem(k);
      else storage.setItem(k, JSON.stringify(value));
      return true;
    } catch { return false; }
  }
  const message = error => String(error?.message || error?.error || error || '');
  function errorText(error) {
    const raw = message(error);
    const copy = {
      autonomy_session_has_goal: '这个会话已有目标。草稿已保留，请先查看当前要求。',
      autonomy_previous_goal_changed: '原目标已变化。请核对当前状态，再明确创建下一个目标。',
      autonomy_revision_conflict: '另一端已更新任务。草稿已保留，请核对最新状态后重试。',
      autonomy_schedule_revision_conflict: '定时任务已在另一端更新，请核对最新状态。',
      autonomy_evidence_stale: '验收版本已变化，请查看最新结果。',
      autonomy_goal_account_changed: '请切回原账号后操作。',
      autonomy_registration_scope_changed: '执行账号已变化，请切回确认登记时的账号。',
      autonomy_invalid_requirement: '请写下最终目标。',
      autonomy_terminal: '这个目标已经结束，请查看最新状态。',
      autonomy_stopping: '任务正在停止，请查看当前待处理事项。',
      autonomy_budget_exhausted: '已达到任务上限，请调整后继续。',
      autonomy_operation_conflict: '请求已处理，请核对最新任务。',
      autonomy_decision_required: '请先完成准备检查或验收决定。',
      autonomy_manual_turn_active: '人工回合尚未结束，结束后可继续。',
      autonomy_too_many_images: '图片数量超过限制（单次最多 8 张，单个目标最多 32 张）。',
      autonomy_unsupported_image_type: '只支持 png、jpeg、gif、webp、bmp、tiff 图片。',
      autonomy_image_too_large: '单张图片不能超过 12MB，请压缩或换图后再试。',
      autonomy_invalid_image: '图片数据无效，请重新选择或粘贴。',
      autonomy_images_not_supported_for_action: '当前操作不支持添加图片。',
      autonomy_image_not_found: '找不到对应图片，请刷新后重试。',
    };
    const limitError = raw.match(/autonomy_requirement_too_long:(\d+)/);
    if (limitError) return '超出 ' + limitError[1] + ' 字节，请删减后提交。';
    return copy[raw] || raw;
  }
  const definite = error => {
    if (error?.deliveryRejected) return true;
    const text = message(error);
    return /^(autonomy_(invalid_|requirement_too_long|session_has_goal|previous_goal_changed|revision_conflict|schedule_revision_conflict|evidence_stale|goal_account_changed|terminal|stopping|budget_exhausted|operation_conflict|decision_required|manual_turn_active|preparation_|repair_reason_required|delivery_not_unresolved|recheck_not_quiescent|too_many_images|unsupported_image_type|image_too_large|images_not_supported_for_action|image_not_found|duplicate_image)|请重新登录原账号|会话不存在|项目目录不存在|会话缺少权威项目归属|暂无法确认账号|当前会话未绑定项目|会话未绑定项目|首版托管仅支持)/.test(text);
  };
  const byteError = text => {
    const excess = utf8.encode(text).length - limit;
    return excess > 0 ? '超出 ' + excess + ' 字节，请删减后提交。' : '';
  };

  function readDataUrl(file) {
    return new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => resolve(String(reader.result || ''));
      reader.onerror = () => reject(Error('读取图片失败'));
      reader.readAsDataURL(file);
    });
  }
  function splitDataUrl(url) {
    const raw = String(url || '');
    const mark = ';base64,';
    const at = raw.indexOf(mark);
    if (!raw.startsWith('data:') || at < 0) return null;
    return { mimeType: raw.slice(5, at).toLowerCase(), data: raw.slice(at + mark.length) };
  }
  function transcodeImage(file) {
    return new Promise((resolve, reject) => {
      const url = URL.createObjectURL(file);
      const img = new Image();
      img.onload = () => {
        const canvas = document.createElement('canvas');
        canvas.width = img.naturalWidth || img.width;
        canvas.height = img.naturalHeight || img.height;
        const context = canvas.getContext('2d');
        if (!context || !canvas.width || !canvas.height) {
          URL.revokeObjectURL(url);
          reject(Error('无法读取这张图片，请换 png 或 jpeg'));
          return;
        }
        context.drawImage(img, 0, 0);
        URL.revokeObjectURL(url);
        canvas.toBlob(blob => {
          if (!blob) { reject(Error('无法读取这张图片，请换 png 或 jpeg')); return; }
          const base = String(file.name || 'image').replace(/\.[^.]+$/, '') || 'image';
          readDataUrl(blob).then(dataUrl => {
            const parts = splitDataUrl(dataUrl);
            if (!parts) { reject(Error('无法读取图片数据')); return; }
            resolve({ name: base + '.jpg', mimeType: 'image/jpeg', data: parts.data, preview: dataUrl });
          }, reject);
        }, 'image/jpeg', 0.92);
      };
      img.onerror = () => { URL.revokeObjectURL(url); reject(Error('无法读取这张图片，请换 png 或 jpeg')); };
      img.src = url;
    });
  }
  async function normalizeImage(file) {
    const type = String(file?.type || '').split(';')[0].trim().toLowerCase();
    const ext = String(file?.name || '').split('.').pop()?.toLowerCase() || '';
    const inferred = type || ({ png: 'image/png', jpg: 'image/jpeg', jpeg: 'image/jpeg', gif: 'image/gif', webp: 'image/webp', bmp: 'image/bmp', tif: 'image/tiff', tiff: 'image/tiff' }[ext] || '');
    if (file?.size && file.size > Math.floor(imageBase64Cap * 3 / 4)) {
      throw Error('单张图片不能超过 12MB，请压缩或换图后再试。');
    }
    if (imageTypes[inferred]) {
      const dataUrl = await readDataUrl(file);
      const parts = splitDataUrl(dataUrl);
      if (!parts || !parts.data) throw Error('图片数据无效，请重新选择或粘贴。');
      const mime = inferred === 'image/jpg' ? 'image/jpeg' : inferred === 'image/x-tiff' ? 'image/tiff' : inferred;
      return { name: file.name || ('image.' + imageTypes[inferred]), mimeType: mime, data: parts.data, preview: dataUrl };
    }
    if (inferred.startsWith('image/')) return transcodeImage(file);
    throw Error('只支持 png、jpeg、gif、webp、bmp、tiff 图片。');
  }
  const payloadImages = list => (list || []).map(({ name, mimeType, data }) => ({ name, mimeType, data }));
  const imageDigest = list => (list || []).map(img => [img.name, img.mimeType, img.data.length, img.data.slice(0, 32), img.data.slice(-32)]);
  function clipboardImageFiles(event) {
    const data = event.clipboardData;
    if (!data) return [];
    const files = [];
    for (const item of data.items || []) {
      if (item.kind === 'file' && String(item.type || '').startsWith('image/')) {
        const file = item.getAsFile();
        if (file) files.push(file);
      }
    }
    if (files.length) return files;
    return [...(data.files || [])].filter(file => String(file.type || '').startsWith('image/'));
  }
  function ensureLightbox() {
    if (lightbox?.isConnected) return lightbox;
    lightbox = node('dialog', 'lsa-lightbox');
    lightbox.setAttribute('aria-label', '图片预览');
    const stage = node('div', 'lsa-lightbox-stage');
    lightboxImg = node('img', 'lsa-lightbox-img');
    const bar = node('div', 'lsa-lightbox-bar');
    lightboxCaption = node('span', 'lsa-lightbox-caption');
    const actions = node('div', 'lsa-lightbox-actions');
    lightboxPrev = labelButton('上一张', () => shiftLightbox(-1));
    lightboxNext = labelButton('下一张', () => shiftLightbox(1));
    const closeBtn = labelButton('关闭', () => closeLightbox());
    closeBtn.setAttribute('aria-label', '关闭图片预览');
    actions.append(lightboxPrev, lightboxNext, closeBtn);
    bar.append(lightboxCaption, actions);
    stage.append(lightboxImg);
    lightbox.append(stage, bar);
    lightbox.addEventListener('cancel', event => { event.preventDefault(); event.stopPropagation(); closeLightbox(); });
    lightbox.addEventListener('click', event => { if (event.target === lightbox || event.target === stage) closeLightbox(); });
    lightbox.addEventListener('keydown', event => {
      if (event.key === 'Escape') { event.preventDefault(); event.stopPropagation(); closeLightbox(); }
      else if (event.key === 'ArrowLeft') { event.preventDefault(); shiftLightbox(-1); }
      else if (event.key === 'ArrowRight') { event.preventDefault(); shiftLightbox(1); }
    });
    document.body.append(lightbox);
    return lightbox;
  }
  function renderLightbox() {
    const item = lightboxItems[lightboxIndex];
    if (!item) return;
    lightboxImg.src = item.src;
    lightboxImg.alt = item.alt || '图片';
    setText(lightboxCaption, (item.alt || '图片') + (lightboxItems.length > 1 ? ' · ' + (lightboxIndex + 1) + ' / ' + lightboxItems.length : ''));
    const multi = lightboxItems.length > 1;
    lightboxPrev.hidden = !multi;
    lightboxNext.hidden = !multi;
    lightboxPrev.disabled = lightboxIndex <= 0;
    lightboxNext.disabled = lightboxIndex >= lightboxItems.length - 1;
  }
  function shiftLightbox(delta) {
    const next = lightboxIndex + delta;
    if (next < 0 || next >= lightboxItems.length) return;
    lightboxIndex = next;
    renderLightbox();
  }
  function openLightbox(items, index, opener) {
    const list = (items || []).filter(item => item?.src);
    if (!list.length) return;
    ensureLightbox();
    lightboxItems = list;
    lightboxIndex = Math.max(0, Math.min(index || 0, list.length - 1));
    lightboxOpener = opener || document.activeElement;
    renderLightbox();
    if (!lightbox.open) lightbox.showModal();
  }
  function closeLightbox() {
    if (lightbox?.open) lightbox.close();
    const opener = lightboxOpener;
    lightboxOpener = null;
    if (opener?.isConnected) opener.focus({ preventScroll: true });
  }
  function createAttachControl({ getListKey, getMax = () => imageLimit, isDisabled = () => false, onError, onChange, textarea, dropTarget }) {
    const wrap = node('div', 'lsa-attach');
    const bar = node('div', 'lsa-attach-bar');
    const input = document.createElement('input');
    input.type = 'file';
    input.accept = imageAccept;
    input.multiple = true;
    input.hidden = true;
    const addBtn = node('button', 'lsa-button lsa-attach-btn');
    addBtn.type = 'button';
    addBtn.innerHTML = '<svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="3" y="4" width="18" height="16" rx="2.5"/><circle cx="8.5" cy="9.5" r="1.5"/><path d="m21 15-4.5-4.5L7 20"/></svg><span>添加图片</span>';
    const meta = node('span', 'lsa-attach-hint');
    const strip = node('div', 'lsa-attach-strip');
    strip.hidden = true;
    bar.append(addBtn, meta, input);
    wrap.append(bar, strip);
    let adding = false;
    const getList = () => {
      const k = getListKey();
      return k ? draftImages.get(k) || [] : [];
    };
    const render = () => {
      const list = getList(), max = Math.max(0, getMax()), disabled = isDisabled() || adding;
      addBtn.disabled = disabled || max === 0 || list.length >= max;
      input.disabled = addBtn.disabled;
      setText(meta, max === 0 ? '已达图片上限' : list.length ? '已选 ' + list.length + ' / ' + max + ' 张' : '最多 ' + max + ' 张 · 支持粘贴或拖入');
      strip.hidden = !list.length;
      strip.replaceChildren(...list.map((img, index) => {
        const chip = node('div', 'lsa-attach-chip');
        const preview = node('button', 'lsa-attach-preview');
        preview.type = 'button';
        preview.setAttribute('aria-label', '查看图片：' + (img.name || '图片'));
        const pic = document.createElement('img');
        pic.src = img.preview;
        pic.alt = img.name || '图片';
        preview.append(pic);
        preview.addEventListener('click', () => openLightbox(list.map(item => ({ src: item.preview, alt: item.name })), index, preview));
        const remove = node('button', 'lsa-attach-remove', '×');
        remove.type = 'button';
        remove.disabled = isDisabled();
        remove.setAttribute('aria-label', '移除图片：' + (img.name || '图片'));
        remove.addEventListener('click', () => {
          const k = getListKey();
          if (!k || isDisabled()) return;
          const next = (draftImages.get(k) || []).slice();
          next.splice(index, 1);
          if (next.length) draftImages.set(k, next); else draftImages.delete(k);
          render();
          onChange?.();
        });
        chip.append(preview, remove);
        return chip;
      }));
    };
    const addFiles = async files => {
      const k = getListKey();
      const items = [...(files || [])].filter(Boolean);
      if (!k || !items.length || isDisabled() || adding) return;
      const max = Math.max(0, getMax());
      const currentList = (draftImages.get(k) || []).slice();
      const room = max - currentList.length;
      if (room <= 0) {
        onError?.(max === 0 ? '这个目标的图片数量已达上限（32 张）。' : '单次最多添加 ' + max + ' 张图片。');
        return;
      }
      const batch = items.slice(0, room);
      const errors = items.length > room ? ['单次最多添加 ' + max + ' 张图片。'] : [];
      adding = true;
      render();
      try {
        let added = 0;
        for (const file of batch) {
          if (k !== getListKey()) break;
          try {
            const img = await normalizeImage(file);
            if (!img.data || img.data.length > imageBase64Cap) {
              errors.push('单张图片不能超过 12MB，请压缩或换图后再试。');
              continue;
            }
            currentList.push(img);
            added++;
          } catch (error) {
            errors.push(message(error) || '无法读取图片。');
          }
        }
        if (k === getListKey() && added > 0) {
          draftImages.set(k, currentList);
          onChange?.();
        }
        onError?.(errors[0] || '');
      } finally {
        adding = false;
        render();
      }
    };
    addBtn.addEventListener('click', () => { if (!addBtn.disabled) input.click(); });
    input.addEventListener('change', () => {
      const files = [...(input.files || [])];
      input.value = '';
      addFiles(files);
    });
    if (textarea) {
      textarea.addEventListener('paste', event => {
        const files = clipboardImageFiles(event);
        if (!files.length || isDisabled()) return;
        event.preventDefault();
        addFiles(files);
      });
    }
    if (dropTarget) {
      let depth = 0;
      const hasFiles = event => [...(event.dataTransfer?.types || [])].includes('Files');
      dropTarget.addEventListener('dragenter', event => {
        if (!hasFiles(event) || isDisabled()) return;
        event.preventDefault();
        depth++;
        dropTarget.classList.add('is-dragover');
      });
      dropTarget.addEventListener('dragover', event => {
        if (!hasFiles(event) || isDisabled()) return;
        event.preventDefault();
        if (event.dataTransfer) event.dataTransfer.dropEffect = 'copy';
      });
      dropTarget.addEventListener('dragleave', () => {
        if (depth > 0) depth--;
        if (!depth) dropTarget.classList.remove('is-dragover');
      });
      dropTarget.addEventListener('drop', event => {
        depth = 0;
        dropTarget.classList.remove('is-dragover');
        if (isDisabled()) return;
        const files = [...(event.dataTransfer?.files || [])].filter(file => String(file.type || '').startsWith('image/') || /\.(png|jpe?g|gif|webp|bmp|tiff?)$/i.test(file.name || ''));
        if (!files.length) return;
        event.preventDefault();
        addFiles(files);
      });
    }
    return { element: wrap, strip, render };
  }

  function budgetIncrease(goal) {
    const maxRounds = Math.min(goal.max_rounds + 100, 10_000);
    const maxActive = Math.min(goal.max_active_ms + 86_400_000, 31_536_000_000);
    const rounds = maxRounds - goal.max_rounds;
    const hours = (maxActive - goal.max_active_ms) / 3_600_000;
    if (rounds <= 0 && hours <= 0) return null;
    let label = rounds > 0 ? '增加 ' + rounds + ' 轮' : '';
    if (hours > 0) {
      label += Number.isInteger(hours) ? (label ? '和 ' : '增加 ') + hours + ' 小时' :
        (label ? '并' : '') + '延长有效执行时间';
    }
    return { label, action: { action: 'raise_budget', max_rounds: maxRounds, max_active_ms: maxActive } };
  }

  function model(view) {
    const g = view.goal, run = view.runtime || {};
    const report = view.report?.requirementRevision === g.requirement_revision ? view.report : null;
    const prepared = view.preparingAcceptance;
    // The accepted plan remains the latest report until the next work turn
    // reports progress. Its preparation summary no longer describes that turn.
    const planReport = !prepared && report?.reportId && report.reportId === view.acceptanceReportId;
    let stage = stageIndex[g.phase];
    if (g.phase === 'ready' && (run.bootstrapSent || g.rounds_used > 0)) stage = 1;
    if (stage == null && !terminal(g)) stage = stageIndex[view.lastProgressPhase];
    if (g.phase !== 'ready' && view.lastProgressPhase === 'ready' && stage === 0 && g.rounds_used > 0) stage = 1;
    if (prepared && stage != null && !['awaiting_acceptance','completed','cancelled'].includes(g.phase)) stage = 0;
    if (!prepared && g.phase === 'quiescing' && run.finalizeSent && !run.stopRequested) stage = 2;
    const repairing = g.phase === 'repair' && (run.repairReason || run.verificationResult?.status === 'failed');
    const stopping = run.stopRequested && !run.pauseAfterQuiesce && g.mode === 'off';
    const budget = !stopping && g.phase === 'budget_exhausted' ? budgetIncrease(g) : null;
    const desktopDisconnected = view.desktopConnectionPending === true && g.phase === 'reconciling'
      && g.mode === 'unattended' && !stopping && !view.unresolvedDeliveries?.length;
    const waiting = desktopDisconnected || g.phase === 'waiting_quota' || g.phase === 'waiting_resource';
    const manualPrep = !!run.manualPreparation && run.manualPreparationRevision !== g.requirement_revision;
    const automatic = g.mode === 'unattended' && !run.stopRequested && !run.manualTakeover &&
      !run.waitForManualTurn && !manualPrep && !view.unresolvedDeliveries?.length &&
      (['running', 'verifying', 'repair'].includes(g.phase) || g.phase === 'quiescing' && run.finalizeSent);
    if (manualPrep) stage = 0;
    let status, note, tone = 'active', glyph = '●';
    if (g.phase === 'completed') {
      status = '已完成'; note = view.result?.summary || report?.summary || run.message; tone = 'done'; glyph = '✓';
    } else if (g.phase === 'cancelled') {
      status = '已停止'; tone = 'rest'; glyph = '■';
    } else if (view.unresolvedDeliveries?.length || (g.phase === 'needs_input' && run.threadStartRequested && g.thread_id?.startsWith('local:'))) {
      status = '需要你核对'; note = view.unresolvedDeliveries?.length ? '上一轮发送结果未知' : run.message; tone = 'wait'; glyph = '?';
    } else if (stopping) {
      status = '正在停止'; note = run.message || '等待当前操作结束'; tone = 'rest'; glyph = '■';
    } else if (g.phase === 'budget_exhausted') {
      status = '已达到任务上限'; note = budget ? '可' + budget.label : '预算已达可配置上限，无法再增加'; tone = 'wait'; glyph = 'Ⅱ';
    } else if (g.phase === 'needs_input') {
      status = run.hostFailure ? '执行失败' : '需要你处理'; note = run.message || '请查看原会话'; tone = run.hostFailure ? 'error' : 'wait'; glyph = '!';
    } else if (g.phase === 'paused' || (g.mode !== 'unattended' && ['ready', 'attaching'].includes(g.phase))) {
      status = '已暂停'; note = run.manualTakeover ? '人工回合结束后可手动继续' : '可手动继续'; tone = 'rest'; glyph = 'Ⅱ';
    } else if (desktopDisconnected) {
      const next = run.nextWakeAtMs > Date.now()
        ? new Date(run.nextWakeAtMs).toLocaleTimeString('zh-CN', { hour12: false }) + ' 自动重试'
        : '后台会自动重试';
      status = '等待 ChatGPT 连接';
      note = next + (owner?.repairChatgptConnection
        ? '。电脑上的 ChatGPT 未连接，可在这里修复。'
        : '。请在电脑端 Linger 检查「ChatGPT 连接」，按提示修复后打开原会话。');
      tone = 'wait'; glyph = '◷';
    } else if (g.phase === 'waiting_quota') {
      if (g.account_id === 'cursor-local') { status = '等待客户端'; note = '当前目标已保留'; }
      else if (['signed_out', 'account_changed'].includes(run.quotaStatus)) status = '请重新登录原账号';
      else if (run.quotaStatus === 'unavailable') status = '暂时无法核实额度';
      else { status = '等待额度'; note = g.rounds_used ? '等待额度恢复，恢复后自动继续' : '目标已保存，等待额度'; }
      tone = 'wait'; glyph = '◷';
    } else if (g.phase === 'waiting_resource') {
      const msg = run.message || '';
      status = msg.includes('槽位') ? '等待执行槽位'
        : msg.includes('Git') ? '等待 Git 操作'
        : msg.includes('工作流') ? '等待工作流释放'
        : msg.includes('团队') ? '等待团队释放'
        : '等待资源释放';
      note = msg; tone = 'wait'; glyph = '◷';
    } else if (g.phase === 'awaiting_acceptance') {
      status = '待确认'; note = '请查看检查结果'; glyph = '✓';
    } else if (automatic && prepared && g.phase === 'quiescing') {
      status = '准备核对基线'; note = '本轮结束后自动检查';
    } else if (automatic && prepared && g.phase === 'verifying') {
      status = '正在核对基线'; note = '通过后自动继续';
    } else if (automatic && prepared && g.phase === 'repair') {
      status = '重新准备验收'; note = '正在自动修复检查器';
    } else if (automatic && planReport && g.phase === 'repair' && !repairing) {
      status = '基线已核对'; note = '正在自动启动下一轮';
    } else if (automatic && planReport && g.phase === 'running' && run.bootstrapSent && !run.finalizeSent) {
      status = '执行中'; note = '已自动进入下一轮';
    } else if (stage === 2 || g.phase === 'quiescing') {
      status = '正在检查结果'; note = run.message;
    } else if (stage === 0) {
      status = '准备任务'; note = report?.summary || '正在核对原会话的执行条件';
    } else {
      status = repairing ? '检查发现问题，正在修复' : '执行中';
      note = repairing ? (run.repairReason || run.message) : report?.summary || '正在执行目标';
    }
    return { stage, status, note: note || '', tone, glyph, waiting, stopping, manualPrep, budget, automatic, desktopDisconnected };
  }

  function mount() {
    const header = document.querySelector(desktop ? '.linger-ui-main__header' : '#chat-screen > .topbar');
    if (!header) return;
    if (row && panel) {
      // The shell can replace its header or detach the sheet independently.
      // Reuse each component so the open state and draft survive a remount.
      if (madeFor !== header || !row.isConnected) header.after(row);
      if (!panel.isConnected) row.after(panel);
      madeFor = header;
      return;
    }
    madeFor = header;
    row = node('section', 'lsa-progress');
    row.hidden = true;
    const disclosure = node('button', 'lsa-disclosure');
    disclosure.type = 'button';
    disclosure.setAttribute('aria-controls', 'linger-goal-detail');
    disclosure.setAttribute('aria-expanded', 'false');
    icon = node('span', 'lsa-state-icon'); icon.setAttribute('aria-hidden', 'true');
    label = node('strong', 'lsa-state');
    brief = node('span', 'lsa-brief');
    const arrow = node('span', 'lsa-chevron'); arrow.setAttribute('aria-hidden', 'true');
    disclosure.append(icon, label, brief, arrow);
    disclosure.addEventListener('click', () => showExpanded(!expanded));
    row.addEventListener('keydown', event => {
      if (event.key === 'Escape' && expanded) {
        event.stopPropagation();
        showExpanded(false, true);
      }
    });
    reader = node('span', 'lsa-live'); reader.setAttribute('role', 'status'); reader.setAttribute('aria-atomic', 'true');
    body = node('div', 'lsa-detail'); body.id = 'linger-goal-detail'; body.inert = true;
    const clip = node('div', 'lsa-detail-clip');
    details = node('div', 'lsa-detail-content');
    goalText = node('strong', 'lsa-goal');
    fullGoal = labelButton('查看完整目标', () => {
      const show = fullGoal.getAttribute('aria-expanded') !== 'true';
      fullGoal.setAttribute('aria-expanded', String(show));
      setText(fullGoal, show ? '收起完整目标' : '查看完整目标');
      paintGoal();
    });
    fullGoal.classList.add('lsa-full-goal');
    fullGoal.setAttribute('aria-controls', 'linger-goal-text');
    fullGoal.setAttribute('aria-expanded', 'false');
    goalText.id = 'linger-goal-text';
    goalImagesRow = node('div', 'lsa-goal-images');
    goalImagesRow.hidden = true;
    steps = node('ol', 'lsa-stages'); steps.setAttribute('aria-label', '自动执行阶段');
    for (const name of stageNames) {
      const step = node('li', '', name), marker = node('span', 'lsa-stage-marker');
      marker.setAttribute('aria-hidden', 'true');
      step.prepend(marker); steps.append(step);
    }
    planStep = node('p', 'lsa-plan-step');
    summary = node('p', 'lsa-summary');
    controls = node('div', 'lsa-controls');
    actionError = node('p', 'lsa-error lsa-action-status');
    actionError.setAttribute('role', 'status'); actionError.setAttribute('aria-atomic', 'true');
    legacy = node('div', 'lsa-legacy');
    details.append(goalText, fullGoal, goalImagesRow, steps, planStep, summary, controls, legacy);
    // Keep operation feedback visible when the evidence pane is scrolled.
    clip.append(actionError, details); body.append(clip); row.append(disclosure, reader, body); header.after(row);

    panel = node('section', 'lsa-panel'); panel.id = 'linger-session-autonomy'; panel.hidden = !opened;
    form = node('form', 'lsa-form');
    const target = node('label', 'lsa-label', '最终目标');
    field = node('textarea'); field.rows = 4;
    field.placeholder = '例如：修好手机端搜索，让键盘弹出时也能点到搜索按钮';
    field.setAttribute('aria-describedby', 'linger-goal-capability linger-goal-error');
    field.addEventListener('input', () => {
      remember(key('draft'), field.value);
      setText(formError, byteError(field.value.trim()));
      paintForm();
    });
    target.append(field);
    hint = node('p', 'lsa-capability-note'); hint.id = 'linger-goal-capability';
    formError = node('p', 'lsa-error'); formError.id = 'linger-goal-error'; formError.setAttribute('role', 'status');
    formAttach = createAttachControl({
      getListKey: () => ctx.sessionId && scope ? key('draft') : '',
      getMax: () => imageLimit,
      isDisabled: () => busy || !!read(key('registration')) || !ctx.sessionId || !scope,
      onError: text => setText(formError, text || byteError(field.value.trim())),
      onChange: () => paintForm(),
      textarea: field,
      dropTarget: form,
    });
    const concurrencyLabel = node('label', 'lsa-concurrency', '并行上限');
    concurrencySelect = node('select', 'lsa-concurrency-select');
    concurrencySelect.setAttribute('aria-label', '自动执行并行上限');
    for (let n = 1; n <= 8; n++) {
      const opt = node('option', '', n + ' 个任务');
      opt.value = String(n);
      concurrencySelect.append(opt);
    }
    concurrencySelect.value = String(concurrencyLimit);
    concurrencySelect.addEventListener('change', async () => {
      const next = Number(concurrencySelect.value);
      if (!(next >= 1 && next <= 8)) return;
      concurrencySelect.disabled = true;
      try {
        const data = await timedRequest({ action: 'concurrency', value: next });
        if (data?.concurrency >= 1 && data.concurrency <= 8) concurrencyLimit = data.concurrency;
        else concurrencyLimit = next;
        setText(formError, '');
      } catch (error) {
        concurrencySelect.value = String(concurrencyLimit);
        setText(formError, '并行上限更新失败：' + errorText(error));
      } finally {
        concurrencySelect.disabled = false;
      }
    });
    concurrencyLabel.append(concurrencySelect);
    submit = node('button', 'lsa-button lsa-primary', '开始自动执行');
    submit.type = 'submit';
    form.addEventListener('submit', event => { event.preventDefault(); register(); });
    form.append(target, formAttach.element, concurrencyLabel, hint, formError, submit); panel.append(form); row.after(panel);
    restoreDraft(); controlKey = ''; goalImageKey = ''; measureViewport();
    paint();
  }
  function measureViewport() {
    if (row) row.style.setProperty('--lsa-viewport', (window.visualViewport?.height || window.innerHeight) + 'px');
  }
  function paintGoal() {
    const text = current?.goal.requirement || '';
    const long = text.length > 240;
    const full = fullGoal.getAttribute('aria-expanded') === 'true';
    goalText.hidden = !text;
    goalText.dataset.preview = String(long && !full);
    setText(goalText, long && !full ? text.slice(0, 240) + '…' : text);
    fullGoal.hidden = !long;
    paintGoalImages();
  }
  function cacheGoalImage(cacheKey, value) {
    if (goalImageCache.has(cacheKey)) goalImageCache.delete(cacheKey);
    goalImageCache.set(cacheKey, value);
    while (goalImageCache.size > 64) {
      const oldest = goalImageCache.keys().next().value;
      goalImageCache.delete(oldest);
    }
  }
  function paintGoalImages() {
    if (!goalImagesRow) return;
    const goalId = current?.goal.id || '';
    const images = current?.images || [];
    goalImagesRow.hidden = !images.length;
    if (!images.length) {
      goalImageKey = '';
      goalImagesRow.replaceChildren();
      return;
    }
    const nextKey = JSON.stringify([goalId, identity, expanded, images.map(img => [img.id, img.source])]);
    if (nextKey === goalImageKey) return;
    goalImageKey = nextKey;
    const sourceLabels = { amend: '补充', repair: '退回' };
    const ticket = sessionTicket, account = identity;
    goalImagesRow.replaceChildren(...images.map((img, index) => {
      const chip = node('div', 'lsa-attach-chip lsa-goal-image-chip');
      const btn = node('button', 'lsa-attach-preview');
      btn.type = 'button';
      btn.setAttribute('aria-label', '查看目标图片：' + (img.name || '图片'));
      const cacheKey = goalId + ':' + img.id;
      const cached = goalImageCache.get(cacheKey);
      const showLoaded = entry => {
        const pic = document.createElement('img');
        pic.src = entry.dataUrl;
        pic.alt = entry.name || img.name || '目标图片';
        btn.replaceChildren(pic);
      };
      const load = async () => {
        if (!expanded || !goalId || !connected) return;
        const currentEntry = goalImageCache.get(cacheKey);
        if (currentEntry?.dataUrl) { showLoaded(currentEntry); return; }
        if (currentEntry === 'loading') return;
        cacheGoalImage(cacheKey, 'loading');
        setText(btn, '…');
        try {
          const result = await timedRequest({ action: 'goal_image', goalId, id: img.id });
          if (ticket !== sessionTicket || account !== identity || !result?.dataUrl) return;
          const entry = { dataUrl: result.dataUrl, name: result.name || img.name };
          cacheGoalImage(cacheKey, entry);
          if (btn.isConnected) showLoaded(entry);
        } catch {
          if (ticket !== sessionTicket || account !== identity) return;
          cacheGoalImage(cacheKey, 'error');
          if (btn.isConnected) setText(btn, '重试');
        }
      };
      if (cached?.dataUrl) showLoaded(cached);
      else {
        setText(btn, cached === 'error' ? '重试' : '图');
        if (expanded && cached !== 'error') load();
      }
      btn.addEventListener('click', () => {
        const loaded = goalImageCache.get(cacheKey);
        if (!loaded?.dataUrl) { goalImageCache.delete(cacheKey); load(); return; }
        const items = images.map(item => {
          const entry = goalImageCache.get(goalId + ':' + item.id);
          return entry?.dataUrl ? { src: entry.dataUrl, alt: entry.name || item.name } : null;
        }).filter(Boolean);
        const targetIndex = items.findIndex(item => item.src === loaded.dataUrl);
        openLightbox(items, Math.max(0, targetIndex), btn);
      });
      chip.append(btn);
      if (sourceLabels[img.source]) chip.append(node('span', 'lsa-image-tag', sourceLabels[img.source]));
      return chip;
    }));
  }

  function showExpanded(next, focus = false) {
    if (!row || row.hidden) return false;
    expanded = next;
    if (!next) { retryFocus = null; clearHistoryJump(); }
    const button = row.querySelector('.lsa-disclosure');
    button.setAttribute('aria-expanded', String(next));
    body.inert = !next;
    row.dataset.expanded = String(next);
    if (next) paintGoalImages();
    if (focus) button.focus({ preventScroll: true });
    return true;
  }
  function paint() {
    if (!row) return;
    row.hidden = !current && !loginRequired && !schedules.length;
    const m = current ? model(current) : { status: loginRequired ? '请重新登录原账号' : '已启用定时任务', note: '', tone: 'wait', glyph: '◷' };
    if (m.automatic && freshness !== 'current') m.note = '等待同步最新进度';
    const caption = freshness === 'offline' ? ['连接中断', '上次状态为' + m.status] : freshness === 'syncing' ? ['正在同步', m.note] : [m.status, m.note];
    row.dataset.tone = freshness === 'current' ? m.tone : 'wait';
    setText(icon, m.glyph);
    setText(label, caption[0]);
    setText(brief, caption[1] ? ' · ' + caption[1] : '');
    owner?.onExecutionChange?.(ctx.sessionId, freshness === 'current' && !!m.automatic);
    const say = [caption[0], m.stage == null ? '' : stageNames[m.stage]];
    if (m.manualPrep || m.desktopDisconnected || m.status === '需要你核对') say.push(m.note);
    if (!row.hidden) setText(reader, say.filter(Boolean).join('，'));
    paintGoal();
    steps.hidden = m.stage == null;
    Array.from(steps.children).forEach((step, index) => {
      const state = m.stage == null || index > m.stage ? 'future' : index === m.stage ? 'current' : 'past';
      step.dataset.stage = state;
      if (state === 'current') step.setAttribute('aria-current', 'step'); else step.removeAttribute('aria-current');
      setText(step.firstChild, state === 'past' || state === 'current' && index === 3 ? '✓' : '');
    });
    if (expanded && freshness === 'current' && !m.waiting && stageBefore != null && m.stage != null && m.stage !== stageBefore &&
        !matchMedia('(prefers-reduced-motion: reduce)').matches) {
      const marker = steps.children[m.stage].firstChild;
      const from = steps.children[stageBefore].firstChild.getBoundingClientRect().left - marker.getBoundingClientRect().left;
      marker.getAnimations?.().forEach(animation => animation.cancel());
      marker.animate?.([{ transform: 'translateX(' + from + 'px)' }, { transform: 'translateX(0)' }], { duration: 220, easing: 'ease-out' });
    }
    stageBefore = m.stage;
    setText(planStep, current?.stepTitle || '');
    setText(summary, m.note);
    paintControls(m);
    paintForm();
  }
  function paintForm() {
    if (!panel) return;
    const target = current?.goal;
    const pending = read(key('registration'));
    const canCreate = !target || terminal(target);
    panel.lingerGoalView = current;
    panel.lingerPendingGoal = pending;
    panel.hidden = !opened;
    form.hidden = !canCreate && !pending && !intakeError;
    const capabilityLabels = {
      automatic_checks_available: '可自动检查',
      manual_acceptance_required: '最终结果需要你验收',
      inspection_pending: '正在核对执行条件，登记后完成检查。',
      unavailable: capability?.reason === 'session_missing' ? '请重新打开原会话。' : '请在绑定项目的 ChatGPT 或 Cursor 会话中开始。',
    };
    setText(hint, freshness !== 'current' ? (freshness === 'offline' ? '连接中断，草稿已保留' : '正在同步任务状态') :
      loginRequired ? '请重新登录原账号' : capabilityLabels[capability?.mode] || '正在核对执行条件');
    const staged = busy && !!pending;
    setText(submit, staged ? '正在保存目标' : pending ? '核对并重试' : '开始自动执行');
    submit.setAttribute('aria-busy', String(staged));
    field.readOnly = !!pending;
    field.disabled = !ctx.sessionId || !scope;
    formAttach?.render();
    submit.disabled = busy || freshness !== 'current' || loginRequired || !scope || (!pending && (!canCreate || !capability || capability.mode === 'unavailable'));
  }
  function restoreDraft() {
    if (!field) return;
    const pending = read(key('registration'));
    field.value = pending?.requirement || read(key('draft')) || '';
    const missingPendingImages = pending?.imageCount > 0 && !pendingImages.has(pending.operationId);
    setText(formError, missingPendingImages ? '登记尚未确认；页面刷新后请先核对原登记，如需重发请重新添加图片。'
      : pending ? '登记尚未确认，目标草稿已保留。' : byteError(field.value.trim()));
    formAttach?.render();
  }

  function paintControls(m) {
    const view = current, g = view?.goal, run = view?.runtime || {};
    const signature = JSON.stringify([g?.id, g?.control_revision, g?.phase, g?.mode, m.status, m.stopping,
      m.manualPrep, m.budget, editor, view?.unresolvedDeliveries, view?.result, run.acceptedArtifactHash, (view?.images || []).length, busy, freshness, schedules]);
    if (signature === controlKey) return;
    controlKey = signature;
    const focused = controls.contains(document.activeElement) || legacy.contains(document.activeElement)
      ? document.activeElement : null;
    const focusKey = focused?.dataset.control || focused?.dataset.field;
    const focusRevision = focused?.dataset.controlRevision;
    const selection = focused?.matches('textarea') ? [focused.selectionStart, focused.selectionEnd] : null;
    controls.replaceChildren(); legacy.replaceChildren();
    const writable = freshness === 'current' && !busy;
    const action = (title, callback, id, write = false, parent = controls) => {
      const btn = labelButton(title, callback, id);
      btn.disabled = write && !writable;
      parent.append(btn);
      return btn;
    };
    const restoreControlFocus = () => {
      if (writable && retryFocus) {
        const { key, payload } = retryFocus;
        retryFocus = null;
        if (expanded && sameActionTarget(payload, view, schedules) && document.activeElement === row.querySelector('.lsa-disclosure')) {
          const retry = row.querySelector('[data-control="' + CSS.escape(key) + '"]:not(:disabled)');
          if (retry) { retry.focus(); return; }
        }
      }
      if (!focusKey) return;
      const match = [...controls.querySelectorAll('[data-control], [data-field]'), ...legacy.querySelectorAll('[data-control]')]
        .find(el => (el.dataset.control || el.dataset.field) === focusKey &&
          el.dataset.controlRevision === focusRevision && !el.disabled);
      if (match) {
        match.focus({ preventScroll: true });
        if (selection && match.matches('textarea')) match.setSelectionRange(...selection);
      } else row.querySelector('.lsa-disclosure').focus({ preventScroll: true });
    };
    for (const schedule of schedules) {
      const item = node('div', 'lsa-schedule');
      item.append(node('span', '', schedule.title + (schedule.nextRunAtMs != null ? ' · ' + new Date(schedule.nextRunAtMs).toLocaleString() : '')));
      const disable = action('停用定时任务', () => disableSchedule(schedule), 'disable_schedule:' + schedule.id, true, item);
      disable.dataset.controlRevision = String(schedule.revision);
      disable.setAttribute('aria-label', '停用定时任务：' + schedule.title);
      legacy.append(item);
    }
    const openNewGoal = () => ctx.openGoal ? ctx.openGoal() : open();
    if (!g) {
      if (schedules.length && identity && !loginRequired) action('创建目标', openNewGoal, 'new_goal', true);
      restoreControlFocus();
      return;
    }
    const change = (title, actionValue, write = true) => action(title, () => sendControl(view, actionValue), actionValue.action, write);
    const editing = (name, focusSelector) => {
      editor = name;
      editorTarget = name ? decisionTarget(view, name) : null;
      setText(actionError, '');
      paint();
      // Several controls can remain visible together (e.g. pending delivery
      // evidence and a goal amendment). Never guess by DOM order.
      const target = controls.querySelector(focusSelector || '[data-field="' + CSS.escape(name) + '"]');
      (target || row.querySelector('.lsa-disclosure')).focus();
    };
    if (m.desktopDisconnected && owner?.repairChatgptConnection) {
      action('修复连接', () => repairDesktop(view), 'repair_connection', true);
    }
    const unresolved = view.unresolvedDeliveries || [];
    if (unresolved.length) {
      const delivery = unresolved[0];
      if (delivery.messageId) action('查看原回合', () => jump(delivery.messageId), 'delivery');
      else {
        controls.append(node('pre', 'lsa-delivery', delivery.payload?.text || JSON.stringify(delivery.payload)));
        action('查看原会话', () => showExpanded(false, true), 'conversation');
      }
      const field = editingField(view, 'reconcile', '核对依据', '写明核对了哪个原回合，看到什么结果');
      controls.append(field.label);
      for (const [accepted, text] of [[true, '确认已送达并'], [false, '确认未送达并']]) {
        action(text + (m.stopping ? '停止' : '暂停'), () => {
          if (!field.field.value.trim()) { setText(actionError, '填写核对依据后再提交。'); field.field.focus(); return; }
          sendDecision(view, 'reconcile', { action: 'reconcile', deliveryId: delivery.deliveryId, accepted, evidence: field.field.value.trim() });
        }, 'reconcile:' + delivery.deliveryId + ':' + (accepted ? 'delivered' : 'not_delivered'), true);
      }
    } else if (m.manualPrep && g.phase === 'needs_input' && !m.stopping) {
      if (g.mode === 'unattended') change('暂停', { action: 'pause' });
      if (editor !== 'prepare') action('查看检查要求', () => editing('prepare'), 'preparation');
      else {
        controls.append(node('p', 'lsa-control-note', run.manualPreparation));
        const field = editingField(view, 'prepare', '准备检查的核对结果', '核对后写明实际结果');
        controls.append(field.label);
        action('记录通过并继续', () => {
          if (!field.field.value.trim()) { setText(actionError, '填写实际核对结果后再提交。'); field.field.focus(); return; }
          sendControl(view, { action: 'confirm_preparation', evidence: field.field.value.trim() }, 'prepare');
        }, 'confirm_preparation', true);
        action('返回', () => editing('', '[data-control=preparation]'), 'cancel_preparation');
      }
    } else if (!m.stopping && g.phase === 'needs_input') {
      if (run.threadStartRequested && g.thread_id?.startsWith('local:')) action('查看原会话', () => showExpanded(false, true), 'conversation');
      change('核对并继续', { action: 'resume' });
      if (run.verificationDirectory) change('重新检查结果', { action: 'recheck' });
    } else if (g.phase === 'budget_exhausted') {
      if (m.budget) change(m.budget.label, m.budget.action);
    } else if (!m.stopping && !terminal(g) && !['awaiting_acceptance', 'quiescing', 'reconciling'].includes(g.phase)) {
      change(g.mode === 'unattended' ? '暂停' : '继续', { action: g.mode === 'unattended' ? 'pause' : 'resume' });
    }
    if (g.phase === 'awaiting_acceptance' || g.phase === 'completed') {
      const result = view.result || {};
      const hash = result.artifactHash || run.acceptedArtifactHash;
      const resolved = result.messageId || result.links?.length;
      if (resolved) {
        const openResult = action('查看结果', () => result.links?.length > 1 ?
          editing('results', '[data-control^="artifact:"], [data-control=close_results]') : viewResult(result), 'result');
        openResult.classList.add('lsa-primary');
        if (editor === 'results') {
          for (const [index, href] of result.links.entries()) {
            const ref = window.lingerArtifacts?.reference(href);
            if (ref) {
              const name = result.paths?.[index] || ref.name;
              action(name, () => window.lingerArtifacts.preview(ref, document.activeElement),
                'artifact:' + JSON.stringify([name, href]));
            }
          }
          action('返回', () => editing('', '[data-control=result]'), 'close_results');
        }
      } else {
        controls.append(node('p', 'lsa-control-note', (result.summary && result.summary !== m.note ? result.summary + '\n' : '') + '无可跳转的交付记录'));
      }
      if (g.phase === 'awaiting_acceptance' && hash) {
        if (editor === 'accept') {
          const note = node('p', 'lsa-control-note', '确认前请核对当前交付。确认后此目标会标记为完成。');
          note.id = 'linger-goal-accept-note';
          controls.append(note);
          const confirm = action('确认完成此版本', () => sendControl(view, { action: 'accept', artifact_hash: hash }),
            'submit_accept', true);
          const cancel = action('返回', () => editing('', '[data-control=accept]:not(:disabled)'), 'cancel_accept');
          confirm.setAttribute('aria-describedby', note.id);
          cancel.setAttribute('aria-describedby', note.id);
        } else {
          action('确认完成', () => editing('accept', '[data-control=cancel_accept]'), 'accept', true);
        }
        if (editor !== 'repair') action('退回修复', () => editing('repair'), 'return_for_repair', true);
        else {
          const editorBox = node('div', 'lsa-editor-box');
          const field = editingField(view, 'repair', '未通过的检查项和现象', '例如：手机键盘仍遮住搜索按钮');
          const imageKey = decisionDraft(view, 'repair') + '.images';
          const remaining = Math.max(0, Math.min(imageLimit, imageTotalLimit - (view.images?.length || 0)));
          const attach = createAttachControl({
            getListKey: () => imageKey,
            getMax: () => remaining,
            isDisabled: () => busy || freshness !== 'current',
            onError: text => setText(actionError, text),
            textarea: field.field,
            dropTarget: editorBox,
          });
          attach.render();
          editorBox.append(field.label, attach.element);
          controls.append(editorBox);
          action('提交退回', () => {
            const text = field.field.value.trim();
            const imgs = draftImages.get(imageKey) || [];
            if (!text && !imgs.length) { setText(actionError, '填写未通过的检查项、现象或添加图片。'); field.field.focus(); return; }
            sendControl(view, { action: 'return_for_repair', artifact_hash: hash, reason: text || '请参考所附图片修复' }, 'repair', imgs);
          }, 'submit_repair', true);
          action('返回', () => editing('', '[data-control=return_for_repair]:not(:disabled)'), 'cancel_repair');
        }
      }
    }
    if (terminal(g)) {
      action('创建下一个目标', openNewGoal, 'new_goal', true);
    } else if (!m.stopping) {
      if (editor === 'amend') {
        const editorBox = node('div', 'lsa-editor-box');
        const field = editingField(view, 'amend', '补充要求', '写下要补充的内容');
        const imageKey = decisionDraft(view, 'amend') + '.images';
        const remaining = Math.max(0, Math.min(imageLimit, imageTotalLimit - (view.images?.length || 0)));
        const full = () => g.requirement + '\n\n补充要求：' + (field.field.value.trim() || ((draftImages.get(imageKey) || []).length ? '参考所附图片' : ''));
        const validation = node('span', 'lsa-error', byteError(full()));
        const attach = createAttachControl({
          getListKey: () => imageKey,
          getMax: () => remaining,
          isDisabled: () => busy || freshness !== 'current',
          onError: text => setText(validation, text || byteError(full())),
          onChange: () => setText(validation, byteError(full())),
          textarea: field.field,
          dropTarget: editorBox,
        });
        attach.render();
        field.label.append(validation);
        field.field.addEventListener('input', () => setText(validation, byteError(full())));
        editorBox.append(field.label, attach.element);
        controls.append(editorBox);
        action('保存补充要求', () => {
          const text = field.field.value.trim();
          const imgs = draftImages.get(imageKey) || [];
          if (!text && !imgs.length) { setText(validation, '先写下要补充的内容或添加图片。'); field.field.focus(); return; }
          const error = byteError(full());
          if (error) { setText(validation, error); field.field.focus(); return; }
          sendControl(view, { action: 'amend', requirement: full() }, 'amend', imgs);
        }, 'submit_amend', true);
        action('返回', () => editing('', '[data-control=amend]:not(:disabled)'), 'cancel_amend');
      } else {
        action('补充要求', () => editing('amend'), 'amend', true);
      }
      if (editor === 'stop') {
        const note = node('p', 'lsa-control-note', '确认后将收束当前操作并停止这个目标。已保存的进展和记录仍可查看。');
        note.id = 'linger-goal-stop-note';
        controls.append(note);
        const confirm = change('确认停止', { action: 'stop' });
        confirm.classList.add('lsa-danger');
        confirm.setAttribute('aria-describedby', note.id);
        const cancel = action('返回', () => editing('', '[data-control=stop_prompt]:not(:disabled)'), 'cancel_stop');
        cancel.setAttribute('aria-describedby', note.id);
      } else {
        action('停止任务', () => editing('stop', '[data-control=cancel_stop]'), 'stop_prompt', true);
      }
    }
    restoreControlFocus();
  }
  function decisionTarget(view, kind) {
    if (!view) return null;
    const g = view.goal;
    const version = [g.id, g.control_revision];
    if (kind === 'repair' || kind === 'accept') {
      version.push(g.phase, view.result?.artifactHash || view.runtime?.acceptedArtifactHash || '');
    }
    if (kind === 'results') {
      version.push(g.phase, view.result?.artifactHash || view.runtime?.acceptedArtifactHash || '',
        view.result?.links || [], view.result?.paths || []);
    }
    if (kind === 'reconcile') version.push(view.unresolvedDeliveries?.[0]?.deliveryId || '');
    return JSON.stringify(version);
  }
  const decisionDraft = (view, kind) => key(kind + '.' + decisionTarget(view, kind));
  const latestDraft = (view, kind) => key(kind + '.' + view.goal.id + '.latest');
  function editingField(view, kind, title, placeholder) {
    const label = node('label', 'lsa-label', title), field = node('textarea');
    const draft = decisionDraft(view, kind), latest = latestDraft(view, kind);
    field.rows = 2;
    field.dataset.field = kind;
    field.readOnly = busy;
    field.placeholder = placeholder;
    field.value = read(draft) || '';
    field.addEventListener('input', () => {
      if (remember(draft, field.value)) remember(latest, draft);
    });
    label.append(field);
    const prior = read(latest);
    const oldText = !field.value && (typeof prior === 'string' && prior !== draft ? read(prior) : read(key(kind + '.' + view.goal.id)));
    if (oldText) {
      label.append(node('span', 'lsa-control-note', '上一版草稿已保留，请按当前内容填写。'), node('pre', 'lsa-delivery', oldText));
    }
    return { label, field };
  }
  const loadingHistory = '正在加载交付消息…';
  function clearHistoryJump() {
    if (historyJump && actionError.textContent === loadingHistory) {
      delete actionError.dataset.pending;
      setText(actionError, '');
    }
    historyJump = null;
  }
  async function jump(id) {
    const ticket = sessionTicket, account = identity;
    const selector = '[' + (desktop ? 'data-linger-message-id' : 'data-msg-id') + '="' + CSS.escape(id) + '"]';
    let message = document.querySelector(selector);
    if (!message && owner?.loadHistory) {
      if (historyJump?.id === id && historyJump.ticket === ticket && historyJump.account === account) return;
      clearHistoryJump();
      const attempt = { id, ticket, account };
      historyJump = attempt;
      if (!busy) {
        actionError.dataset.pending = 'true';
        setText(actionError, loadingHistory);
      }
      let error;
      try { await withDeadline(() => owner.loadHistory(ctx.sessionId)); }
      catch (failure) { error = failure; }
      if (historyJump !== attempt) return;
      const showStatus = actionError.textContent === loadingHistory;
      clearHistoryJump();
      if (ticket !== sessionTicket || account !== identity || !expanded) return;
      if (current?.result?.messageId !== id && !current?.unresolvedDeliveries?.some(item => item.messageId === id)) return;
      if (error) {
        if (showStatus) setText(actionError, error?.message === 'response_timeout' ?
          '加载交付消息超时，可重试或在原会话核对。' : '暂时无法加载交付消息，可重试或在原会话核对。');
        return;
      }
      message = document.querySelector(selector);
      if (!message && !showStatus) return;
    }
    if (ticket !== sessionTicket || account !== identity) return;
    if (!message) { setText(actionError, '暂时找不到交付消息，可在原会话核对。'); return; }
    showExpanded(false);
    const reduced = matchMedia('(prefers-reduced-motion: reduce)').matches;
    message.scrollIntoView({ block: 'center', behavior: reduced ? 'instant' : 'smooth' });
    message.classList.add('lsa-result-highlight');
    setTimeout(() => message.classList.remove('lsa-result-highlight'), 950);
  }
  function viewResult(result) {
    const link = result.links?.[0] && window.lingerArtifacts?.reference(result.links[0]);
    if (link) return window.lingerArtifacts.preview(link, document.activeElement);
    if (result.messageId) return jump(result.messageId);
    setText(actionError, '暂时无法打开交付物。');
  }

  function sameActionTarget(payload, view, rows) {
    if (payload.action === 'control_schedule') {
      return rows.some(item => item.id === payload.scheduleId && item.revision === payload.expectedRevision);
    }
    const goal = view?.goal;
    if (goal?.id !== payload.goalId || goal.control_revision !== payload.expectedRevision) return false;
    if (payload.action === 'reconcile') return view.unresolvedDeliveries?.[0]?.deliveryId === payload.deliveryId;
    if (['accept', 'return_for_repair'].includes(payload.control?.action)) {
      return goal.phase === 'awaiting_acceptance' &&
        (view.result?.artifactHash || view.runtime?.acceptedArtifactHash) === payload.control.artifact_hash;
    }
    return true;
  }

  function project(data, { includeSchedules = true } = {}) {
    const next = [...(data.goals || [])].reverse().find(view => view.sessionId === ctx.sessionId);
    const cursor = data.executionClient === 'cursor' || next?.goal.account_id === 'cursor-local';
    const nextIdentity = data.available && (cursor || data.accountStatus !== 'signed_out') ? (cursor ? 'cursor-local' : data.accountScope || '') : '';
    const changedIdentity = identity !== nextIdentity;
    if (current?.desktopConnectionPending && !next?.desktopConnectionPending && !busy && actionError) {
      setText(actionError, '');
    }
    if (changedIdentity || next?.goal.id !== current?.goal.id) {
      expanded = false; retryFocus = null; uncertainAction = null; clearHistoryJump(); editor = ''; editorTarget = null; controlKey = ''; goalImageKey = ''; stageBefore = null;
      row?.querySelector('.lsa-disclosure')?.setAttribute('aria-expanded', 'false');
      if (row) row.dataset.expanded = 'false';
      if (body) body.inert = true;
      if (actionError) { delete actionError.dataset.pending; setText(actionError, ''); }
      fullGoal?.setAttribute('aria-expanded', 'false');
      if (fullGoal) setText(fullGoal, '查看完整目标');
    }
    if (changedIdentity) {
      busy = false; pendingCheck = false; intakeError = false;
      goalImageCache.clear();
      // An account may switch away and then back before an old reply arrives.
      // Matching the account string again does not revive that request.
      accountTicket++; checkedLegacy = null;
      capability = null; capabilityTicket++;
    }
    identity = nextIdentity;
    scope = nextIdentity;
    legacyScope = data.legacyAccountScope;
    loginRequired = !cursor && data.requiresLogin === true;
    if (!changedIdentity && next && current?.goal.id === next.goal.id) {
      if (next.goal.control_revision < current.goal.control_revision || Number(next.revision || 0) < Number(current.revision || 0)) return false;
      if (current.goal.requirement_revision === next.goal.requirement_revision && current.report &&
          Number(next.report?.sequence || 0) < Number(current.report.sequence)) next.report = current.report;
    }
    const scopedSchedules = includeSchedules ? data.schedules || [] : changedIdentity ? [] : schedules;
    if (uncertainAction && !sameActionTarget(uncertainAction.payload, next, scopedSchedules)) {
      // The current state invalidates the retry target but does not prove
      // which device acted. Keep the stored request and evidence untouched.
      if (actionError.textContent === uncertainAction.text) setText(actionError, '');
      uncertainAction = null;
    }
    if (editorTarget && ['accept', 'repair', 'amend', 'prepare', 'stop', 'results'].includes(editor) && editorTarget !== decisionTarget(next, editor)) {
      const text = editor === 'accept' ? '交付版本已变化。请核对最新结果后重新确认。' :
        editor === 'results' ? '交付版本已变化。请重新打开最新结果。' :
        editor === 'repair' ? '交付版本已变化。草稿已保留，请查看最新结果。' :
        '任务状态已变化。草稿已保留，请核对后重新操作。';
      editor = ''; editorTarget = null;
      setText(actionError, text);
    }
    current = next;
    schedules = scopedSchedules;
    if (data.concurrency >= 1 && data.concurrency <= 8) {
      concurrencyLimit = data.concurrency;
      if (concurrencySelect && document.activeElement !== concurrencySelect) {
        concurrencySelect.value = String(concurrencyLimit);
      }
    }
    if (changedIdentity) {
      restoreDraft();
      preflight();
    }
    if (desktop) window.dispatchEvent(new CustomEvent('linger-session-autonomy-state', { detail: { ...data, schedules } }));
    return true;
  }
  async function refresh() {
    if (!ctx.sessionId || (!desktop && !owner) || !connected) return;
    if (inFlight) return inFlight;
    const token = ++readTicket, session = ctx.sessionId;
    const apply = async () => {
      try {
        const data = await timedRequest({ action: 'status', sessionId: session });
        if (token !== readTicket || !connected) return;
        if (!data.available) throw Error(data.error || '状态暂未同步');
        if (project(data)) freshness = 'current';
        paint();
        recoverLegacyRegistration();
      } catch {
        if (token === readTicket) { freshness = 'offline'; paint(); }
      } finally {
        if (token === readTicket) inFlight = null;
      }
    };
    inFlight = apply();
    return inFlight;
  }
  async function preflight() {
    if (!ctx.sessionId || !opened || !connected || !identity) return;
    const token = ++capabilityTicket;
    const session = ctx.sessionId, account = identity;
    const current = () => token === capabilityTicket && account === identity && opened && connected;
    try {
      const next = await timedRequest({ action: 'preflight', sessionId: session });
      if (!current() || next.sessionId !== session) return;
      capability = next;
    } catch {
      if (!current()) return;
      capability = { mode: 'inspection_pending' };
    }
    paintForm();
  }
  function setContext(next = {}) {
    mount();
    if ((ctx.sessionId || '') === (next.sessionId || '')) { ctx = { ...ctx, ...next }; return; }
    ctx = next;
    sessionTicket++; readTicket++; capabilityTicket++; inFlight = null;
    current = null; schedules = []; scope = ''; identity = ''; loginRequired = false;
    capability = null; lastSignal = ''; controlKey = ''; freshness = connected ? 'syncing' : 'offline';
    busy = false; pendingCheck = false; intakeError = false; uncertainAction = null; editor = ''; editorTarget = null; stageBefore = null;
    legacyScope = checkedLegacy = null;
    if (row) { showExpanded(false); delete actionError.dataset.pending; setText(actionError, ''); }
    expanded = false;
    if (row) {
      row.dataset.expanded = 'false';
      row.querySelector('.lsa-disclosure').setAttribute('aria-expanded', 'false');
    }
    if (body) body.inert = true;
    restoreDraft(); paint(); refresh();
    if (opened) preflight();
  }
  function setConnected(value) {
    if (connected === value) return;
    connected = value;
    readTicket++; capabilityTicket++; inFlight = null;
    capability = null;
    freshness = value ? 'syncing' : 'offline';
    paint();
    if (value) {
      refresh();
      // A goal sheet may have opened offline or lost a capability request.
      // Refreshing the goal alone cannot enable its registration controls.
      preflight();
    }
  }
  async function open(options = {}) {
    mount();
    if (!panel) return;
    const attempt = ++openTicket;
    const stillOpen = () => opened && attempt === openTicket;
    opened = true; onRegistered = options.onRegistered;
    if (!ctx.sessionId) {
      const contextTicket = sessionTicket;
      const next = owner?.context?.() || (desktop ? await window.__TAURI_INTERNALS__.invoke('dev_team_conversation_context') : {});
      if (!stillOpen() || contextTicket !== sessionTicket) return;
      setContext(next);
    }
    const contextTicket = sessionTicket;
    const stillCurrent = () => stillOpen() && contextTicket === sessionTicket;
    restoreDraft(); paintForm();
    await Promise.all([refresh(), preflight()]);
    if (!stillCurrent()) return;
    await recoverLegacyRegistration();
    if (stillCurrent() && options.focus !== false) field.focus();
  }
  function close() {
    opened = false; openTicket++; capability = null; capabilityTicket++; paintForm();
  }
  function bindPhone(nextOwner) {
    if (desktop) return;
    owner = nextOwner;
    opened = false; onRegistered = null;
    setContext({});
    connected = navigator.onLine;
    row?.remove(); panel?.remove(); madeFor = null;
    if (!owner) return;
    owner.signal?.addEventListener('abort', () => { if (owner === nextOwner) bindPhone(null); }, { once: true });
    setContext(owner.context());
  }

  async function recoverLegacyRegistration() {
    if ((!opened && !current) || !scope || freshness !== 'current' || busy || read(key('registration'))) return;
    const scopeKey = owner?.scope || 'desktop';
    const candidates = [[
      'linger.session-autonomy.pending.' + scopeKey + '.' + ctx.sessionId, localStorage,
    ]];
    if (legacyScope && legacyScope !== identity) candidates.push([key('registration', ctx.sessionId, legacyScope), owner?.storage || localStorage]);
    const source = candidates.map(([name, storage]) => ({ name, storage, pending: read(name, storage) })).find(({ pending }) => {
      return pending?.action === 'enroll' && pending.sessionId === ctx.sessionId && typeof pending.operationId === 'string';
    });
    if (!source) return;
    const { pending, name, storage } = source, account = identity, ticket = sessionTicket, oldOwner = owner;
    const accountVersion = accountTicket;
    const currentScope = () => ticket === sessionTicket && accountVersion === accountTicket &&
      account === identity && oldOwner === owner;
    const attempt = JSON.stringify([name, pending.operationId, account]);
    if (checkedLegacy === attempt) return;
    checkedLegacy = attempt;
    const active = () => currentScope() && (opened || current) && !busy && !read(key('registration'));
    try {
      const checked = await timedRequest({ action: 'registration', sessionId: pending.sessionId,
        operationId: pending.operationId, accountScope: account });
      if (!active()) return;
      if (!checked.available) {
        // The receipt is still unverified. Let the next successful status
        // refresh retry this lookup without sending the saved enrollment.
        if (checkedLegacy === attempt) checkedLegacy = null;
        return;
      }
      if (checked.accountScope !== account) return;
      if (checked.registrationGoalId) {
        remember(name, null, storage);
        project(checked); paint();
        if (opened) onRegistered?.();
        return;
      }
      const sameOwner = pending.accountScope === account || !pending.accountScope && account === 'cursor-local';
      if (sameOwner && remember(key('registration'), { ...pending, accountScope: account })) {
        remember(name, null, storage);
        restoreDraft(); paintForm();
        return;
      }
    } catch {
      if (currentScope() && checkedLegacy === attempt) checkedLegacy = null;
      return;
    }
    if (active() && !field.value) setText(formError, '旧版登记尚无法核实原账号，原记录已保留。');
  }

  async function register() {
    if (!opened || !ctx.sessionId || submit.disabled || busy || pendingCheck) return;
    const ticket = sessionTicket, account = identity, accountVersion = accountTicket, oldOwner = owner;
    const alive = () => ticket === sessionTicket && accountVersion === accountTicket &&
      account === identity && oldOwner === owner;
    const record = key('registration'), draft = key('draft');
    let payload = read(record);
    const chosenImages = payload ? pendingImages.get(payload.operationId) || [] : draftImages.get(draft) || [];
    const rawText = payload?.requirement || field.value.trim();
    if (!rawText && !chosenImages.length) { setText(formError, '请写下最终目标或添加图片。'); field.focus(); return; }
    const text = rawText || '参考所附图片完成任务';
    const validation = byteError(text);
    if (validation) { setText(formError, validation); field.focus(); return; }
    if (!payload && current && !terminal(current.goal)) return;
    const submittedImages = chosenImages.slice();
    if (!payload) {
      const id = operationId();
      payload = { action: 'enroll', operationId: id, sessionId: ctx.sessionId,
        accountScope: account, requirement: text, previousGoalId: current?.goal.id || null };
      if (submittedImages.length) {
        payload.imageCount = submittedImages.length;
        payload.imageSignature = imageDigest(submittedImages);
        pendingImages.set(id, submittedImages);
      }
      if (!remember(record, payload)) {
        pendingImages.delete(id);
        setText(formError, '当前浏览器无法保存登记草稿。');
        return;
      }
    } else { pendingCheck = true; }
    const submittedDraft = read(draft);
    const ownsRecord = () => read(record)?.operationId === payload.operationId;
    const forgetRecord = () => {
      pendingImages.delete(payload.operationId);
      return ownsRecord() && remember(record, null);
    };
    busy = true; setText(formError, ''); paintForm();
    const finish = data => {
      if (!alive()) return;
      readTicket++; inFlight = null;
      project(data);
      if (!alive()) { paint(); return; }
      // An earlier receipt cannot clear a newer registration or goal
      // draft written by another view while the request was in flight.
      if (forgetRecord() && typeof submittedDraft === 'string' &&
          (submittedDraft.trim() === text || (!submittedDraft.trim() && submittedImages.length > 0)) &&
          read(draft) === submittedDraft) {
        remember(draft, null);
      }
      if (submittedImages.length && draftImages.get(draft)?.length === submittedImages.length &&
          JSON.stringify(imageDigest(draftImages.get(draft))) === JSON.stringify(imageDigest(submittedImages))) {
        draftImages.delete(draft);
      }
      restoreDraft(); paint();
      if (opened) onRegistered?.();
    };
    try {
      if (pendingCheck) {
        const checked = await timedRequest({ action: 'registration', sessionId: payload.sessionId, operationId: payload.operationId, accountScope: account });
        if (!alive() || !connected || freshness !== 'current') return;
        if (!checked.available) throw Error('registration_not_confirmed');
        project(checked);
        if (!alive()) { paint(); return; }
        if (checked.registrationGoalId) { finish(checked); return; }
        if (!ownsRecord()) { restoreDraft(); paintForm(); return; }
        if (payload.accountScope !== account || payload.sessionId !== ctx.sessionId) throw Error('autonomy_registration_scope_changed');
        if (payload.imageCount > 0 && !pendingImages.has(payload.operationId)) {
          forgetRecord();
          if (read(draft) == null && text) remember(draft, text);
          restoreDraft();
          setText(formError, '上次登记未确认且页面已刷新，请重新添加图片后再提交。');
          return;
        }
      }
      const imagesToSend = pendingImages.get(payload.operationId) || [];
      const { imageCount: _imageCount, imageSignature: _imageSignature, ...basePayload } = payload;
      const wirePayload = imagesToSend.length
        ? { ...basePayload, images: payloadImages(imagesToSend) }
        : basePayload;
      const result = await timedRequest(wirePayload);
      if (result.registrationGoalId) finish(result);
      else throw Error('registration_not_confirmed');
    } catch (error) {
      if (!alive()) return;
      if (error?.code === 'autonomy_registration_rejected' || error?.deliveryRejected) {
        if (forgetRecord() && read(draft) == null) remember(draft, rawText);
        intakeError = true;
        restoreDraft();
        setText(formError, message(error) === 'autonomy_goal_account_changed' ? '此会话的执行账号与当前账号不同，草稿已保留。' : errorText(error));
      }
      else if (message(error) === 'autonomy_registration_scope_changed') setText(formError, errorText(error));
      else setText(formError, '登记尚未确认，目标草稿已保留。');
    } finally {
      if (alive()) { busy = false; pendingCheck = false; paint(); refresh(); }
    }
  }
  async function repairDesktop(view) {
    const session = sessionTicket, account = accountTicket, revision = view.goal.control_revision;
    const same = () => session === sessionTicket && account === accountTicket;
    const active = () => same() && connected && freshness === 'current' && current?.goal.id === view.goal.id
      && current.goal.control_revision === revision && model(current).desktopDisconnected;
    if (busy || !active()) return;
    const progress = text => {
      if (!same()) return;
      actionError.dataset.pending = 'true';
      setText(actionError, text);
    };
    busy = true;
    progress('正在检查 ChatGPT 连接…');
    paint();
    let result = '';
    try {
      if (!await owner.repairChatgptConnection(view.sessionId, active, progress) || !active()) return;
      progress('连接已恢复，正在重新核对原任务…');
      const retry = await timedRequest({ action: 'retry_desktop_connection', sessionId: view.sessionId,
        goalId: view.goal.id, expectedRevision: revision });
      if (active()) window.lingerInteractions?.notify(
        retry.queued ? '连接已恢复，正在核对原任务。' : '连接已恢复，正在刷新任务状态。',
        'success', { confirmed: true, surface: row });
    } catch (error) {
      if (active()) result = message(error) === 'response_timeout'
        ? '连接已恢复，任务状态尚未同步。后台会自动重试。'
        : message(error) || '暂时无法确认修复结果，请重新检查连接。';
    } finally {
      if (same()) {
        busy = false;
        delete actionError.dataset.pending;
        setText(actionError, active() ? result : '');
        paint();
        await refresh();
      }
    }
  }
  function sendControl(view, control, kind = control.action, images = []) {
    return sendDecision(view, kind, { action: 'control', control }, images);
  }
  function sendDecision(view, kind, body, images = []) {
    const target = decisionTarget(view, kind);
    if (target !== decisionTarget(current, kind) || (editor === kind && editorTarget !== target)) return;
    const request = { ...body, goalId: view.goal.id, expectedRevision: view.goal.control_revision };
    const imageSig = images.length ? imageDigest(images) : null;
    const signature = JSON.stringify(imageSig ? { ...request, imageSignature: imageSig } : request);
    const opKey = key('decision.' + kind + '.' + target);
    const stored = read(opKey);
    const payload = stored && stored.signature === signature ? stored.payload : { ...request, operationId: operationId() };
    if (!remember(opKey, { signature, payload })) {
      setText(actionError, '当前浏览器无法保存任务操作，未发送请求。');
      return;
    }
    const wirePayload = images.length ? { ...payload, images: payloadImages(images) } : payload;
    if (images.length) decisionImageOps.set(payload.operationId, images.slice());
    const draft = decisionDraft(view, kind);
    const imageKey = images.length ? draft + '.images' : null;
    mutate(wirePayload, { opKey, draft, draftValue: read(draft), imageKey, imageSignature: imageSig, latest: latestDraft(view, kind) });
  }
  function disableSchedule(schedule) {
    if (busy || !connected || freshness !== 'current' || !identity) return;
    const stored = schedules.find(value => value.id === schedule.id && value.revision === schedule.revision);
    if (!stored) return;
    const opKey = key('schedule.disable.' + JSON.stringify([schedule.id, schedule.revision]));
    const id = read(opKey) || operationId();
    if (!remember(opKey, id)) {
      setText(actionError, '当前浏览器无法保存定时任务操作，未发送停用请求。');
      return;
    }
    return mutate({
      action: 'control_schedule', operationId: id, scheduleId: schedule.id,
      expectedRevision: schedule.revision, enabled: false, archived: false,
    }, { opKey, schedule });
  }
  async function mutate(payload, saved) {
    if (busy || !connected || freshness !== 'current') return;
    const ticket = sessionTicket, account = identity, accountVersion = accountTicket;
    const alive = () => ticket === sessionTicket && accountVersion === accountTicket && account === identity;
    const forgetOperation = () => {
      if (!saved) return;
      const record = read(saved.opKey);
      if ((saved.schedule ? record : record?.payload?.operationId) === payload.operationId) {
        remember(saved.opKey, null);
      }
    };
    const active = document.activeElement;
    const buttonKey = (controls.contains(active) || legacy.contains(active)) && active.dataset.control;
    retryFocus = null; uncertainAction = null;
    busy = true; actionError.dataset.pending = 'true';
    setText(actionError, saved?.schedule ? '正在停用定时任务…' : '正在提交操作…');
    paint();
    try {
      const data = await timedRequest(payload);
      if (!alive()) return;
      if (saved?.schedule) {
        const receipt = data?.schedules?.find?.(value => value.id === saved.schedule.id);
        const revision = Number(receipt?.revision);
        if (receipt?.enabled !== false || !Number.isSafeInteger(revision) || revision <= Number(saved.schedule.revision)) {
          throw Error('schedule_disable_not_confirmed');
        }
        // This reply lists all schedules for the account, not just the shown
        // session. Apply only the acknowledged change to our current scope.
        schedules = schedules.filter(value => value.id !== receipt.id || Number(value.revision) > revision);
      } else {
        const confirmed = data?.available && Array.isArray(data.goals)
          ? data.goals.find(view => view.sessionId === ctx.sessionId && view.goal?.id === payload.goalId) : null;
        const responseScope = confirmed?.goal.account_id === 'cursor-local' ? 'cursor-local' : data?.accountScope;
        const revision = Number(confirmed?.goal.control_revision);
        if (responseScope !== account || !Number.isSafeInteger(revision) || revision <= payload.expectedRevision) {
          throw Error('decision_not_confirmed');
        }
      }
      forgetOperation();
      decisionImageOps.delete(payload.operationId);
      // The receipt covers only the evidence captured before sending. Do
      // not delete a newer draft that another view saved during the wait.
      if (saved?.draft && read(saved.draft) === saved.draftValue) {
        remember(saved.draft, null);
        if (saved.latest && read(saved.latest) === saved.draft) remember(saved.latest, null);
      }
      if (saved?.imageKey && saved.imageSignature &&
          JSON.stringify(imageDigest(draftImages.get(saved.imageKey) || [])) === JSON.stringify(saved.imageSignature)) {
        draftImages.delete(saved.imageKey);
      }
      if (!saved?.schedule) { editor = ''; editorTarget = null; }
      setText(actionError, '');
      // A control snapshot is account-wide. Only status/registration reads
      // for this session replace its schedule list.
      if (data?.available) project(data, { includeSchedules: false });
    } catch (error) {
      if (!alive()) return;
      const rejected = definite(error);
      if (rejected) { forgetOperation(); decisionImageOps.delete(payload.operationId); }
      const sameTarget = sameActionTarget(payload, current, schedules);
      // Disabled controls moved focus to the disclosure. Give it back only
      // if the user stayed there and the refreshed operation still matches.
      if (sameTarget && buttonKey && expanded && document.activeElement === row.querySelector('.lsa-disclosure')) {
        retryFocus = { key: buttonKey, payload };
      }
      const message = rejected ? errorText(error) : saved?.schedule ? '停用尚未确认，可重试核对。' :
        '操作尚未确认。草稿已保留，可重试核对。';
      if (!rejected && sameTarget) uncertainAction = { payload, text: message };
      setText(actionError, rejected || sameTarget ? message : '');

    } finally {
      if (alive()) {
        busy = false; delete actionError.dataset.pending;
        readTicket++; inFlight = null;
        freshness = connected ? 'syncing' : 'offline';
        paint(); refresh();
      }
    }
  }
  function revision(signal) {
    const next = JSON.stringify(signal);
    if (next === lastSignal) return;
    lastSignal = next;
    if (inFlight) { readTicket++; inFlight = null; }
    refresh();
  }
  window.addEventListener('linger-autonomy-frame', event => {
    if (!desktop && owner) setContext(owner.context());
    const session = event.detail?.sessions?.find(s => s.id === ctx.sessionId);
    if (session) revision([session.sessionAutonomyRevision, session.sessionAutonomyVisible, session.sessionAutonomyTodo]);
  });
  if (desktop && window.__TAURI_INTERNALS__.transformCallback) {
    const handler = window.__TAURI_INTERNALS__.transformCallback(event => revision(event.payload?.[ctx.sessionId] || null));
    window.__TAURI_INTERNALS__.invoke('plugin:event|listen', { event: 'session-autonomy:changed', target: { kind: 'Any' }, handler }).catch(() => {});
  }
  window.addEventListener('offline', () => setConnected(false));
  window.addEventListener('online', () => setConnected(true));
  window.visualViewport?.addEventListener('resize', measureViewport);
  window.addEventListener('resize', measureViewport);
  document.addEventListener('visibilitychange', () => { if (!document.hidden) refresh(); });
  setInterval(() => { if (!document.hidden) refresh(); }, 3000);
  new MutationObserver(() => {
    if ((desktop || owner) && (!madeFor?.isConnected || !row?.isConnected || !panel?.isConnected)) mount();
  }).observe(document.documentElement, { childList: true, subtree: true });
  window.lingerSessionAutonomy = { open, close, refresh, bindPhone, setContext, setConnected,
    reveal: () => !read(key('registration')) && (schedules.length > 0 || !!current && !terminal(current.goal)) &&
      showExpanded(true, true) };
  if (desktop) mount();
  else if (window.lingerSessionAutonomyPhoneBinding) bindPhone(window.lingerSessionAutonomyPhoneBinding);
})();
