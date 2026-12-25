// Public model-picker props and conversation links, shared by both clients.
(() => {
  const visible = node => !!node && node.getBoundingClientRect().width > 0 && node.getBoundingClientRect().height > 0;
  const editor = () => Array.from(document.querySelectorAll('[contenteditable="true"]')).find(visible);
  // Scope the control to the composer, not another conversation in the sidebar.
  const stopButtons = root => [...new Set([
    ...root.querySelectorAll('button[data-testid="input-cancel-button"]'),
    ...root.querySelectorAll('button[aria-label="Stop execution"]'),
  ])];
  const inComposer = node => !node.closest('[data-testid="conversation-row-sidebar"], [data-testid="conversation-list-sidebar"]');
  const busy = () => stopButtons(document).some(node => visible(node) && inComposer(node));
  const stopControls = root => stopButtons(root).filter(node =>
    visible(node) && inComposer(node) && !node.matches(':disabled, [aria-disabled="true"]') &&
    !node.closest('[inert], [aria-hidden="true"]') &&
    (typeof getComputedStyle !== 'function' || getComputedStyle(node).visibility === 'visible'));
  const thread = () => /^\/c\/([a-f0-9-]{36})(?:\/|$)/i.exec(location.pathname)?.[1] || '';
  const stopIntent = Symbol.for('linger.antigravity.stop');
  const stopInspection = Symbol.for('linger.antigravity.stopInspection');
  const stopProjection = Symbol.for('linger.antigravity.stopProjection');
  const stopDocument = Symbol.for('linger.antigravity.stopDocument');
  const stopDocumentKey = 'linger.antigravity.stopDocument';
  const activeStopDocument = () => {
    const id = document[stopDocument]?.id;
    return id && sessionStorage.getItem(stopDocumentKey) === id ? id : null;
  };
  const ensureStopDocument = () => {
    if (!document[stopDocument] || typeof document[stopDocument] === 'string') {
      const state = document[stopDocument] = { id: null };
      const activate = () => {
        const id = crypto.randomUUID();
        sessionStorage.setItem(stopDocumentKey, id);
        state.id = id;
      };
      window.addEventListener('pagehide', event => {
        if (!event.isTrusted) return;
        state.id = null;
        delete document[stopIntent];
        delete document[stopInspection];
      });
      // History navigation can restore this same Document and its old tokens.
      window.addEventListener('pageshow', event => {
        if (event.isTrusted && event.persisted) activate();
      });
      activate();
    }
    return activeStopDocument();
  };
  const workflowInputs = Symbol.for('linger.antigravity.workflowInputs');
  const workflowInputTokens = () => document[workflowInputs] ??= new WeakMap();
  const stopSlot = target => target.inspectOnly ? stopInspection : stopIntent;
  const conversationViews = () => Array.from(document.querySelectorAll('[data-testid="conversation-view"]')).filter(visible);
  const userMessages = view => Array.from(view.querySelectorAll('[data-testid="user-message-content"]'));
  const renderedUserStep = row => {
    const container = row?.closest?.('[data-testid="user-message"][data-step-index]');
    if (!container) return null;
    let fiber = row[Object.keys(row).find(key => key.startsWith('__reactFiber'))];
    for (let depth = 0; fiber && fiber.stateNode !== container && depth < 24; depth++, fiber = fiber.return) {
      const step = fiber.memoizedProps?.userStep;
      if (step?.step?.case === 'userInput') return { step, index: container.getAttribute('data-step-index') };
    }
    return null;
  };
  const renderedInput = (row, currentThread = thread()) => {
    const rendered = renderedUserStep(row);
    const source = rendered?.step.metadata?.sourceTrajectoryStepInfo;
    const timestamp = rendered?.step.metadata?.createdAt;
    // The optimistic user step has no cascadeId. Only the native step can
    // corroborate the trajectory position written to the transcript.
    if (!source || source.cascadeId !== currentThread || !source.trajectoryId ||
        !Number.isSafeInteger(source.stepIndex) || source.stepIndex < 0 ||
        rendered.index !== String(source.stepIndex) || timestamp?.seconds == null) return null;
    const createdAtSeconds = Number(timestamp.seconds);
    const nanos = timestamp.nanos ?? 0;
    if (!Number.isSafeInteger(createdAtSeconds) || !Number.isInteger(nanos) || nanos < 0 || nanos >= 1e9) return null;
    return { position: { stepIndex: source.stepIndex, createdAtSeconds }, trajectoryId: source.trajectoryId, nanos };
  };
  const samePosition = (a, b) => Boolean(a && b && a.stepIndex === b.stepIndex && a.createdAtSeconds === b.createdAtSeconds);
  const sameNativeInput = (a, b) => a === b || Boolean(a && b && samePosition(a.position, b.position) &&
    a.trajectoryId === b.trajectoryId && a.nanos === b.nanos);
  const stopTarget = ({ threadId, expectedClientAccount, lastInput }) => {
    const account = accountIdentity()?.key;
    if (!threadId || thread() !== threadId ||
        !account || (expectedClientAccount && account !== expectedClientAccount)) return null;
    const views = conversationViews();
    if (views.length !== 1) return null;
    const view = views[0];
    const controls = stopControls(view);
    const users = userMessages(view);
    if (typeof lastInput !== 'string' || !users.length ||
        (users.at(-1).innerText || '').trim() !== lastInput.trim()) return null;
    return { account, threadId, view, users, nativeInput: renderedInput(users.at(-1), threadId),
      control: controls.length === 1 ? controls[0] : null, busy: busy() };
  };
  const stopLegacy = ({ threadId, expectedClientAccount }) => {
    if (!threadId || thread() !== threadId ||
        (expectedClientAccount && accountIdentity()?.key !== expectedClientAccount)) return false;
    const views = conversationViews();
    if (views.length !== 1) return false;
    const controls = stopControls(views[0]);
    if (controls.length !== 1) return false;
    controls[0].click();
    return true;
  };
  const stopView = (current, token) => ({ ...current, token, texts: current.users.map(row => row.innerText) });
  const sameStopContext = (saved, current) => saved && current &&
    saved.account === current.account && saved.threadId === current.threadId && saved.view === current.view;
  const sameStopRows = (saved, current, length) => saved.users.slice(0, length).every((row, i) =>
    row === current.users[i] && row.innerText === saved.texts[i]);
  const sameStopView = (saved, token, current) => saved?.token === token && sameStopContext(saved, current) &&
    sameNativeInput(saved.nativeInput, current.nativeInput) && saved.users.length === current.users.length &&
    sameStopRows(saved, current, saved.users.length);
  const matchesStopInput = (target, current) => {
    // Separate trajectories can share both an input index and a log timestamp.
    if (target.pageInput) return sameNativeInput(target.pageInput, current.nativeInput) &&
      current.users.filter(row => sameNativeInput(renderedInput(row, current.threadId), target.pageInput)).length === 1;
    if (!target.workflowToken) return false;
    const saved = workflowInputTokens().get(current.users.at(-1));
    return saved?.token === target.workflowToken && sameNativeInput(saved.nativeInput, current.nativeInput);
  };
  const captureStopTarget = target => {
    const current = stopTarget(target);
    if (!target.pageInput || !current || !matchesStopInput(target, current)) return null;
    const saved = document[stopProjection];
    const token = saved?.input === target.input && sameStopView(saved, saved.token, current) ? saved.token : target.token;
    document[stopProjection] = { ...stopView(current, token), input: target.input };
    return { token, nativeInput: current.nativeInput, account: current.account };
  };
  const armStop = target => {
    const current = stopTarget(target);
    if (!current) return null;
    const documentId = ensureStopDocument();
    if (!documentId || target.documentId && target.documentId !== documentId) return null;
    const originalView = !target.pageInput && target.inspectOnly && target.previousToken &&
      sameStopView(document[stopIntent], target.previousToken, current);
    if (!matchesStopInput(target, current) && !originalView) return null;
    document[stopSlot(target)] = stopView(current, target.token);
    return { busy: current.busy, armed: Boolean(current.control && current.users.length),
      documentId, nativeInput: current.nativeInput };
  };
  const stopArmed = target => {
    // The tab's generation also revokes evaluations from a document kept in
    // the back/forward cache after a reload or navigation.
    if (!target.documentId || activeStopDocument() !== target.documentId) return false;
    const current = stopTarget(target);
    const original = document[stopIntent];
    const observed = document[stopSlot(target)];
    // Receipt checks use a separate view snapshot. A renewed request can
    // consume the original token only while this document proves it never clicked.
    const token = target.inspectOnly ? target.resumeToken : target.token;
    if (!token || !sameStopView(original, token, current) || original.clicked ||
        !matchesStopInput(target, current) ||
        (target.projectionToken && !sameStopView(document[stopProjection], target.projectionToken, current)) ||
        (target.inspectOnly && !sameStopView(observed, target.token, current)) ||
        !current.control || current.control !== observed.control)
      return false;
    original.clicked = true;
    current.control.click();
    return true;
  };
  const stoppedView = target => {
    const documentId = activeStopDocument();
    if (!documentId || target.documentId && target.documentId !== documentId) return false;
    const current = stopTarget(target);
    return Boolean(sameStopView(document[stopSlot(target)], target.token, current) && !current.busy);
  };
  // Runtime checks must work even when the model picker has not mounted.
  const status = expected => {
    if (expected && accountIdentity()?.key !== expected) throw Error('Antigravity 登录身份已变化');
    return { threadId: thread(), busy: busy(), draft: editor()?.innerText || '' };
  };
  // Only the native input notification is authoritative. A past response may
  // quote a quota error and must never block this composer.
  const sendFailure = target => {
    // A rejection is definite only while this exact prompt remains in its
    // intended composer. Navigation must not borrow another chat's error.
    if (target && ((editor()?.innerText || '').trim() !== String(target.text || '').trim() ||
      (target.threadId ? thread() !== target.threadId : location.pathname !== '/' ||
        new URL(location.href).searchParams.get('section') !== target.expectedSection))) return '';
    const card = document.querySelector('[data-testid="input-box-notification-card"]');
    if (visible(card) && /Insufficient AI Credits/i.test(card.innerText || '')) {
      return 'Antigravity 当前模型额度不足，消息未发送；请切换有可用额度的模型后重试，或等待额度恢复。';
    }
    return '';
  };
  // The native model button's aria-label is localized. Prefer the stable
  // test ID used by current Antigravity; retain legacy English and Chinese.
  const modelTrigger = () => document.querySelector('button[data-testid="model-selector-trigger"]')
    || document.querySelector('button[aria-label^="Select model"]')
    || document.querySelector('button[aria-label^="选择模型"]')
    || document.querySelector('button[aria-label^="選擇模型"]');
  const picker = (withUserStatus = false) => {
    const button = modelTrigger();
    let fiber = button?.[Object.keys(button).find(key => key.startsWith('__reactFiber'))];
    for (let depth = 0; fiber && depth < 40; depth++, fiber = fiber.return) {
      const props = fiber.memoizedProps;
      // Recent builds put model controls in a wrapper without userStatus.
      // For identity use the nearest picker that actually owns userStatus.
      if (Array.isArray(props?.modelOptions) && typeof props.setSelectedModel === 'function' &&
          (!withUserStatus || Object.hasOwn(props, 'userStatus'))) return props;
    }
    if (withUserStatus) return null;
    throw Error('Antigravity 模型控件尚未就绪');
  };
  const accountIdentity = () => {
    const status = picker(true)?.userStatus;
    const user = status?.userInfo || status?.user || status?.account || status;
    const clean = value => typeof value === 'string' ? value.trim() : '';
    const email = clean(user?.email || user?.userEmail || status?.email);
    const id = clean(user?.userId || user?.accountId || status?.userId);
    const organization = clean(user?.organizationId || status?.organizationId);
    if ((!email.includes('@') && !id) || status?.isAuthenticated === false) return null;
    return { key: JSON.stringify([id || email.toLowerCase(), organization || null]),
      label: email.includes('@') ? email : 'Google · ' + id.slice(-8) };
  };
  const models = () => {
    const props = picker();
    const rows = props.modelOptions.filter(row => typeof row.label === 'string' && row.value != null).map(row => {
      const remaining = row.quotaInfo?.remainingFraction;
      const seconds = row.quotaInfo?.resetTime?.seconds;
      const resetsAt = seconds == null ? null : Number(seconds);
      return { id: String(row.value), name: row.label, label: row.label, disabled: !!row.disabled,
        modelId: typeof row.modelId === "string" ? row.modelId : null,
        usedPercent: typeof remaining === 'number' && remaining >= 0 && remaining <= 1 ? (1 - remaining) * 100 : null,
        resetsAt: Number.isFinite(resetsAt) && resetsAt > 0 ? resetsAt : null };
    });
    return { ok: true, engine: 'antigravity', threadId: thread(), busy: busy(),
      model: props.selectedModel?.value == null ? '' : String(props.selectedModel.value),
      modelLabel: props.selectedModel?.label || '', models: rows,
      plan: props.userStatus?.userTier?.name || props.userStatus?.planStatus?.planInfo?.planName || '', updatedAt: Date.now() };
  };
  const quota = async request => {
    const currentIdentity = request?.displayOnly ? accountIdentity()?.key : request?.identity;
    if (request?.displayOnly && !currentIdentity) throw Error('Antigravity 当前登录身份无法核验');
    if (request?.identity && accountIdentity()?.key !== request.identity) throw Error('Antigravity 登录身份已变化');
    const snapshot = models();
    // Some supported native layouts expose only model-level quota in the
    // model picker. Preserve that real read as a display fallback, never use
    // it as a substitute for shared windows in model-routing decisions.
    const modelOnly = reason => {
      if (request?.identity && !request.displayOnly) throw Error(reason);
      if (currentIdentity && accountIdentity()?.key !== currentIdentity) throw Error('Antigravity 登录身份已变化');
      if (!snapshot.models.some(row => Number.isFinite(row.usedPercent))) throw Error(reason);
      const selected = snapshot.models.find(row => row.id === snapshot.model);
      return { ...snapshot, email: accountIdentity()?.label || '', usedPercent: Number.isFinite(selected?.usedPercent) ? selected.usedPercent : null,
        quotaNote: '共享额度未返回，仅显示原生模型余量', updatedAt: Date.now() };
    };
    const props = picker();
    const modelId = props.selectedModel?.modelId || '';
    const trigger = modelTrigger();
    let fiber = trigger?.[Object.keys(trigger).find(key => key.startsWith('__reactFiber'))];
    let service;
    for (let depth = 0; fiber && !service && depth < 90; depth++, fiber = fiber.return) {
      for (let context = fiber.dependencies?.firstContext; context; context = context.next) {
        const cloud = context.memoizedValue?.core?.cloudCodeService;
        if (typeof cloud?.retrieveUserQuotaSummary === 'function') { service = cloud; break; }
      }
    }
    if (!service) return modelOnly('原生 Usage 服务尚未就绪');
    let response;
    try { ({ response } = await service.retrieveUserQuotaSummary()); }
    catch (_) { return modelOnly('原生 Usage 服务暂不可用'); }
    if (!Array.isArray(response?.groups)) return modelOnly('原生 Usage 暂未返回共享额度');
    const parseExactWindowMins = value => {
      const text = String(value || '').trim().toLowerCase();
      if (!text) return null;
      if (text === 'daily') return 1440;
      if (text === 'weekly') return 10080;
      if (text === 'monthly') return 43200;
      const match = /^(\d+)\s*(m|min|mins|minute|minutes|h|hr|hrs|hour|hours|d|day|days|w|week|weeks)$/.exec(text);
      if (!match) return null;
      const count = Number(match[1]);
      if (!Number.isFinite(count) || count <= 0) return null;
      const unit = match[2][0];
      return unit === 'm' ? count : unit === 'h' ? count * 60 : unit === 'd' ? count * 1440 : count * 10080;
    };
    const parseWindowMins = (window, id) => {
      const direct = parseExactWindowMins(window);
      if (direct != null) return direct;
      const suffix = String(id || '').trim().split(/[-_]/).pop();
      return parseExactWindowMins(suffix);
    };
    const pickNearestWindow = windows => {
      let best = null;
      windows.forEach((entry, index) => {
        if (!entry || !Number.isFinite(entry.usedPercent)) return;
        const mins = Number.isFinite(entry.windowDurationMins) && entry.windowDurationMins > 0 ? entry.windowDurationMins : Infinity;
        const reset = Number.isFinite(entry.resetsAt) && entry.resetsAt > 0 ? entry.resetsAt : Infinity;
        if (!best
          || mins < best.mins
          || (mins === best.mins && reset < best.reset)
          || (mins === best.mins && reset === best.reset && index < best.index)) {
          best = { entry, mins, reset, index };
        }
      });
      return best ? best.entry : null;
    };
    const usageGroups = response.groups.flatMap(group => {
      if (typeof group?.displayName !== 'string' || !Array.isArray(group.buckets)) return [];
      const buckets = group.buckets.filter(bucket => !bucket?.disabled && typeof bucket?.bucketId === 'string').map(bucket => {
        const fraction = bucket.remaining?.case === 'remainingFraction' ? bucket.remaining.value : null;
        const seconds = Number(bucket.resetTime?.seconds);
        const windowDurationMins = parseWindowMins(bucket.window, bucket.bucketId);
        return { id: bucket.bucketId, label: bucket.window === 'weekly' ? '周额度' : bucket.window === '5h' ? '5 小时额度' : bucket.displayName || bucket.window,
          usedPercent: Number.isFinite(fraction) && fraction >= 0 && fraction <= 1 ? (1 - fraction) * 100 : null,
          resetsAt: Number.isSafeInteger(seconds) && seconds > 0 ? seconds : null,
          ...(windowDurationMins == null ? {} : { windowDurationMins }) };
      });
      return buckets.length ? [{ label: group.displayName, buckets }] : [];
    });
    if (!usageGroups.length) return modelOnly('原生 Usage 暂未返回共享额度');
    const bucketIds = id => /^gemini-/i.test(id) ? ['gemini-weekly'] : /^(claude|gpt)-/i.test(id) ? ['3p-weekly', '3p-5h'] : [];
    if ((currentIdentity && accountIdentity()?.key !== currentIdentity) ||
        (request?.identity && accountIdentity()?.key !== request.identity)) throw Error('Antigravity 登录身份已变化');
    if (request?.identity && !request.displayOnly) {
      const selected = snapshot.models.filter(row => request.model ? row.id === request.model || row.label === request.model : row.id === snapshot.model);
      if (selected.length !== 1 || (request.workspace && !projectIdsForWorkspace(request.workspace)?.length)) return null;
      const row = selected[0];
      const native = props.modelOptions.find(option => String(option.value) === row.id);
      const ids = bucketIds(native?.modelId || (row.id === snapshot.model ? modelId : ''));
      if (!ids.length) return null;
      const windows = usageGroups.flatMap(group => group.buckets).filter(bucket => ids.includes(bucket.id));
      if (windows.length !== ids.length || ids.some(id => !windows.some(bucket => bucket.id === id))) return null;
      return { model: row, windows: [row, ...windows] };
    }
    const geminiBuckets = usageGroups.flatMap(group => {
      const inGemini = /\bgemini\b/i.test(group.label);
      return group.buckets.filter(bucket =>
        Number.isFinite(bucket.usedPercent) && (inGemini || /^gemini(?:[-_]|$)/i.test(bucket.id))
      );
    });
    const ids = bucketIds(modelId);
    const poolPrefix = /^gemini-/i.test(modelId) ? 'gemini-' : /^(claude|gpt)-/i.test(modelId) ? '3p-' : '';
    const matchingBuckets = usageGroups.flatMap(group => group.buckets).filter(bucket =>
      Number.isFinite(bucket.usedPercent) && (
        ids.includes(bucket.id) || (poolPrefix && bucket.id.toLowerCase().startsWith(poolPrefix)
          && parseExactWindowMins(bucket.id.slice(poolPrefix.length)) != null)
      )
    );
    const allBuckets = usageGroups.flatMap(group => group.buckets).filter(bucket => Number.isFinite(bucket.usedPercent));
    const nearest = pickNearestWindow(geminiBuckets) || pickNearestWindow(matchingBuckets) || pickNearestWindow(allBuckets);
    return { ...snapshot, email: accountIdentity()?.label || '', usageGroups, usedPercent: nearest ? nearest.usedPercent : null, updatedAt: Date.now() };
  };
  const selectModel = wanted => {
    if (busy()) throw Error('Antigravity 正在回复，稍后再切换模型');
    const props = picker();
    const row = props.modelOptions.find(row => String(row.value) === wanted || row.label === wanted);
    if (!row || row.disabled) throw Error('Antigravity 不支持当前模型');
    if (String(props.selectedModel?.value) === String(row.value)) return { ok: true, wanted: String(row.value) };
    props.setSelectedModel(row);
    return { ok: true, wanted: String(row.value) };
  };
  const sectionOf = node => {
    let fiber = node?.[Object.keys(node).find(key => key.startsWith('__reactFiber'))];
    for (let depth = 0; fiber && depth < 30; depth++, fiber = fiber.return) {
      const id = fiber.memoizedProps?.sectionId;
      if (typeof id === 'string' && id) return id;
    }
    return '';
  };
  // The native registry includes projects that have never had a conversation.
  // Read only the known Redux slice; names and visible sidebar rows are not
  // sufficient evidence of a workspace's identity.
  const projects = () => {
    for (const node of [document.querySelector('[data-testid="conversation-list-sidebar"]'), modelTrigger()]) {
      let fiber = node?.[Object.keys(node).find(key => key.startsWith('__reactFiber'))];
      for (let depth = 0; fiber && depth < 120; depth++, fiber = fiber.return) {
        const values = [fiber.memoizedProps?.value];
        let context = fiber.dependencies?.firstContext;
        for (let i = 0; context && i < 40; i++, context = context.next) values.push(context.memoizedValue);
        for (const value of values) {
          if (typeof value?.store?.getState !== 'function') continue;
          const registry = value.store.getState()?.sidebarProjects;
          if (registry?.enabled === true && Array.isArray(registry.projects)) return registry.projects;
        }
      }
    }
    return null;
  };
  const workspacePath = value => {
    if (typeof value !== 'string' || !value) return '';
    let path = value;
    if (/^file:\/\//i.test(path)) {
      try {
        const uri = new URL(path);
        path = decodeURIComponent(uri.pathname);
        if (uri.hostname && uri.hostname !== 'localhost') path = '//' + uri.hostname + path;
        if (/^\/[a-z]:\//i.test(path)) path = path.slice(1);
      } catch { return ''; }
    }
    path = path.replace(/\\/g, '/');
    if (!/^(?:[a-z]:\/|\/)/i.test(path) || path.split('/').some(part => part === '.' || part === '..')) return '';
    const windows = /^[a-z]:\//i.test(path) || path.startsWith('//');
    path = path.replace(/\/+$/, '') || '/';
    return windows ? path.toLowerCase() : path;
  };
  const projectIdsForWorkspace = (workspace, registry = projects()) => {
    if (registry === null) return null;
    const path = workspacePath(workspace);
    return [...new Set(registry.filter(row => typeof row.id === 'string' && row.id && path &&
      Array.isArray(row.folderUris) && row.folderUris.some(uri => workspacePath(uri) === path)).map(row => row.id))];
  };
  const prepare = ({ threadId, workspace = '', projectThreads = [], projectIds = [], text = '' }) => {
    const previousThread = thread();
    let expectedSection = '';
    let navigateHref = '';
    // Stop belongs to the displayed thread, not every conversation in this
    // client. Navigating away does not submit to or stop that running thread.
    if (busy() && (!previousThread || previousThread === threadId)) throw Error('Antigravity 目标会话正在回复');
    const pending = (editor()?.innerText || '').trim();
    if (pending && pending !== String(text).trim()) throw Error('Antigravity 输入框已有未发送内容');
    if (threadId) {
      if (thread() !== threadId) {
        const link = Array.from(document.querySelectorAll('a[href]')).find(n => n.getAttribute('href')?.split('?')[0] === '/c/' + threadId);
        if (!link) throw Error('Antigravity 未找到目标会话入口');
        navigateHref = link.getAttribute('href');
      }
    } else {
      const selected = new URL(location.href).searchParams.get('section');
      const registry = workspace ? projects() : null;
      let section = '';
      if (registry !== null) {
        const matches = projectIdsForWorkspace(workspace, registry);
        if (matches.length > 1) throw Error('该目录对应多个 Antigravity 项目，请在客户端保留一个项目后重试：' + workspace);
        section = matches[0] || '';
      } else {
        section = projectThreads.includes(thread()) ? selected || '' : '';
        if (!section && projectIds.includes(selected)) section = selected;
        if (!section) section = projectIds[0] || '';
        if (!section) for (const id of projectThreads) {
          const link = Array.from(document.querySelectorAll('a[href]')).find(n => n.getAttribute('href')?.split('?')[0] === '/c/' + id);
          section = sectionOf(link);
          if (section) break;
        }
      }
      if (!section) throw Error('未找到对应的 Antigravity 项目。请在电脑 Antigravity 中添加此目录，再重发消息：' + (workspace || '当前会话目录'));
      expectedSection = section;
      // Reuse a verified fresh project page during busy backoff; clicking its
      // New link again can restart the client's initialization.
      navigateHref = location.pathname === '/' && selected === section ? '' : '/?section=' + encodeURIComponent(section);
    }
    return { threadId, previousThread, expectedSection, text, navigateHref };
  };
  const navigate = prepared => {
    if (!prepared.navigateHref) return true;
    if (busy() && (!thread() || thread() === prepared.threadId)) throw Error('Antigravity 目标会话正在回复');
    const pending=(editor()?.innerText||'').trim();
    if (pending && pending!==String(prepared.text||'').trim()) throw Error('Antigravity 输入框已有未发送内容');
    const link=Array.from(document.querySelectorAll('a[href]')).find(a=>a.getAttribute('href')===prepared.navigateHref);
    if (link) { link.click(); return true; }
    // Collapsed/virtualized projects may not render a New Conversation link.
    // Only a project route resolved by prepare is eligible for direct loading.
    if (!prepared.expectedSection || prepared.navigateHref !== '/?section=' + encodeURIComponent(prepared.expectedSection)) throw Error('Antigravity 目标项目导航已失效');
    const registry = projects();
    if (registry !== null && !registry.some(row => row.id === prepared.expectedSection)) throw Error('Antigravity 目标项目已移除，请重新添加项目后重试');
    location.href = prepared.navigateHref;
    return true;
  };
  const prepared = ({ threadId, previousThread, expectedSection, text = '' }) => {
    const selected = new URL(location.href).searchParams.get('section');
    // A different conversation in the same project is still an existing chat.
    // New drafts must remain on the project home until this send creates one.
    const fresh = !threadId && selected === expectedSection && location.pathname === '/';
    if (!editor() || !(fresh || (threadId && thread() === threadId))) return false;
    const pending = (editor().innerText || '').trim();
    if (pending && pending !== String(text).trim()) throw Error('Antigravity 目标输入框已有未发送内容');
    if (busy()) return false;
    return true;
  };
  const accepted = input => {
    if (input?.expectedClientAccount && accountIdentity()?.key !== input.expectedClientAccount) {
      throw Error('Antigravity 执行实例的登录身份已变化');
    }
    const { text, threadId, previousThread, expectedSection } = input;
    const current = thread();
    if (!current || (editor()?.innerText || '').trim()) return null;
    const section = new URL(location.href).searchParams.get('section');
    if (threadId) {
      if (current !== threadId) return null;
      const probe = String(text || '').replace(/\s+/g, '').slice(0, 160);
      return probe && document.body.innerText.replace(/\s+/g, '').includes(probe) ? { threadId: current } : null;
    }
    if (!expectedSection || current === previousThread || (section !== null && section !== expectedSection)) return null;
    const messages = document.querySelectorAll('[data-testid="conversation-view"] [data-testid="user-message-content"]');
    const latest = messages[messages.length - 1];
    if (!latest || (latest.innerText || '').trim() !== text.trim()) return null;
    // Antigravity can replace /?section=... with a bare /c/<uuid> after sending.
    // The host verifies project ownership in the native summaries database.
    return { threadId: current, needsProjectConfirmation: section === null };
  };
  const sendControl = target => {
    if (target?.expectedClientAccount && accountIdentity()?.key !== target.expectedClientAccount) {
      throw Error('Antigravity 执行实例的登录身份已变化');
    }
    // Check identity, full draft and click in one synchronous page evaluation.
    // The host's earlier prepared/entered checks can race with user navigation.
    if (!target || typeof target.text !== 'string' || !target.text.trim()) throw Error('Antigravity 缺少待发送消息的目标凭据');
    if (!prepared(target)) throw Error('Antigravity 发送前目标会话已改变，消息未发送');
    if ((editor()?.innerText || '').trim() !== target.text.trim()) throw Error('Antigravity 发送前草稿已改变，消息未发送');
    if (busy()) throw Error('Antigravity 窗口正在回复');
    const button = document.querySelector('button[aria-label="Send message"]')
      || document.querySelector('button[data-tooltip-id="input-send-button-send-tooltip"]');
    if (!button || button.disabled || !visible(button)) throw Error('Antigravity 发送按钮尚未就绪，输入内容已保留');
    return button;
  };
  const send = target => {
    sendControl(target).click();
    return true;
  };
  const sendIntent = Symbol.for('linger.antigravity.send');
  const deliveryIntents = () => {
    const old = document[sendIntent];
    if (old instanceof Map) return old;
    return document[sendIntent] = new Map(old?.id ? [[old.id, old]] : []);
  };
  const matchesBaseline = (intent, users, length = intent.users.length) => intent.users.slice(0, length).every((row, i) =>
    users[i] === row && row.innerText === intent.texts[i] &&
    (!intent.nativeInputs || sameNativeInput(renderedInput(row, intent.threadId), intent.nativeInputs[i])));
  const witnessDelivery = intent => {
    if (!intent.clicked || intent.shadowed) return null;
    if (intent.witness) return intent.witness;
    const current = thread();
    const views = conversationViews();
    if (!current || views.length !== 1) return null;
    if (intent.threadId ? current !== intent.threadId || views[0] !== intent.view : current === intent.previousThread) return null;
    const section = new URL(location.href).searchParams.get('section');
    if (!intent.threadId && (!intent.section || section !== null && section !== intent.section)) return null;
    const users = userMessages(views[0]);
    const count = intent.users.length;
    const replacesTail = count > 0 && users.length === count;
    const row = users[replacesTail ? count - 1 : count];
    if (!row || (row.innerText || '').trim() !== intent.text.trim() ||
        !matchesBaseline(intent, users, replacesTail ? count - 1 : count)) return null;
    const nativeInput = renderedInput(row, current);
    if (!nativeInput && renderedUserStep(row)) return null;
    if (replacesTail) {
      const before = intent.nativeInputs?.at(-1);
      if (!nativeInput || !intent.nativeInputs || sameNativeInput(nativeInput, before) ||
          (row === intent.users.at(-1) && !before) ||
          users.filter(user => sameNativeInput(renderedInput(user, current), nativeInput)).length !== 1) return null;
    }
    workflowInputTokens().set(row, { token: intent.id, nativeInput });
    intent.observer?.disconnect();
    return intent.witness = { threadId: current, nativeInput, replacesTail,
      needsProjectConfirmation: !intent.threadId && section === null };
  };
  const armDelivery = target => {
    const button = sendControl(target);
    const views = conversationViews();
    if (target.threadId && views.length !== 1 || views.length > 1) return false;
    const view = views[0];
    const users = view ? userMessages(view) : [];
    if (!target.threadId && users.length) return false;
    const intents = deliveryIntents();
    if (intents.size >= 128 || intents.has(target.token)) return false;
    for (const [id, intent] of intents) {
      if (!intent.clicked) {
        // Preserve the non-click proof even after another send takes the editor.
        const { threadId, previousThread, section, account } = intent;
        intents.set(id, { id, threadId, previousThread, section, account, invalidated: true });
      } else if ((!intent.account || intent.account === target.expectedClientAccount) &&
          !witnessDelivery(intent) && intent.threadId === (target.threadId || null) &&
          intent.text.trim() === target.text.trim()) {
        // Once a second identical send can add a bubble, it cannot supply
        // the missing page witness for the earlier click.
        intent.shadowed = true;
        intent.observer?.disconnect();
      }
    }
    intents.set(target.token, {
      id: target.token, button, view, users, editor: editor(), texts: users.map(row => row.innerText), text: target.text,
      nativeInputs: users.map(row => renderedInput(row)),
      threadId: target.threadId || null, previousThread: target.previousThread || '', section: target.expectedSection || '',
      account: target.expectedClientAccount,
    });
    return true;
  };
  const sendTracked = target => {
    const intent = deliveryIntents().get(target.token);
    if (!intent || intent.clicked || intent.invalidated) return { clicked: false };
    let button;
    try {
      button = sendControl(target);
    } catch (error) {
      return { clicked: false, busy: busy(), error: String(error.message) };
    }
    const views = conversationViews();
    const users = views[0] ? userMessages(views[0]) : [];
    if (button !== intent.button ||
        editor() !== intent.editor || views.length > 1 || views[0] !== intent.view ||
        users.length !== intent.users.length || !matchesBaseline(intent, users)) return { clicked: false };
    intent.clicked = true;
    if (typeof MutationObserver === 'function') {
      intent.observer = new MutationObserver(() => witnessDelivery(intent));
      intent.observer.observe(document, { subtree: true, childList: true, characterData: true });
    }
    button.click();
    witnessDelivery(intent);
    return { clicked: true };
  };
  const matchingDelivery = target => {
    const intent = deliveryIntents().get(target.token);
    if (!intent || accountIdentity()?.key !== target.expectedClientAccount ||
        intent.account && intent.account !== target.expectedClientAccount ||
        intent.threadId !== (target.threadId || null) ||
        !intent.threadId && (intent.previousThread !== (target.previousThread || '') ||
          intent.section !== (target.expectedSection || ''))) return null;
    return intent;
  };
  const observeDelivery = target => {
    const intent = matchingDelivery(target);
    return intent ? witnessDelivery(intent) : null;
  };
  const invalidateUnclickedDelivery = target => {
    const intent = matchingDelivery(target);
    if (!intent || intent.clicked) return false;
    // Keep this proof until the host saves the non-delivery outcome. A delayed
    // sendTracked evaluation cannot consume this token after invalidation.
    intent.invalidated = true;
    return true;
  };
  const forgetDelivery = target => {
    if (accountIdentity()?.key !== target.expectedClientAccount) return false;
    const intents = deliveryIntents();
    intents.get(target.token)?.observer?.disconnect();
    return intents.delete(target.token);
  };
  return { status, accountIdentity, models, quota, selectModel, projects, projectIdsForWorkspace,
    prepare, navigate, prepared, accepted, send, sendFailure, stopLegacy, captureStopTarget, armStop, stopArmed, stoppedView,
    armDelivery, sendTracked, observeDelivery, invalidateUnclickedDelivery, forgetDelivery };
})()
