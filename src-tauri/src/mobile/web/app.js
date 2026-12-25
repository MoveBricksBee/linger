// Linger 手机版。明文手写（区别于桌面那份混淆产物）；唯一的库是 vendor 的 markdown-it
// （markdown-it.umd.min.js，index.html 先于本文件加载），气泡正文才能与桌面同一套解析。
//
// 数据流：SSE `state` 帧 = 按本机视角裁剪的全量状态（连接即有首帧）；
// `mirror` 帧 = 过程镜像增量，合并规则与桌面 lingerMirrorMerge 相同
// （order 定顺序、正文按 bubbleId 记账、掉出窗口即丢、缺正文就重取全量）。
'use strict';

function lingerMobileSetPanel(el, open) {
  if (!el) return;
  if (window.lingerInteractions?.panel) window.lingerInteractions.panel(el, open);
  else { el.hidden = !open; el.inert = !open; }
}

function lingerMobileIsolatePanel(panel) {
  const siblings = [...panel.parentElement.children].filter(element => element !== panel);
  const previous = siblings.map(element => [element, element.inert]);
  for (const element of siblings) element.inert = true;
  return () => {
    for (const [element, inert] of previous) element.inert = inert;
  };
}

function lingerMobileMotionReduced() {
  return window.lingerInteractions?.reduced?.() ?? matchMedia('(prefers-reduced-motion: reduce)').matches;
}

// ---- 按项目分组（模块级纯函数，与桌面 AppShell 的 lingerBuildGroups 同一套语义） ----
// 放在 IIFE 外面是为了让浏览器冒烟（tools/mobile-ui-smoke.cjs）能直接调用断言
// 顺序与折叠，不必从 DOM 反推。
const LINGER_UNGROUPED_KEY = '__ungrouped__';
const LINGER_GROUP_COLLAPSED_STORAGE_KEY = 'linger.mobile.groupCollapsed.v1';
const LINGER_GROUP_DISMISSED_STORAGE_KEY = 'linger.mobile.groupDismissed.v1';

function lingerMobileApplyTheme(pref) {
  window.lingerMobileAppearance.selectTheme(pref);
  lingerMobileSyncAppearanceControls();
  const { themePref, theme } = document.documentElement.dataset;
  return { pref: themePref, resolved: theme };
}

function lingerMobileSyncAppearanceControls() {
  const { theme, themePref, palette } = document.documentElement.dataset;
  const btn = document.getElementById('theme-btn');
  if (btn) {
    const sun = btn.querySelector('.theme-icon-sun');
    const moon = btn.querySelector('.theme-icon-moon');
    if (sun) sun.hidden = theme !== 'light';
    if (moon) moon.hidden = theme !== 'dark';
    const name = window.lingerMobileAppearance.names[palette];
    const mode = themePref === 'system' ? '跟随系统' : theme === 'light' ? '浅色' : '深色';
    btn.title = '外观 · ' + name + ' · ' + mode;
    btn.setAttribute('aria-label', btn.title);
  }
  document.querySelectorAll('#theme-sheet [data-theme-pref]').forEach((el) => {
    const selected = el.dataset.themePref === themePref;
    el.classList.toggle('on', selected);
    el.setAttribute('aria-pressed', String(selected));
  });
  document.querySelectorAll('#theme-sheet [data-palette-choice]').forEach((el) => {
    el.setAttribute('aria-pressed', String(el.dataset.paletteChoice === palette));
  });
}

function lingerMobileWatchAppearance() {
  const appearance = window.lingerMobileAppearance;
  const onSystemThemeChange = () => {
    if (document.documentElement.dataset.themePref !== 'system') return;
    appearance.refresh();
    lingerMobileSyncAppearanceControls();
  };
  if (appearance.media?.addEventListener) appearance.media.addEventListener('change', onSystemThemeChange);
  else appearance.media?.addListener(onSystemThemeChange);
  window.addEventListener('storage', event => {
    if (event.key !== null && !appearance.storageKeys.includes(event.key)) return;
    appearance.restore(event.key);
    appearance.refresh();
    lingerMobileSyncAppearanceControls();
  });
}

/** 归一分组键：反斜杠转 `/`、剥 `\\?\`、去尾 `/`、小写——与 Rust 侧盖章的约定一致。拿不到路径还回 ""。 */
function lingerMobileMacFoldGroupKey(key) {
  if (typeof lingerMobileHostIsMac !== 'function' || !lingerMobileHostIsMac()) return key;
  let value = key;
  try { value = value.normalize('NFD'); } catch (e) {}
  if (value === '/private/tmp' || value.startsWith('/private/tmp/')) {
    value = '/tmp' + value.slice('/private/tmp'.length);
  } else if (value === '/private/var' || value.startsWith('/private/var/')) {
    value = '/var' + value.slice('/private/var'.length);
  }
  return value;
}

function lingerMobileNormalizeGroupKey(workspace) {
  if (typeof workspace !== 'string') return '';
  return lingerMobileMacFoldGroupKey(workspace.trim().replace(/\\/g, '/').replace(/^\/\/\?\//, '').replace(/\/+$/, '').toLowerCase());
}

/** 组名只取路径最后一段；盘符根（`C:/`）没有「最后一段」，退回整串免得显示成空。 */
function lingerMobileGroupDisplayName(workspace) {
  const path = String(workspace || '').trim().replace(/\\/g, '/').replace(/\/+$/, '');
  const parts = path.split('/').filter(Boolean);
  return parts.length ? parts[parts.length - 1] : path;
}

function lingerMobileLooksMintedSessionId(id) {
  return /^mcp-\d+-\d+$/.test(String(id || ''));
}

function lingerMobileNormalizeComposerMode(raw) {
  const mode = String(raw || '').trim();
  return mode === 'chat' || mode === 'plan' || mode === 'agent' ? mode : 'agent';
}

function lingerMobileComposerIdOf(sessionId) {
  const last = String(sessionId || '').trim().split(':').pop().trim();
  return /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(last) ? last : '';
}

function lingerMobileComposerLiveOf(frame, sessionId) {
  const table = (frame && frame.composerLive) || {};
  const cid = lingerMobileComposerIdOf(sessionId);
  const row = (cid && table[cid]) || table[sessionId] || {};
  const statuses = frame && frame.waitSnapshot && frame.waitSnapshot.sessionRuntimeStatuses;
  const runtime = (statuses && (statuses[sessionId] || (cid && statuses[cid]))) || null;
  // wait_for_user_input 未返回时 Cursor 仍报 generating；人已经在等回复，可以切模式。
  const waiting = !!(runtime && runtime.status === 'waitingUser');
  return {
    unifiedMode: lingerMobileNormalizeComposerMode(row.unifiedMode),
    generating: !!row.generating && !waiting,
    pendingDecision: row.pendingDecision || null,
    decisions: Array.isArray(row.decisions) ? row.decisions : (row.pendingDecision ? [row.pendingDecision] : []),
    decisionCount: row.decisionCount || 0,
  };
}

function lingerMobileNativeFileDecision(decision) {
  return decision?.kind === 'file_change' && decision.chatgptTransport === 'silent';
}

function lingerMobileFileDecisionIncomplete(decision) {
  return lingerMobileNativeFileDecision(decision) && (decision.previewComplete !== true || typeof decision.command !== 'string' || !decision.command.trim());
}

function lingerMobileFileDecisionWarning(decision) {
  if (!lingerMobileFileDecisionIncomplete(decision)) return '';
  return '文件修改详情不完整，暂不能确认；你仍可拒绝。' + (decision.previewError ? ' ' + decision.previewError : ' 请等待完整文件路径和 diff。');
}

function lingerMobileFileDecisionIdentity(decision) {
  return JSON.stringify([decision?.bubbleId, decision?.kind, decision?.chatgptTransport, decision?.threadId, decision?.turnId, decision?.itemId, decision?.previewRevision, decision?.previewComplete, decision?.command]);
}

function lingerMobileApprovalLabels(card) {
  if (card.kind === 'network_access') return { title: '网络访问审批', detail: '网络访问详情', accept: '允许此次访问' };
  if (card.kind === 'permissions' && card.source === 'chatgpt') return { title: '权限审批', detail: '申请的权限', accept: '仅本回合允许' };
  if (card.kind === 'file_change') return { title: '文件修改确认', detail: '待修改文件', accept: '确认' };
  return { title: card.command ? '执行确认' : '等你决定', detail: '待执行命令', accept: card.kind === 'run_terminal' ? '允许' : '确认' };
}

/** 与桌面 `lingerWorkspaceIsAuthoritative` 同一条：只有权威章才分组。 */
function lingerMobileWorkspaceIsAuthoritative(session) {
  if (!session) return false;
  const src = session.workspace_source || session.workspaceSource;
  if (src === 'authoritative') return true;
  if (src === 'reported') return false;
  return !lingerMobileLooksMintedSessionId(session.id);
}

function lingerMobileAuthoritativeWorkspace(session) {
  if (!lingerMobileWorkspaceIsAuthoritative(session)) return '';
  return session.projectWorkspace ?? session.workspace ?? '';
}

/**
 * 把会话元数据按 `workspace` 分组。
 *
 * 与桌面不同的一处是排序：手机上没有「当前项目」这个概念（没有哪个窗口是「正在用」的），
 * 所以按最近活动倒序，「未归类」恒最后；等待、回复中等状态不改变排序。
 *
 * 组内：置顶项在前，其余按最近消息时间倒序（保持旧扁平列表的顺序感）。
 * 折叠：用户折叠过的组保持折叠，有等待也不强制展开——组头上的「N 等待中」已经把它说出来了
 * （与桌面同一规则）。以前「一有等待就自动展开」让排在最前的那组永远折不起来：点击只会悄悄翻
 * localStorage 里的键，画面不变。
 *
 * 两条退化路径都还回「一个没有组头的组」，渲染层不必分叉：搜索中（命中稀疏，分组只剩噪音）；
 * 只有「未归类」一组（存量会话都没盖过章，给整张列表扣顶帽子只会让人以为会话被归到哪去了）。
 */
function lingerMobileRecentOrder(a, b) {
  return Number(!!b.pinned) - Number(!!a.pinned) || ((b.lastTs || 0) - (a.lastTs || 0));
}

function lingerMobileBuildGroups(sessions, statuses, collapsedKeys, searching, opts) {
  // forceExpand 只给「要成员 id、折叠不能藏」的查询（删组）。列表不要传。
  // 等待回复 / 回复中也得能收起；折起来 sessions 为空、count 仍在。
  const forceExpand = !!(opts && opts.forceExpand);
  const list = Array.isArray(sessions) ? sessions : [];
  const byRecent = lingerMobileRecentOrder;
  if (searching) {
    const counts = lingerMobileStatusFilterCounts(list, statuses);
    return [{
      key: LINGER_UNGROUPED_KEY, name: '', path: '', head: false,
      waiting: counts.waitingUser, replying: counts.replying, entryCount: counts.all,
      count: list.length, collapsed: false,
      sessions: list.slice().sort(byRecent),
    }];
  }
  const buckets = new Map();
  for (const s of list) {
    const workspace = lingerMobileAuthoritativeWorkspace(s);
    const norm = lingerMobileNormalizeGroupKey(workspace);
    const key = norm || LINGER_UNGROUPED_KEY;
    let bucket = buckets.get(key);
    if (!bucket) {
      bucket = { key, norm, path: norm ? String(workspace).trim() : '', sessions: [] };
      buckets.set(key, bucket);
    }
    bucket.sessions.push(s);
  }
  const loose = buckets.get(LINGER_UNGROUPED_KEY);
  if (loose && buckets.size > 1) {
    let best = null;
    let bestTs = -1;
    for (const bucket of buckets.values()) {
      if (bucket === loose) continue;
      const ts = bucket.sessions.reduce((max, session) => Math.max(max, session.lastTs || 0), 0);
      if (!best || ts >= bestTs) {
        best = bucket;
        bestTs = ts;
      }
    }
    // A projectless workflow explicitly belongs here. Keep the mobile fallback
    // for older conversations whose project is merely unknown.
    best.sessions.push(...loose.sessions.filter(session => session.projectWorkspace !== ''));
    loose.sessions = loose.sessions.filter(session => session.projectWorkspace === '');
    if (!loose.sessions.length) buckets.delete(LINGER_UNGROUPED_KEY);
  }
  const onlyUngrouped = buckets.size === 1 && buckets.has(LINGER_UNGROUPED_KEY);
  const collapsedSet = new Set(Array.isArray(collapsedKeys) ? collapsedKeys : []);
  const groups = Array.from(buckets.values(), (bucket) => {
    const sorted = bucket.sessions.slice().sort(byRecent);
    const counts = lingerMobileStatusFilterCounts(sorted, statuses);
    const lastTs = sorted.reduce((m, s) => Math.max(m, s.lastTs || 0), 0);
    const collapsed = !forceExpand && !onlyUngrouped && collapsedSet.has(bucket.key);
    return {
      key: bucket.key,
      name: bucket.norm ? lingerMobileGroupDisplayName(bucket.path) : '未归类',
      path: bucket.path,
      head: !onlyUngrouped,
      waiting: counts.waitingUser,
      replying: counts.replying,
      entryCount: counts.all,
      count: sorted.length,
      lastTs,
      collapsed,
      sessions: collapsed ? [] : sorted,
    };
  });
  groups.sort((a, b) => {
    const au = a.key === LINGER_UNGROUPED_KEY;
    const bu = b.key === LINGER_UNGROUPED_KEY;
    if (au !== bu) return au ? 1 : -1;
    if (a.lastTs !== b.lastTs) return b.lastTs - a.lastTs;
    return a.name.localeCompare(b.name) || (a.key < b.key ? -1 : a.key > b.key ? 1 : 0);
  });
  return groups;
}

/** 全部会话里盖过权威章的项目路径。当前引擎没有会话时，空组头仍靠这份清单出现。 */
function lingerMobileCollectKnownWorkspacePaths(sessions) {
  const seen = new Set();
  const out = [];
  for (const session of Array.isArray(sessions) ? sessions : []) {
    const trimmed = String(lingerMobileAuthoritativeWorkspace(session) || '').trim();
    if (!trimmed) continue;
    const key = lingerMobileNormalizeGroupKey(trimmed);
    if (!key || seen.has(key)) continue;
    seen.add(key);
    out.push(trimmed);
  }
  return out;
}

/**
 * 把已知项目补成空组头。已有的组不动。空的无头「未归类」在出现真项目组后拿掉。
 * 排序与 lingerMobileBuildGroups 相同：最近活动在前，未归类在最后。
 */
function lingerMobileMergeShellGroups(groups, knownPaths, collapsedKeys) {
  const list = Array.isArray(groups) ? groups.slice() : [];
  const have = new Set(list.map((g) => g && g.key).filter(Boolean));
  const collapsedSet = new Set(Array.isArray(collapsedKeys) ? collapsedKeys : []);
  for (const path of knownPaths || []) {
    const trimmed = String(path || '').trim();
    const key = lingerMobileNormalizeGroupKey(trimmed);
    if (!key || have.has(key)) continue;
    have.add(key);
    list.push({
      key,
      name: lingerMobileGroupDisplayName(trimmed),
      path: trimmed,
      head: true,
      waiting: 0,
      replying: 0,
      count: 0,
      lastTs: 0,
      collapsed: collapsedSet.has(key),
      sessions: [],
    });
  }
  const headed = list.some((g) => g && g.head && g.path);
  const next = headed
    ? list.filter((g) => !(g && !g.head && g.key === LINGER_UNGROUPED_KEY && !(g.sessions || []).length))
    : list;
  next.sort((a, b) => {
    const au = a.key === LINGER_UNGROUPED_KEY;
    const bu = b.key === LINGER_UNGROUPED_KEY;
    if (au !== bu) return au ? 1 : -1;
    if ((a.lastTs || 0) !== (b.lastTs || 0)) return (b.lastTs || 0) - (a.lastTs || 0);
    return a.name.localeCompare(b.name) || (a.key < b.key ? -1 : a.key > b.key ? 1 : 0);
  });
  return next;
}

/**
 * 这一组里的会话 id。走展开后的分组结果，折叠时 group.sessions 是空的，
 * 未归类被并进最近项目的那些会话也算在这个组头下面。
 */
function lingerMobileGroupMemberIds(sessions, statuses, groupKey) {
  const key = typeof groupKey === 'string' ? groupKey : '';
  if (!key) return [];
  const groups = lingerMobileBuildGroups(sessions, statuses || {}, [], false, { forceExpand: true });
  const group = (groups || []).find((g) => g && g.key === key);
  if (!group || !Array.isArray(group.sessions)) return [];
  return group.sessions.map((s) => s && s.id).filter(Boolean);
}

/**
 * 选择模式下点组头勾选：这一组当前列出的会话全选，已经全选则只取消这一组。
 * 只勾了一部分再点，补成全选。别的组已勾的不动。不改传入的 Set。
 * 折叠时 group.sessions 是空的，调用方要传 forceExpand 得到的 id。
 */
function lingerMobileToggleGroupMembers(memberIds, selected) {
  const ids = (Array.isArray(memberIds) ? memberIds : []).filter((id) => typeof id === 'string' && id);
  const next = new Set();
  if (selected instanceof Set) {
    for (const id of selected) next.add(id);
  }
  if (!ids.length) return next;
  const all = ids.every((id) => next.has(id));
  if (all) {
    for (const id of ids) next.delete(id);
  } else {
    for (const id of ids) next.add(id);
  }
  return next;
}

/** 折叠态存的是分组键数组。存量值坏了就当没存过——为一行样式炸掉整张列表不值。 */
function lingerMobileParseCollapsedGroups(raw) {
  try {
    const parsed = JSON.parse(raw);
    return Array.isArray(parsed) ? parsed.filter((k) => typeof k === 'string') : [];
  } catch (e) {
    return [];
  }
}

/** 看得见的组头全折着才算「全折」。没有组头（搜索 / 全未归类）不算——按钮那时候不该出现。 */
function lingerMobileAllHeadedGroupsCollapsed(groups) {
  const headed = (Array.isArray(groups) ? groups : []).filter((g) => g && g.head);
  return headed.length > 0 && headed.every((g) => g.collapsed);
}

/**
 * 一键翻当前列表里带组头的那些键。只动看得见的组：过滤藏起来的、已经删掉的项目，
 * 原来折着还折着，不整表清空。
 */
function lingerMobileToggleAllCollapsedKeys(collapsedKeys, groups) {
  const headed = (Array.isArray(groups) ? groups : []).filter((g) => g && g.head);
  const next = new Set(Array.isArray(collapsedKeys) ? collapsedKeys : []);
  const expand = lingerMobileAllHeadedGroupsCollapsed(groups);
  for (const g of headed) {
    if (expand) next.delete(g.key);
    else next.add(g.key);
  }
  return Array.from(next);
}

/**
 * 哪些会话算「未读」= **在等你回复、而你还没进去看过这一轮**。
 *
 * `statuses` 是帧里的 `sessionRuntimeStatuses`；`seen` 是「看过的轮次」台账
 * （sessionId → 那一轮等待的 `since`），进会话时记，见 `markSeen`。
 *
 * 判据刻意**不看跨帧跃迁**：跃迁只在「回来的那一瞬」成立，于是刷新页面、重连、
 * 换手机看，之前就在等的会话全都不算未读——而它们恰恰是最需要被看见的那几条。
 * 改成拿「当前状态」比「台账」，任何时刻问都得到同一个答案，与页面活了多久无关。
 *
 * 用 `since` 而不是布尔值：同一个会话可以答完好几轮。上一轮看过了、这一轮又回来，
 * `since` 变了就重新算未读——记成布尔的话第二轮永远不会亮。
 */
/** Grok Bot idle online (waitingUser + 在线/cdpUp/idleOnline) is NOT Cursor-style unread. */
function lingerMobileStatusIsGrokBotIdleOnline(st, sessionId) {
  if (!st || st.status !== 'waitingUser') return false;
  const id = String(sessionId || '');
  if (!/^grokbot-/i.test(id)) return false;
  if (st.idleOnline === true) return true;
  if (st.cdpUp === true || st.cdp_up === true) return true;
  const label = String(st.label || st.statusLabel || '').trim();
  return label === '在线' || label === '在线·无CDP' || /^online$/i.test(label);
}

function lingerMobileUnreadSessions(statuses, seen) {
  const table = statuses || {};
  const ledger = seen || {};
  const out = [];
  for (const [id, st] of Object.entries(table)) {
    if (!st || st.status !== 'waitingUser') continue;
    // Grok Bot 「在线」≠「等你回复」：不进未读。
    if (st.idleOnline || lingerMobileStatusIsGrokBotIdleOnline(st, id)) continue;
    const since = Number(st.since) || 0;
    if (!(id in ledger) || Number(ledger[id]) < since) out.push(id);
  }
  return out;
}

/** 台账存的是 `{sessionId: since}`。存量值坏了就当没存过，与折叠态同一条约定。 */
function lingerMobileParseSeenTurns(raw) {
  try {
    const parsed = JSON.parse(raw);
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return {};
    const out = {};
    for (const [id, ts] of Object.entries(parsed)) {
      if (typeof id === 'string' && id && Number.isFinite(Number(ts))) out[id] = Number(ts);
    }
    return out;
  } catch (e) {
    return {};
  }
}

/**
 * 台账剪枝：只留还在库里的会话。
 *
 * `liveIds` 为空**不剪**——那既可能是「真的没会话」，也可能是首帧还没到；后者一剪，
 * 台账清空，所有在等的会话瞬间全变未读。宁可留几个查不到的键（问不到就不影响判定）。
 */
function lingerMobilePruneSeenTurns(seen, liveIds) {
  if (!Array.isArray(liveIds) || liveIds.length === 0) return seen || {};
  const live = new Set(liveIds);
  const out = {};
  for (const [id, ts] of Object.entries(seen || {})) {
    if (live.has(id)) out[id] = ts;
  }
  return out;
}

/**
 * 组头左侧那条色标的槛位（0–5）。只求相邻项目颜色不同、同一项目每次一致，
 * 与桌面侧栏的配色没有对应关系——手机上项目名本来就要靠颜色多一层区分。
 */
function lingerMobileGroupSwatch(key) {
  let hash = 0;
  for (const ch of String(key || '')) hash = (hash * 31 + ch.charCodeAt(0)) >>> 0;
  return hash % 6;
}

/**
 * 给同屏的一组分组各分一个色标槛位：先按哈希取，撞车就顺延到下一个空位，
 * 六个以上的组才会重复。哈希优先保证同一项目的颜色大体稳定，顺延只在撞车时发生。
 */
function lingerMobileAssignSwatches(groupKeys) {
  const taken = new Set();
  const out = new Map();
  for (const key of groupKeys) {
    if (key === LINGER_UNGROUPED_KEY) { out.set(key, 'none'); continue; }
    let slot = lingerMobileGroupSwatch(key);
    for (let i = 0; i < 6 && taken.has(slot); i += 1) slot = (slot + 1) % 6;
    taken.add(slot);
    out.set(key, slot);
  }
  return out;
}

/**
 * 两帧之间哪些会话「回来了」：从非等待（回复中 / 没状态）变成 waitingUser。
 * 纯函数，冒烟直接断言；首帧（prev 为空对象）由调用方决定不触发提醒。
 */
function lingerMobileTurnedSessions(prevStatuses, nextStatuses) {
  const prev = prevStatuses || {};
  const next = nextStatuses || {};
  const turned = [];
  for (const [id, st] of Object.entries(next)) {
    if (st?.interactionKind === 'decision') continue;
    const now = st && st.status;
    const before = prev[id] && prev[id].status;
    const since = Number(st && st.since) || 0;
    const beforeSince = Number(prev[id] && prev[id].since) || 0;
    if (now === 'waitingUser' && (before !== 'waitingUser' || since > beforeSince)) turned.push(id);
  }
  return turned;
}

/** An in-flight native prompt is not a completed assistant reply. Older hosts
 * may omit interactionKind, so also consult the exact session's live cards. */
function lingerMobileHasPendingDecision(currentFrame, sessionId) {
  const live = lingerMobileComposerLiveOf(currentFrame, sessionId);
  return !!(live.pendingDecision?.bubbleId || live.decisions?.some(card => card?.bubbleId)
    || currentFrame?.waitSnapshot?.sessionRuntimeStatuses?.[sessionId]?.interactionKind === 'decision');
}

/** 提醒与列表共用会话身份；残留状态和 Bot 空闲在线不能制造找不到的「回来了」。 */
function lingerMobileListedRuntimeStatuses(sessions, statuses) {
  const out = Object.create(null);
  for (const session of Array.isArray(sessions) ? sessions : []) {
    const st = session && statuses && statuses[session.id];
    if (!st || (st.status === 'waitingUser' && lingerMobileSessionStatusKind(st, session) !== 'waitingUser')) continue;
    out[session.id] = st;
  }
  return out;
}

/** Shared by the active app and read-only account-picker snapshots. */
function lingerMobileFrameUnreadIds(frame, seen) {
  const ids = lingerMobileUnreadSessions(lingerMobileListedRuntimeStatuses(
    frame && frame.sessions, frame && frame.waitSnapshot && frame.waitSnapshot.sessionRuntimeStatuses), seen);
  const pending = frame && frame.busyAuto && frame.busyAuto.pending;
  const armed = new Set((Array.isArray(pending) ? pending : []).map(item => item && item.sessionId));
  return ids.filter(id => !armed.has(id));
}

/**
 * 哪些「回来了」走页面内提醒（卡片、振动）。
 * 前台：正在看的这场不弹，等待条本身就是提醒。
 * 后台：页面内卡片仍然跳过正在看的这场；系统通知另走，连这场也要弹。
 */
function lingerMobileAlertIds(turned, view, hidden) {
  const ids = turned || [];
  if (hidden) return ids.slice();
  return ids.filter((id) => id !== view);
}

/**
 * 前台提示音：0.28 秒的双音（A5 → D6）16 位单声道 WAV，运行时合成，不往仓库放二进制。
 * 用 <audio> 而不是 Web Audio：iOS 上 Web Audio 会被静音拨片静掉，媒体元素按媒体音量走。
 */
const lingerMobileChimeOptions = {
  default: ['默认双音', 0.28, null],
  dew: ['清露', 0.36, [[0,1046.50,.060],[.09,1567.98,.075]]],
  wood: ['木铃', 0.30, [[0,523.25,.045],[.10,659.25,.050]]],
  breeze: ['微风', 0.45, [[0,783.99,.105],[.12,987.77,.110],[.23,1174.66,.090]]],
};
function lingerMobileChimeWav(id) {
  const rate = 22050;
  const [, seconds, notes] = Object.hasOwn(lingerMobileChimeOptions, id) ? lingerMobileChimeOptions[id] : lingerMobileChimeOptions.default;
  const n = Math.floor(rate * seconds);
  const buf = new ArrayBuffer(44 + n * 2);
  const v = new DataView(buf);
  const ascii = (offset, text) => {
    for (let i = 0; i < text.length; i++) v.setUint8(offset + i, text.charCodeAt(i));
  };
  ascii(0, 'RIFF'); v.setUint32(4, 36 + n * 2, true); ascii(8, 'WAVE');
  ascii(12, 'fmt '); v.setUint32(16, 16, true); v.setUint16(20, 1, true); v.setUint16(22, 1, true);
  v.setUint32(24, rate, true); v.setUint32(28, rate * 2, true); v.setUint16(32, 2, true); v.setUint16(34, 16, true);
  ascii(36, 'data'); v.setUint32(40, n * 2, true);
  for (let i = 0; i < n; i++) {
    const t = i / rate;
    const second = t >= 0.12;
    const local = second ? t - 0.12 : t;
    const freq = second ? 1174.66 : 880;
    const envelope = Math.min(1, local / 0.008) * Math.exp(-local * 11);
    let sample = Math.sin(2 * Math.PI * freq * t) * envelope * 0.55;
    if (notes) {
      sample = notes.reduce((sum, [start, hz, decay]) => {
        const dt = t - start;
        if (dt < 0) return sum;
        const w = 2 * Math.PI * hz * dt;
        return sum + Math.min(1, dt / .004) * Math.exp(-dt / decay) *
          (Math.sin(w) + .30 * Math.sin(2*w) + .12 * Math.sin(3*w));
      }, 0) * .19 * Math.min(1, (seconds - t) / .02);
    }
    v.setInt16(44 + i * 2, Math.round(Math.max(-1, Math.min(1, sample)) * 32767), true);
  }
  return buf;
}

/**
 * 会话 id 长得像 Cursor 的 composerId（8-4-4-4-12 十六进制）就是它：桌面收编身份后
 * Session.id = composerId；agent 显式钉号的等待不带 composerId，但号本身就是。
 * 与 Rust 侧 `cursor_identity::looks_like_composer_id` 同一判据。
 */
function lingerMobileLooksLikeComposerId(id) {
  return /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(String(id || ''));
}

/** 等用户那一步就是聊天气泡本身，过程里再画一行是噪音。搜索标题里提到这个名字不算。 */
function lingerMobileNameIsWait(name) {
  const text = String(name || '').trim().toLowerCase();
  if (!text || /[\s"]/.test(text)) return false;
  return text === 'wait_for_user_input'
    || text.endsWith('__wait_for_user_input')
    || text.endsWith('-wait_for_user_input');
}
function lingerMobileIsWaitTool(step) {
  if (!step || step.kind !== 'tool') return false;
  const label = String(step.label || '').trim();
  if (lingerMobileNameIsWait(label)) return true;
  if (label === 'use_tool') {
    const detail = String(step.detail || '');
    return lingerMobileNameIsWait(detail) || detail.toLowerCase().includes('wait_for_user_input');
  }
  return false;
}

/**
 * 当前回合 = 最后一条用户步之后的思考 / 工具 / 正文。
 * 用户步已经在 Linger 聊天气泡里，这里不重复画。
 */
function lingerMobileCurrentTurn(steps) {
  const raw = (Array.isArray(steps) ? steps : []).filter((s) => s && !lingerMobileIsWaitTool(s));
  let cut = -1;
  for (let i = 0; i < raw.length; i++) {
    if (raw[i].kind === 'user') cut = i;
  }
  const turn = cut < 0 ? raw : raw.slice(cut + 1);
  return turn.filter((s) => s.kind !== 'user');
}

/** A Linger reply can start a new round inside the same native client turn.
 * Keep step ownership by question, not by the client's sourceTurnId alone.
 * Undated legacy feeds use explicit user markers and a remembered frontier.
 */
function lingerMobileExecutionTurns(steps, messages, metadata = {}, owners = new Map(), markers = new Map()) {
  const users = [];
  const keyOf = (message, index) => message.id ? String(message.id)
    : 'i' + index + ':' + String(message.role || '') + ':' + String(message.ts || '');
  (messages || []).forEach((message, index) => {
    if (message.role === 'user') users.push({ userKey: keyOf(message, index), message, index, ordinal: users.length + 1, steps: [] });
  });
  if (!users.length) return [];
  const byKey = new Map(users.map(turn => [turn.userKey, turn]));
  const latest = users[users.length - 1];
  const newestSource = metadata.turnId || (steps || []).findLast(step => step?.facet?.sourceTurnId)?.facet.sourceTurnId;
  const timestamp = value => typeof value === 'number' ? value : value ? Date.parse(value) : NaN;
  const atTime = at => {
    if (!Number.isFinite(at) || at <= 0) return null;
    let found = null;
    for (const turn of users) if (Number(turn.message.ts) > 0 && Number(turn.message.ts) <= at) found = turn;
    return found;
  };
  const userMarkers = (steps || []).filter(step => step?.kind === 'user');
  let before = Infinity;
  for (const step of userMarkers.slice().reverse()) {
    const known = byKey.get(markers.get(step.bubbleId));
    const body = lingerMobileNormalizeBody(step.detail || step.body || '').trim();
    const exact = users.find(turn => turn.userKey === step.bubbleId || turn.userKey === step.facet?.sourceUserId);
    const controlIdentity = body.startsWith('[Linger 主机托管初始化 protocol v1]\n')
      ? /\n逻辑goalId=([^。\n]+)。/.exec(body)?.[1] : null;
    const dispatch = globalThis.lingerChatgptMirror?.workflowPromptDispatch?.(body);
    const match = users.findLast(turn => turn.index < before && (!body || lingerMobileNormalizeBody(turn.message.body).trim() === body ||
      controlIdentity && turn.message.autonomyControl === true && turn.message.autonomyIdentity === controlIdentity ||
      dispatch && turn.message.workflowDispatchId === dispatch));
    const pendingKey = '\u0000pending:' + step.bubbleId;
    const overtookUser = !known && !exact && match && step === userMarkers.at(-1)
      && (markers.get(pendingKey) === match.userKey || markers.get('\u0000last') && markers.get('\u0000last') !== step.bubbleId && markers.get('') === match.userKey);
    const turn = overtookUser ? null : known || exact || match;
    if (overtookUser) markers.set(pendingKey, match.userKey);
    else if (turn) markers.delete(pendingKey);
    markers.set(step.bubbleId, turn?.userKey || '');
    if (turn) before = turn.index;
  }
  // Once a source provides user markers, a cropped window cannot guess that
  // a new, late tool id belongs to the newest question without its marker.
  let marker = markers.has('') ? byKey.get(markers.get('')) : null;
  let markerAware = markers.size > 0;
  for (const step of steps || []) {
    if (!step || lingerMobileIsWaitTool(step)) continue;
    if (step.kind === 'user') {
      marker = byKey.get(markers.get(step.bubbleId));
      markers.set('', marker?.userKey || ''); markerAware = true;
      markers.set('\u0000last', step.bubbleId);
      continue;
    }
    const known = byKey.get(owners.get(step.bubbleId));
    const dated = atTime(timestamp(step.createdAt || step._ts || step.ts));
    const explicit = byKey.get(step.facet?.sourceUserId);
    let turn = explicit || (userMarkers.length ? known || marker : dated || known || marker);
    if (!turn) {
      if (markerAware) continue;
      // A complete native archive may contain preceding client turns without
      // timestamps. Never pour those rows into the newest question.
      const source = step.facet?.sourceTurnId;
      if (newestSource && source && source !== newestSource) continue;
      if (Number.isSafeInteger(metadata.turnStart) && Number.isFinite(step.sequence) && step.sequence < metadata.turnStart) continue;
      // Timestamped records before our first known question have no owner.
      const at = timestamp(step.createdAt || step._ts || step.ts);
      if (Number.isFinite(at) && at > 0 && users.some(user => Number(user.message.ts) > 0)) continue;
      turn = latest;
    }
    if (step.bubbleId) owners.set(step.bubbleId, turn.userKey);
    turn.steps.push(step);
  }
  for (const turn of users) {
    const end = users[turn.ordinal]?.index ?? messages.length;
    const segment = messages.slice(turn.index + 1, end);
    turn.replies = segment.filter(message => message.role === 'assistant');
    turn.interrupted = segment.some(message => message.role === 'system' && message.chatgptNativeOutcome === 'interrupted'
      && message.chatgptNativeUserMessageId === turn.userKey);
  }
  return users;
}

/** 明确终态优先；缺少终态时再依据 loading、live 和思考时长判断。 */
function lingerMobileStepBusy(step) {
  if (!step) return false;
  if (['completed', 'error', 'cancelled'].includes(step.status)) return false;
  if (step.status === 'loading') return true;
  if (step.kind === 'think') return typeof step.live === 'boolean' ? step.live : step.durationMs == null;
  if (step.kind === 'tool') {
    return step.status !== 'completed' && step.status !== 'error' && step.status !== 'cancelled';
  }
  return !!step.live;
}

function lingerMobileTurnActivity(steps) {
  const list = (steps || []).filter(Boolean);
  const active = list.filter(lingerMobileStepBusy);
  const selected = new Set(active);
  // Keep recent context in chronological order. Retaining every historical
  // error while hiding successful work made recovered turns look entirely red.
  const thoughts = list.filter(step => step.kind === 'think' && String(step.detail || '').trim());
  for (const step of thoughts.slice(-2)) selected.add(step);
  for (const step of list.slice(-3)) {
    if (step.status === 'error' || step.status === 'cancelled') selected.add(step);
  }
  const result = list.slice().reverse().find(step => step.kind === 'text' && String(step.detail || '').trim());
  if (result) selected.add(result);
  else if (list.length) selected.add(list[list.length - 1]);
  const focus = list.filter(step => selected.has(step));
  return { active, focus, hidden: list.length - focus.length };
}

/**
 * 把一组「想要的旋钮取值」吸附到该模型最近的**合法**组合上。
 *
 * Cursor 不是每种排列组合都有：`row.variants` 是它枚举好的合法档位表。让用户随手拼出表里没有的
 * 组合，发过去只会被悄悄改成别的档——界面上却显示着他选的那个。`pinned` 是刚被翻的那一位，
 * 必须留住；其余几位取与当前选择重合最多的那一档。
 * `preferMax` 只在并列时打破平局（上一个对话 / 手机记忆的 Max 档），不单独成一个开关。
 * 返回 `{ params, maxMode }`；`maxMode` 是胜出那条 variant 的 `isMax`。取值一律字符串。
 */
function lingerMobileSnapModelParams(row, preferMax, want, pinned) {
  const empty = { params: {}, maxMode: preferMax === true };
  const defs = row && Array.isArray(row.params) ? row.params : [];
  if (!defs.length) return empty;
  const wish = Object.assign({}, want || {});
  if (pinned) wish[pinned.id] = pinned.value;
  const all = row && Array.isArray(row.variants) ? row.variants : [];
  let pool = all;
  if (pinned) {
    const kept = pool.filter((v) => (v.values || []).some((p) => p.id === pinned.id && p.value === pinned.value));
    if (kept.length) pool = kept;
  }
  // 没有组合表（补丁太旧、或这个模型本来就没枚举）：只按定义收敛，取值不在表里就退回第一项。
  if (!pool.length) {
    const params = {};
    for (const d of defs) {
      const v = wish[d.id];
      params[d.id] = (d.values || []).some((x) => x.value === v) ? v : ((d.values || [])[0] || {}).value;
    }
    return { params, maxMode: preferMax === true };
  }
  let best = null;
  let bestScore = -1;
  let bestRank = -1;
  for (const v of pool) {
    let score = 0;
    for (const p of v.values || []) if (wish[p.id] === p.value) score += 1;
    let rank = 0;
    if (typeof preferMax === 'boolean' && !!v.isMax === preferMax) rank += 2;
    if (preferMax === true ? v.isDefaultMax === true : v.isDefaultNonMax === true) rank += 1;
    if (score > bestScore || (score === bestScore && rank > bestRank)) {
      best = v;
      bestScore = score;
      bestRank = rank;
    }
  }
  const params = {};
  for (const p of (best || {}).values || []) params[p.id] = p.value;
  return { params, maxMode: !!(best && best.isMax) };
}

/** 发出去的那一份：`[{id,value}]`，只留当前模型认的那几个键（别的模型的旋钮混进去会让整组被判无效）。 */
function lingerMobileModelParamsPayload(row, values) {
  const defs = row && Array.isArray(row.params) ? row.params : [];
  const table = values || {};
  return defs.filter((d) => typeof table[d.id] === 'string').map((d) => ({ id: d.id, value: table[d.id] }));
}

/** `[{id,value}]` → `{id: value}`；形状不对的条目跳过。 */
function lingerMobileParamsToMap(list) {
  const out = {};
  for (const p of Array.isArray(list) ? list : []) {
    if (p && typeof p.id === 'string' && typeof p.value === 'string') out[p.id] = p.value;
  }
  return out;
}

/** 搜索匹配：标题 / id / 预览 / 项目名，大小写不敏感。 */
function lingerMobileSessionMatches(session, query, titleOnly = false) {
  const q = String(query || '').trim().toLowerCase();
  if (!q) return true;
  const hay = [session.title, session.id];
  if (!titleOnly) hay.push(session.lastPreview, lingerMobileGroupDisplayName(session.projectWorkspace ?? session.workspace));
  return hay.some(value => String(value ?? '').toLowerCase().includes(q));
}

const LINGER_STATUS_FILTER_STORAGE_KEY = 'linger.mobile.statusFilter.v1';
const lingerMobileStatusFilterOptions = [
  { value: 'all', label: '全部' },
  { value: 'unread', label: '未读' },
  { value: 'waitingUser', label: '等待回复', shortLabel: '等你', accessibleLabel: '等你回复' },
  { value: 'replying', label: '回复中' },
  { value: 'offline', label: '离线' },
];

function lingerMobileSessionStatusKind(runtime, session) {
  // Mirror desktop: waitingUser | replying | offline | online.
  // Grok Bot idle-online (「在线」) is NOT an active wait — exclude from
  // 「等待回复」/「回复中」; still appears under 「全部」.
  if (runtime && runtime.status === 'replying') return 'replying';
  if (runtime && runtime.status === 'waitingUser') {
    const sid = session && session.id != null ? session.id : '';
    if (lingerMobileStatusIsGrokBotIdleOnline(runtime, sid) || runtime.idleOnline) {
      return 'online';
    }
    return 'waitingUser';
  }
  return 'offline';
}

function lingerMobileListStatusKind(runtime, session) {
  if (session?.workflowRun) return session.workflowKind;
  const kind = lingerMobileSessionStatusKind(runtime, session);
  return globalThis.lingerSessionList?.repairStatus(session, kind)?.kind || kind;
}

/** 列表帧里这条会话的队首摘要。没有、或形状不对，就当没有。 */
function lingerMobileListedFront(snapshot, sessionId) {
  const map = snapshot && snapshot.sessionFronts;
  const front = map && sessionId ? map[sessionId] : null;
  if (!front || typeof front !== 'object' || Array.isArray(front)) return null;
  return front;
}

/**
 * 这一会话此刻能画的等待。
 *
 * 全量帧到了（viewSessionId 就是这条）时以它的 front 为准，包括已经不在等。
 * 还在列表上、或刚点进来历史还在路上时，front 挂在别的视角上是空的。
 * 列表帧的 sessionFronts 已经有队首、倒计时和推荐，点进去要直接亮等待条。
 */
function lingerMobileWaitForSession(frame, sessionId, view) {
  if (!frame || !frame.waitSnapshot || !sessionId || sessionId !== view) return null;
  if (frame.viewSessionId === sessionId) return frame.waitSnapshot;
  const front = lingerMobileListedFront(frame.waitSnapshot, sessionId);
  if (!front) return null;
  const counts = frame.waitSnapshot.sessionQueueCounts || {};
  const fromFront = Number(front.pendingCount);
  const fromCounts = Number(counts[sessionId]);
  const n = Math.max(
    1,
    Number.isFinite(fromFront) && fromFront > 0
      ? fromFront
      : (Number.isFinite(fromCounts) && fromCounts > 0 ? fromCounts : 1),
  );
  const pendingWaits = [];
  for (let i = 0; i < n; i += 1) pendingWaits.push(i === 0 ? front : { index: i });
  return {
    front: front,
    pendingWaits: pendingWaits,
    activeSessionId: sessionId,
    sessionRuntimeStatuses: frame.waitSnapshot.sessionRuntimeStatuses,
    sessionQueueCounts: counts,
    fromList: true,
  };
}

function lingerMobileParseStatusFilter(raw) {
  // Legacy grok-bot-only chips (online/idle) → desktop equivalents.
  if (raw === 'online' || raw === 'idle') return 'waitingUser';
  return raw === 'unread' || raw === 'waitingUser' || raw === 'replying' || raw === 'offline' ? raw : 'all';
}

function lingerMobileSessionMatchesStatusFilter(kind, filter, unread = false) {
  filter = lingerMobileParseStatusFilter(filter);
  if (filter === 'unread') return !!unread;
  return !filter || filter === 'all' || filter === kind;
}

/** 从「回复中」点开的这一条答完、变成等待回复：该回到「等待回复」列表。 */
function lingerMobileShouldReturnToWaitingList(filter, armedId, sessionId, kind) {
  return filter === 'replying' && !!sessionId && armedId === sessionId && kind === 'waitingUser';
}

function lingerMobileStatusFilterEmptyText(filter) {
  if (filter === 'unread') return '没有未读会话';
  if (filter === 'offline') return '没有离线会话';
  if (filter === 'idle') return '没有空闲会话';
  if (filter === 'online') return '没有在线会话';
  if (filter === 'replying') return '没有正在回复的会话';
  if (filter === 'waitingUser') return '没有等待回复的会话';
  return '没有匹配的会话';
}

function lingerMobileStatusFilterOptionsFor(engine) {
  // Same chips as desktop for every engine (等待回复 / 回复中 / 离线).
  void engine;
  return lingerMobileStatusFilterOptions;
}

function lingerMobileStatusFilterCounts(sessions, statuses, unreadIds = []) {
  const rows = Array.isArray(sessions) ? sessions : [];
  const unread = unreadIds instanceof Set ? unreadIds : new Set(unreadIds);
  const kindOf = session => lingerMobileListStatusKind(statuses?.[session.id], session);
  const counts = globalThis.lingerSessionList?.statusCounts?.(rows, kindOf, session => session.workflowUnread || unread.has(session.id));
  if (counts) return counts;
  const out = { all: 0, unread: 0, waitingUser: 0, replying: 0, offline: 0, idle: 0, online: 0 };
  for (const s of rows) {
    out.all++;
    if (unread.has(s.id)) out.unread++;
    const kind = kindOf(s);
    // online/idle: only bump own bucket + all (do not fold into offline).
    if (out[kind] != null) out[kind]++;
  }
  return out;
}

/** 搜索 ∩ 状态。喂给 lingerMobileBuildGroups 之前走这里，分组函数签名不动。 */
function lingerMobileFilterSessions(sessions, statuses, query, filter, unreadIds = []) {
  const unread = new Set(unreadIds);
  const list = Array.isArray(sessions) ? sessions : [];
  const searching = String(query || '').trim() !== '';
  return list.filter((s) => {
    if (searching) {
      const matches = s.workflowRun ? globalThis.lingerSessionList.workflowSearchMatch(s.workflowRun, query)
        : lingerMobileSessionMatches(s, query);
      if (!matches) return false;
    }
    return lingerMobileSessionMatchesStatusFilter(
      lingerMobileListStatusKind(statuses && statuses[s.id], s), filter, s.workflowUnread || unread.has(s.id));
  });
}

// ---- 客户端引擎（对齐桌面 AppShell 的厂商目录） ----
const LINGER_MOBILE_ENGINE_KEY = 'linger.mobile.clientEngine.v1';
const LINGER_MOBILE_ENGINE_RECENTS_KEY = 'linger.mobile.clientEngineRecents.v1';
const LINGER_MOBILE_CLIENT_SESSION_KEY = 'linger.mobile.clientLastSession.v1';
function lingerMobileParseClientSessions(raw) {
  const history = Object.create(null);
  try {
    const saved = JSON.parse(raw || 'null');
    if (saved && typeof saved === 'object' && !Array.isArray(saved)) {
      for (const [engine, id] of Object.entries(saved)) {
        if (lingerMobileNormalizeEngine(engine) === engine && typeof id === 'string' && id.trim()) history[engine] = id;
      }
    }
  } catch (e) { /* Broken preferences are ignored. */ }
  return history;
}
function lingerMobileLastClientSession(sessions, engine, history) {
  const id = history && history[engine];
  return id ? lingerMobileSessionsForEngine(sessions, engine).find(session => session.id === id && globalThis.lingerChatgptLifecycle?.inMain(session) !== false) : undefined;
}
function lingerMobileClientOpenTarget(sessions, engine, history, unread, statuses, summary) {
  const rows = lingerMobileSessionsForEngine(sessions, engine).filter(session => globalThis.lingerChatgptLifecycle?.inMain(session) !== false);
  const unreadId = (summary || lingerMobileEngineUnreadSummary(sessions, statuses, unread))[engine]?.latestId;
  return rows.find(session => session.id === history?.[engine])
    || rows.find(session => session.id === unreadId)
    || rows.reduce((latest, session) =>
      !latest || (Number(session.lastTs) || 0) > (Number(latest.lastTs) || 0) ? session : latest, null);
}
// Fallback for older paired hosts that do not send sessionClients.
const LINGER_MOBILE_CLIENT_VENDORS = [
  { vendor: 'cursor', label: 'Grok Build', items: [{ value: 'cursor', label: 'Grok Build', kind: '桌面端' }] },
  { vendor: 'xai', label: 'xAI', items: [
    { value: 'grok', label: 'Grok', kind: 'CLI' },
    { value: 'grok-bot', label: 'Grok Bot', kind: '桌面端' },
  ] },
  { vendor: 'google', label: 'Google', items: [{ value: 'antigravity', label: 'Antigravity', kind: '桌面端' }] },
  { vendor: 'openai', label: 'OpenAI', items: [{ value: 'chatgpt', label: 'ChatGPT', kind: '桌面端' }] },
  { vendor: 'anthropic', label: 'Anthropic', items: [{ value: 'claude', label: 'Claude', kind: 'CLI' }] },
  { vendor: 'kiro', label: 'Kiro', items: [
    { value: 'kiro', label: 'Kiro CLI', kind: 'CLI' },
    { value: 'kiro-ide', label: 'Kiro IDE', kind: '桌面端', disabled: true },
  ] },
];
let lingerMobileHostClients = null;

function lingerMobileClientVendors() {
  return globalThis.lingerSessionList?.clientPickerGroups?.(lingerMobileHostClients) || LINGER_MOBILE_CLIENT_VENDORS;
}

function lingerMobileClientGroup(id) {
  return globalThis.lingerSessionList?.clientGroup?.(lingerMobileHostClients, id);
}

function lingerMobileEngineForCreation(id) {
  return lingerMobileClientGroup(id)?.defaultEngine || id;
}

function lingerMobileParseRecentEngines(raw) {
  let values;
  try { values = typeof raw === 'string' ? JSON.parse(raw) : raw; } catch (e) { return []; }
  if (!Array.isArray(values)) return [];
  const available = new Set(lingerMobileEngineOptions().map(item => item.value));
  return [...new Set(values.filter(value => available.has(value)))];
}

/** Stable order for unused clients, with unavailable entries always last. */
function lingerMobileOrderEngines(rows, recent) {
  const order = new Map(recent.map((value, index) => [value, index]));
  return rows.slice().sort((a, b) => Number(!!a.disabled) - Number(!!b.disabled)
    || (order.get(a.value) ?? recent.length) - (order.get(b.value) ?? recent.length));
}

const LINGER_MOBILE_CLIENT_ICONS = {
  cursor: ['cursor', false], grok: ['grok', false], 'grok-bot': ['grok', false],
  chatgpt: ['openai', false], claude: ['claude-color', true],
  antigravity: ['antigravity-color', true], kiro: ['kiro-color', true], 'kiro-ide': ['kiro-color', true],
};

function lingerMobileClientIcon(value) {
  const icon = LINGER_MOBILE_CLIENT_ICONS[value];
  const ns = 'http://www.w3.org/2000/svg';
  const el = document.createElementNS(ns, 'svg');
  el.setAttribute('class', 'client-icon' + (icon && icon[1] ? ' is-color' : ' is-mono'));
  el.setAttribute('aria-hidden', 'true');
  el.setAttribute('focusable', 'false');
  if (icon) {
    const use = document.createElementNS(ns, 'use');
    const href = '#client-icon-' + icon[0];
    use.setAttribute('href', href);
    use.setAttributeNS('http://www.w3.org/1999/xlink', 'xlink:href', href);
    el.appendChild(use);
  }
  return el;
}

function lingerMobileNormalizeEngine(raw) {
  const v = String(raw || '').trim();
  const group = lingerMobileClientGroup(v);
  if (group) return group.id;
  if (v === 'grok' || v === 'grok-bot' || v === 'cursor' || v === 'chatgpt' || v === 'claude' || v === 'kiro' || v === 'antigravity') return v;
  return 'cursor';
}

function lingerMobilePlatform(session) {
  if (!session) return '';
  if (session.platform) return session.platform;
  const extra = session.extra || session.payload;
  return (extra && (extra.platform || extra.Platform)) || '';
}

function lingerMobileSessionIsGrokBot(session) {
  if (!session) return false;
  const id = session.id != null ? String(session.id) : '';
  if (/^grokbot-/i.test(id)) return true;
  return lingerMobilePlatform(session) === 'grok-bot';
}

function lingerMobileSessionIsGrok(session) {
  if (!session || lingerMobileSessionIsGrokBot(session)) return false;
  const id = session.id != null ? String(session.id) : '';
  if (/^grok-/i.test(id)) return true;
  return lingerMobilePlatform(session) === 'grok';
}

function lingerMobileSessionIsChatgpt(session) {
  if (!session) return false;
  const id = session.id != null ? String(session.id) : '';
  if (/^chatgpt-/i.test(id)) return true;
  return lingerMobilePlatform(session) === 'chatgpt';
}

function lingerMobileChatgptTransport(session) {
  const extra = session && (session.extra || session.payload);
  return session && (session.chatgptTransport || (extra && extra.chatgptTransport)) === 'silent' ? 'silent' : 'desktop';
}

function lingerMobileSessionIsAntigravity(session) {
  if (!session) return false;
  const id = session.id != null ? String(session.id) : '';
  if (/^antigravity-/i.test(id)) return true;
  return lingerMobilePlatform(session) === 'antigravity';
}

function lingerMobileSessionIsClaude(session) {
  if (!session) return false;
  const id = session.id != null ? String(session.id) : '';
  if (/^claude-/i.test(id)) return true;
  return lingerMobilePlatform(session) === 'claude';
}

function lingerMobileSessionIsKiro(session) {
  if (!session) return false;
  const id = session.id != null ? String(session.id) : '';
  if (/^kiro-/i.test(id)) return true;
  return ['kiro', 'kiro-ide'].includes(lingerMobilePlatform(session));
}

function lingerMobileSessionMatchesConcreteEngine(session, mode) {
  if (mode === 'grok-bot') return lingerMobileSessionIsGrokBot(session);
  if (mode === 'grok') return lingerMobileSessionIsGrok(session);
  if (mode === 'chatgpt') return lingerMobileSessionIsChatgpt(session);
  if (mode === 'claude') return lingerMobileSessionIsClaude(session);
  if (mode === 'kiro-ide') return /^kiro-ide-/i.test(String(session?.id || '')) || lingerMobilePlatform(session) === 'kiro-ide';
  if (mode === 'kiro') return lingerMobileSessionIsKiro(session) && !lingerMobileSessionMatchesConcreteEngine(session, 'kiro-ide');
  if (mode === 'antigravity') return lingerMobileSessionIsAntigravity(session);
  const platform = lingerMobilePlatform(session);
  if (mode !== 'cursor') return platform === mode;
  return !lingerMobileSessionIsGrok(session) && !lingerMobileSessionIsGrokBot(session)
    && !lingerMobileSessionIsChatgpt(session) && !lingerMobileSessionIsClaude(session)
    && !lingerMobileSessionIsKiro(session) && !lingerMobileSessionIsAntigravity(session)
    && (platform === 'cursor' || !lingerMobileClientGroup(platform)?.engines.includes(platform));
}

function lingerMobileSessionMatchesEngine(session, engine) {
  const engines = lingerMobileClientGroup(engine)?.engines || [lingerMobileNormalizeEngine(engine)];
  return engines.some(mode => lingerMobileSessionMatchesConcreteEngine(session, mode));
}

function lingerMobileSessionsForEngine(sessions, engine) {
  const list = Array.isArray(sessions) ? sessions : [];
  return list.filter((s) => lingerMobileSessionMatchesEngine(s, engine));
}

/** Count list entries per client. Idle-online never needs a user reply. */
function lingerMobileEngineCounts(sessions, statuses, includeReplying) {
  const options = lingerMobileEngineOptions();
  const entries = Object.fromEntries(options.map(item => [item.value, []]));
  for (const s of Array.isArray(sessions) ? sessions : []) {
    const kind = lingerMobileListStatusKind(statuses && statuses[s.id], s);
    if (kind !== 'waitingUser' && !(includeReplying && kind === 'replying')) continue;
    const engine = options.find(item => lingerMobileSessionMatchesEngine(s, item.value));
    if (engine) entries[engine.value].push(s);
  }
  return Object.fromEntries(Object.entries(entries).map(([engine, rows]) => [
    engine, rows.length,
  ]));
}

function lingerMobileEngineWaitingCounts(sessions, statuses) {
  return lingerMobileEngineCounts(sessions, statuses, false);
}

function lingerMobileEngineBusyCounts(sessions, statuses) {
  return lingerMobileEngineCounts(sessions, statuses, true);
}

function lingerMobileSessionUnreadActivityTs(session, statuses) {
  const st = statuses && session && statuses[session.id];
  return Math.max(Number(session && session.lastTs) || 0, Number(st && st.since) || 0);
}

/**
 * 每个客户端的未读摘要：`{ [engine]: { count, latestId, latestTitle } }`。
 * 只数 `sessions` 里还在的会话；`unread` 与顶栏角标、列表行共用同一套判据。
 */
function lingerMobileEngineUnreadSummary(sessions, statuses, unread) {
  const set = unread instanceof Set ? unread : new Set(Array.isArray(unread) ? unread : []);
  const out = {};
  for (const { value } of lingerMobileEngineOptions()) {
    let count = 0;
    let latest = null;
    let latestTs = -1;
    for (const s of lingerMobileSessionsForEngine(sessions, value)) {
      if (!s || !set.has(s.id)) continue;
      count++;
      const ts = lingerMobileSessionUnreadActivityTs(s, statuses);
      if (ts > latestTs) {
        latest = s;
        latestTs = ts;
      }
    }
    out[value] = {
      count,
      latestId: latest ? String(latest.id) : '',
      latestTitle: latest ? String(latest.title || latest.id) : '',
    };
  }
  return out;
}

function lingerMobileEngineUnreadOthers(summary, current) {
  const active = lingerMobileNormalizeEngine(current);
  let total = 0;
  for (const [value, entry] of Object.entries(summary || {})) {
    if (value !== active) total += Math.max(0, Number(entry && entry.count) || 0);
  }
  return total;
}

/**
 * 手机客户端这一排：当前项，加上进行中数量大于 0 的。
 * 其余进「更多」。顺序跟引擎目录一致，不把当前项拎到最前。
 */
function lingerMobileUaIsMac(ua, maxTouchPoints) {
  const text = String(ua || '');
  if (/iPhone|iPad|CPU iPhone OS/i.test(text)) return false;
  if (Number(maxTouchPoints) > 1 && /Macintosh|Mac OS X/i.test(text)) return false;
  return /Macintosh|Mac OS X/i.test(text) && !/Windows/i.test(text);
}

function lingerMobileHostIsMac() {
  const nav = typeof navigator !== 'undefined' ? navigator : {};
  return lingerMobileUaIsMac(nav.userAgent || '', nav.maxTouchPoints);
}

function lingerMobileEngineOptions() {
  return lingerMobileClientVendors().flatMap(group => group.items
    .filter(item => !item.disabled)
    .map(item => ({ ...item, vendor: group.vendor, vendorLabel: group.label })));
}

function lingerMobileEngineRowSplit(engine, counts) {
  const current = lingerMobileNormalizeEngine(engine);
  const table = counts && typeof counts === 'object' ? counts : {};
  const visible = [];
  const overflow = [];
  for (const opt of lingerMobileEngineOptions()) {
    const raw = Number(table[opt.value]);
    const count = Number.isFinite(raw) && raw > 0 ? Math.floor(raw) : 0;
    const row = { value: opt.value, label: opt.label, count, vendor: opt.vendor || '', vendorLabel: opt.vendorLabel || '' };
    if (opt.value === current || count > 0) visible.push(row);
    else overflow.push(row);
  }
  return { visible, overflow };
}

/** Derive CDP up from frame statuses when top-level cdpConnected is absent. */
function lingerMobileFrameCdpConnected(frame) {
  const table = frame && frame.waitSnapshot && frame.waitSnapshot.sessionRuntimeStatuses;
  if (!table || typeof table !== 'object') return false;
  for (const st of Object.values(table)) {
    if (!st || typeof st !== 'object') continue;
    if (st.cdpUp === true || st.cdp_up === true) return true;
  }
  return false;
}

/**
 * Top-bar connection chip: MCP on Cursor/Grok tabs, CDP on Grok Bot.
 * Prefer hide when connected (same pattern as legacy MCP chip).
 */
/**
 * Grok Bot CDP as one value: the state frame, then the status probe, then any
 * per-session cdpUp. `null` means none of those have said.
 */
function lingerMobileGrokBotCdpUp(frame, grokBotStatus) {
  if (frame && typeof frame.cdpConnected === 'boolean') return frame.cdpConnected;
  if (grokBotStatus && typeof grokBotStatus.cdpUp === 'boolean') return !!grokBotStatus.cdpUp;
  if (lingerMobileFrameCdpConnected(frame)) return true;
  return null;
}

/**
 * Phone send is the cold-start path. Status polling no longer taskkills a
 * running Grok Bot to attach CDP, so a down port must not disable send —
 * otherwise that send never reaches the desktop cold start.
 * Screen-lock "computer offline" is not decided here.
 */
function lingerMobileGrokBotSendBlocked(_frame, _grokBotStatus, _hasFront) {
  return false;
}

function lingerMobileBridgeChipState(engine, frame, grokBotStatus, session) {
  const mode = lingerMobileNormalizeEngine(engine);
  if (mode === 'antigravity') {
    const up = frame && frame.antigravityPortUp;
    if (up === false) return { text: '调试端口未开', hidden: false };
    return { text: '', hidden: true };
  }
  if (mode === 'chatgpt') {
    // Phone sync health comes from SSE or a successful state read, not CDP.
    // Even desktop sessions can receive and answer MCP waits with CDP closed.
    // Operations that need desktop control report their own transport errors.
    return { text: '', hidden: true };
  }
  if (mode === 'claude' || mode === 'kiro' || mode === 'kiro-ide') {
    const connected = !!(frame && frame.bridgeConnected);
    return { text: 'MCP 未连接', hidden: !!connected };
  }
  const bot = mode === 'grok-bot';
  const connected = bot
    ? lingerMobileGrokBotCdpUp(frame, grokBotStatus) === true
    : !!(frame && frame.bridgeConnected);
  return {
    text: bot ? 'CDP 未连接' : 'MCP 未连接',
    hidden: !!connected,
  };
}

function lingerMobileSessionBotAgentId(session) {
  if (!session) return '';
  return String(session.botAgentId || '').trim();
}

function lingerMobileSessionBotAgentName(session) {
  if (!session) return '';
  return String(session.botAgentName || '').trim();
}

/** 帧上的当前分支。空、控制字符、过长都当成没有，避免把脏字符串画进副标题。 */
function lingerMobileGitBranch(session) {
  if (!session) return '';
  const raw = session.gitBranch != null ? session.gitBranch : session.git_branch;
  const branch = raw == null ? '' : String(raw).trim();
  if (!branch || branch.length > 240 || /[\u0000-\u001f]/.test(branch)) return '';
  return branch;
}

/** 全量帧还没带上分支时，用列表元数据那份。 */
function lingerMobileSubtitleSession(session, meta) {
  const base = session || meta || null;
  if (!base) return null;
  if (lingerMobileGitBranch(base)) return base;
  const branch = lingerMobileGitBranch(meta);
  if (!branch) return base;
  return Object.assign({}, base, { gitBranch: branch });
}

/** 新建会话里项目名后面的当前分支。没有分支就只留文件夹名。 */
function lingerMobileWorkspaceChoiceLabel(path, branch) {
  const name = lingerMobileGroupDisplayName(path);
  if (!name) return '';
  const clean = lingerMobileGitBranch({ gitBranch: branch });
  return clean ? (name + ' · ' + clean) : name;
}

/** 同一工作区的会话共用一个检出。取第一条干净的分支。 */
function lingerMobileBranchForWorkspace(path, sessions) {
  const key = lingerMobileNormalizeGroupKey(path);
  if (!key) return '';
  const list = Array.isArray(sessions) ? sessions : [];
  for (const session of list) {
    if (session.projectWorkspace != null) continue; // A private checkout can be on its own repair branch.
    if (lingerMobileNormalizeGroupKey(lingerMobileAuthoritativeWorkspace(session)) !== key) continue;
    const branch = lingerMobileGitBranch(session);
    if (branch) return branch;
  }
  return '';
}

/**
 * 聊天页标题下那一行。
 * 有权威项目名就写文件夹名；当前分支跟在后面。Grok Bot 仍写 Agent 名。
 * 没项目的 Grok 保持「Grok CLI」。没有可显示的字时 text 为空，调用方隐藏这一行。
 */
function lingerMobileChatSubtitle(session) {
  if (lingerMobileSessionIsGrokBot(session)) {
    const agentName = lingerMobileSessionBotAgentName(session);
    const agentId = lingerMobileSessionBotAgentId(session);
    const label = agentName || (agentId ? ('Agent ' + agentId) : '');
    return {
      text: label ? ('Grok Bot · ' + label) : '',
      title: agentId || '',
    };
  }
  const workspace = lingerMobileAuthoritativeWorkspace(session);
  const name = lingerMobileGroupDisplayName(workspace);
  const branch = lingerMobileGitBranch(session);
  if (!name) {
    if (lingerMobileSessionIsGrok(session)) return { text: 'Grok CLI', title: '' };
    return { text: '', title: '' };
  }
  const path = String(workspace).trim();
  return {
    text: branch ? (name + ' · ' + branch) : name,
    title: branch ? (path + ' · ' + branch) : path,
  };
}

function lingerMobileGrokBotAgentGroupKey(agentId) {
  const id = String(agentId || '').trim();
  return id ? ('agent:' + id) : '';
}

/**
 * Grok Bot：扁平 Bot 会话列表（与桌面 lingerBuildGrokBotAgentGroups 同语义，无分组壳）。
 * agents 参数保留给调用方兼容；列表只展示已有会话行。
 */
function lingerMobileBuildGrokBotAgentGroups(sessions, agents, collapsedKeys, searching, statuses) {
  // Flat Bot list: one row per session — no Agent group shell. agents arg kept for call-site compat.
  // Use the same kind rules as chips (idleOnline waitingUser ≠ 等待回复).
  const list = Array.isArray(sessions) ? sessions.slice() : [];
  const kindOf = (s) => lingerMobileListStatusKind(statuses && statuses[s.id], s);
  const waitingOf = (s) => kindOf(s) === 'waitingUser';
  const replyingOf = (s) => kindOf(s) === 'replying';
  const byRecent = (a, b) =>
    Number(!!b.pinned) - Number(!!a.pinned) || ((b.lastTs || 0) - (a.lastTs || 0));
  const sorted = list.sort(byRecent);
  return [{
    key: LINGER_UNGROUPED_KEY, name: '', path: '', head: false,
    count: sorted.length, sessions: sorted,
    waiting: sorted.filter(waitingOf).length, replying: sorted.filter(replyingOf).length,
    agentId: '', agentName: '', botAgent: false, collapsed: false,
  }];
}

// ---- 气泡正文渲染（与桌面 AppShell 的 dl() / tl() 同一套规则） ----------------
// 助手气泡：markdown-it（html:false, linkify, breaks——与桌面同一引擎、同一配置）+ 桌面同款自定义规则：
// 代码块带语言标签、图片 `<img class="md-image">`、链接新窗口、表格包一层横向滚动壳、
// `@<a href="file://…">` 换成文件 chip。原生 HTML 一律转义；链接协议交给 markdown-it 的 validateLink
// 把关（拦 javascript: / vbscript: / 非图片 data:），这里只额外放行 file://（chip 用，最终不出 <a>）。
// 用户气泡：**不是 markdown**（桌面 tl() 同款）——原文转义 + 三样内联：图片 / `@[名](file://路径)` 文件 chip /
// `/技能名` 技能 chip；换行靠 CSS pre-wrap。
// 放 IIFE 外面同分组函数一样，是为了让冒烟能直接对字符串断言。

const lingerMobileEscapeHtml = (s) =>
  String(s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
// markdown-it 输出里只会出现这四个实体；把 <a> 的 href / 文本还原成原文再走 chip 的转义，避免双重转义。
const lingerMobileUnescapeHtml = (s) =>
  String(s).replace(/&(amp|lt|gt|quot);/g, (_, e) => ({ amp: '&', lt: '<', gt: '>', quot: '"' }[e]));

function lingerMobileImageStatus() {
  return '<span class="message-image-status" role="status">' +
    '<span class="message-image-loading"><span class="chat-load-spinner" aria-hidden="true"></span>正在加载图片…</span>' +
    '<span class="message-image-error">图片加载失败</span></span>';
}

function lingerMobileImageTag(src, alt) {
  return '<span class="message-image">' + lingerMobileImageStatus() +
    '<img class="md-image" src="' + lingerMobileEscapeHtml(src) + '" alt="' + lingerMobileEscapeHtml(alt) +
    '" loading="lazy" draggable="false"></span>';
}

function lingerMobileCodeBlock(code, lang) {
  return '<div class="code-block"><div class="code-lang">' + lingerMobileEscapeHtml(lang || 'text') +
    '</div><pre><code>' + lingerMobileEscapeHtml(code) + '</code></pre></div>';
}

function lingerMobileFileChip(path, name) {
  const shown = name || path.split(/[\\/]/).filter(Boolean).pop() || path;
  return '<span class="md-chip md-chip-file" title="' + lingerMobileEscapeHtml(path) + '">' +
    lingerMobileEscapeHtml(shown) + '</span>';
}

/** 技能名 → 显示名：`code-audit` → `Code Audit`，常见缩写整词大写（桌面 $c() 同款）。 */
function lingerMobileSkillLabel(name) {
  const acronyms = new Set(['api', 'css', 'html', 'php', 'sdk', 'ssh', 'ui', 'ux']);
  return String(name).split(/[-_]+/).filter(Boolean)
    .map((w) => (acronyms.has(w.toLowerCase()) ? w.toUpperCase() : w.charAt(0).toUpperCase() + w.slice(1)))
    .join(' ');
}

function lingerMobileSkillChip(name) {
  return '<span class="md-chip md-chip-skill" title="/' + lingerMobileEscapeHtml(name) + '">' +
    lingerMobileEscapeHtml(lingerMobileSkillLabel(name)) + '</span>';
}

const LINGER_MOBILE_KIND_LABEL = { user: '用户', think: '思考', tool: '工具', text: '回复' };
const LINGER_MOBILE_TOOL_NAMES = { read_file: '读取文件', list_dir: '浏览目录', list_directory: '浏览目录',
  grep_search: '搜索项目', file_search: '查找文件', codebase_search: '搜索代码', web_search: '搜索网页', web_fetch: '读取网页' };
function lingerMobileExecutionToolName(step) {
  return step?.kind === 'tool' ? LINGER_MOBILE_TOOL_NAMES[String(step.label || '').replace(/_v\d+$/, '')] || '' : '';
}

/** 镜像步标题：种类名和 label 相同就不写两遍（后端 think/text 的 label 就是「思考」「回复」）。 */
function lingerMobileMirrorKindTitle(step) {
  const toolName = lingerMobileExecutionToolName(step);
  if (toolName) return toolName + (step.durationMs ? ' · ' + (step.durationMs / 1000).toFixed(1) + 's' : '');
  const kindName = LINGER_MOBILE_KIND_LABEL[step.kind] || step.kind || '';
  const extra = step.label && step.label !== kindName && step.label !== step.kind
    ? ' · ' + step.label
    : '';
  const duration = step.durationMs ? ' · ' + (step.durationMs / 1000).toFixed(1) + 's' : '';
  return kindName + extra + duration;
}

/** 桌面 il() 同款：整段只有字面 `\n`（反斜杠 + n）而没有真换行时，当成换行；CRLF 归一。 */
function lingerMobileNormalizeBody(body) {
  const s = String(body == null ? '' : body);
  return (s.includes('\\n') && !s.includes('\n') ? s.replace(/\\n/g, '\n') : s).replace(/\r\n?/g, '\n');
}

const lingerMobileMarkdown = (() => {
  if (typeof markdownit !== 'function') return null;
  const md = markdownit({ html: false, linkify: true, breaks: true, typographer: false });
  const validate = md.validateLink.bind(md);
  md.validateLink = (url) => /^file:\/\//i.test(url.trim()) || validate(url);
  md.renderer.rules.fence = (tokens, i) =>
    lingerMobileCodeBlock(tokens[i].content, tokens[i].info.trim().split(/\s+/)[0] || 'text');
  md.renderer.rules.code_block = (tokens, i) => lingerMobileCodeBlock(tokens[i].content, 'text');
  md.renderer.rules.image = (tokens, i) =>
    lingerMobileImageTag(tokens[i].attrGet('src') || '', tokens[i].content || '');
  md.renderer.rules.link_open = (tokens, i, opts, env, self) => {
    tokens[i].attrSet('target', '_blank');
    tokens[i].attrSet('rel', 'noopener noreferrer');
    return self.renderToken(tokens, i, opts);
  };
  md.renderer.rules.table_open = () => '<div class="table-wrap"><table>';
  md.renderer.rules.table_close = () => '</table></div>';
  return md;
})();

// List previews use the existing parser's text tokens, never rendered HTML or
// regexes that would eat literal stars in code/paths. Cache stable SSE previews.
const lingerMobilePreviewCache = new Map();
function lingerMobilePreviewText(value) {
  const source = String(value == null ? '' : value).slice(0, 4096);
  if (lingerMobilePreviewCache.has(source)) return lingerMobilePreviewCache.get(source);
  const read = tokens => tokens.map(token => {
    if (token.children) return read(token.children);
    if (['text', 'code_inline', 'code_block', 'fence'].includes(token.type)) return token.content + (token.block ? ' ' : '');
    if (token.type === 'softbreak' || token.type === 'hardbreak' || token.block && token.nesting === -1) return ' ';
    return '';
  }).join('');
  let text = source;
  if (lingerMobileMarkdown) {
    try { text = read(lingerMobileMarkdown.parse(source, {})); } catch { /* Keep the original preview if parsing fails. */ }
  }
  text = text.replace(/\s+/g, ' ').trim();
  if (lingerMobilePreviewCache.size >= 256) lingerMobilePreviewCache.delete(lingerMobilePreviewCache.keys().next().value);
  lingerMobilePreviewCache.set(source, text);
  return text;
}

// 桌面 rl() 同款：`@[名](file://路径)` 经 markdown-it 变成 `@<a href="file://…">名</a>`，整体换成文件 chip。
const LINGER_FILE_LINK_RE = /@<a\s+href="file:\/\/([^"]*)"[^>]*>([^<]*)<\/a>/g;

/** 助手气泡正文 → HTML。markdown-it 没加载到（脚本被拦、老缓存）时退回转义文本，聊天不至于白屏。 */
function lingerMobileRenderMarkdown(body) {
  const src = lingerMobileNormalizeBody(body);
  if (!lingerMobileMarkdown) return '<p>' + lingerMobileEscapeHtml(src).replace(/\n/g, '<br>') + '</p>';
  return lingerMobileMarkdown.render(src).replace(LINGER_FILE_LINK_RE, (_, href, label) => {
    const encoded = lingerMobileUnescapeHtml(href);
    let path = encoded;
    try { path = decodeURIComponent(encoded); } catch { /* 非法百分号序列就照原样展示 */ }
    return lingerMobileFileChip(path, lingerMobileUnescapeHtml(label));
  });
}

// 桌面 Yc 同款（少了桌面本地文件协议 linger-local-image://，手机拿不到那种图）：
// 图片（连同紧跟的空行）| @文件 chip | 行首或空白后的 /技能名。
const LINGER_USER_INLINE_RE =
  /!\[([^\]]*)\]\((data:image\/[^)\s]+|https?:\/\/[^)\s]+)\)(?:\r?\n(?:\r?\n)?)?|@\[([^\]]*)\]\(file:\/\/([^)\r\n]+)\)|(^|[\s])\/([A-Za-z0-9][A-Za-z0-9_-]{1,80})(?=$|[\s.,;:!?，。！？、])/g;

/** 用户气泡正文 → HTML：原文照排（换行交给 CSS pre-wrap），只内联图片与两种 chip。 */
function lingerMobileRenderUserBody(body, imagePreviewCount = 0) {
  const text = lingerMobileNormalizeBody(body);
  const re = LINGER_USER_INLINE_RE;
  const out = [];
  let last = 0;
  if (imagePreviewCount > 0) {
    const marker = /\[图片\](?:\n\n|$)/y;
    for (let i = 0; i < imagePreviewCount && marker.exec(text); i++) {
      out.push('<span class="message-image is-preview">' + lingerMobileImageStatus() + '</span>');
      last = marker.lastIndex;
    }
  }
  re.lastIndex = last;
  let m;
  while ((m = re.exec(text)) !== null) {
    if (m.index > last) out.push(lingerMobileEscapeHtml(text.slice(last, m.index)));
    if (m[2] !== undefined) out.push(lingerMobileImageTag(m[2], m[1] || ''));
    else if (m[4] !== undefined) out.push(lingerMobileFileChip(m[4], m[3] || ''));
    else out.push(lingerMobileEscapeHtml(m[5] || ''), lingerMobileSkillChip(m[6]));
    last = m.index + m[0].length;
  }
  if (last < text.length) out.push(lingerMobileEscapeHtml(text.slice(last)));
  return out.join('');
}

/** 复制用纯文本：桌面 `_l()` 同款，剥掉 data URL 图，避免纯文本通道塞进整段 base64。 */
function lingerMobilePlainCopyText(body) {
  let s = lingerMobileNormalizeBody(body);
  s = s.replace(/!\[[^\]]*\]\(\s*data:[^)]*\)/gi, '');
  s = s.replace(/<img\b[^>]*\bsrc\s*=\s*(["'])data:[^"']*\1[^>]*>/gi, '');
  s = s.replace(/<img\b[^>]*\bsrc\s*=\s*data:[^>\s]+[^>]*>/gi, '');
  let out = '';
  let i = 0;
  while (i < s.length) {
    const start = s.indexOf('data:image/', i);
    if (start < 0) {
      out += s.slice(i);
      break;
    }
    out += s.slice(i, start);
    const b64 = s.indexOf(';base64,', start);
    if (b64 < 0) {
      i = start + 11;
      continue;
    }
    let j = b64 + 8;
    while (j < s.length) {
      const c = s[j];
      if (/[A-Za-z0-9+/=]/.test(c) || /\s/.test(c)) {
        j += 1;
        continue;
      }
      break;
    }
    i = j;
  }
  return out.replace(/\n{3,}/g, '\n\n').trimEnd();
}

function lingerMobileCollectMessageImages(body) {
  const s = lingerMobileNormalizeBody(body);
  const out = [];
  const seen = new Set();
  const add = (src, alt) => {
    if (!src || seen.has(src)) return;
    seen.add(src);
    out.push({ src: src, alt: alt || '' });
  };
  const md = /!\[([^\]]*)\]\((data:image\/[^)\s]+|https?:\/\/[^)\s]+)\)/g;
  let m;
  while ((m = md.exec(s)) !== null) add(m[2], m[1]);
  const tag = /<img\b[^>]*\bsrc\s*=\s*(["']?)(data:image\/[^"'>\s]+)\1[^>]*>/gi;
  while ((m = tag.exec(s)) !== null) add(m[2], '');
  return out;
}

function lingerMobileMessageCopyHtml(body) {
  const s = lingerMobileNormalizeBody(body);
  const re = /!\[([^\]]*)\]\((data:image\/[^)\s]+|https?:\/\/[^)\s]+)\)|<img\b[^>]*\bsrc\s*=\s*(["']?)(data:image\/[^"'>\s]+)\3[^>]*>/gi;
  let html = '';
  let last = 0;
  let m;
  while ((m = re.exec(s)) !== null) {
    html += lingerMobileEscapeHtml(s.slice(last, m.index)).replace(/\n/g, '<br>');
    const src = m[2] || m[4] || '';
    html += '<img src="' + lingerMobileEscapeHtml(src) + '" alt="' + lingerMobileEscapeHtml(m[1] || '') + '">';
    last = m.index + m[0].length;
  }
  html += lingerMobileEscapeHtml(s.slice(last)).replace(/\n/g, '<br>');
  return html;
}

function lingerMobileMessageCopyPayload(body) {
  const raw = lingerMobileNormalizeBody(body);
  return {
    plain: lingerMobilePlainCopyText(raw),
    html: lingerMobileMessageCopyHtml(raw),
    images: lingerMobileCollectMessageImages(raw)
  };
}

function lingerMobileDataUrlToFile(src, name) {
  const m = String(src || '').match(/^data:([^;,]+);base64,([A-Za-z0-9+/=\s]+)$/);
  if (!m) return null;
  const mime = m[1];
  let bin;
  try { bin = atob(m[2].replace(/\s/g, '')); } catch (e) { return null; }
  const bytes = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
  const ext = (mime.split('/')[1] || 'png').replace(/[^a-z0-9]/gi, '') || 'png';
  const fileName = name || ('paste.' + ext);
  try {
    return new File([bytes], fileName, { type: mime });
  } catch (e) {
    const blob = new Blob([bytes], { type: mime });
    blob.name = fileName;
    return blob;
  }
}

function lingerMobileFilesFromClipboard(clipboardData) {
  const files = [];
  const items = clipboardData && clipboardData.items;
  if (items) {
    for (let i = 0; i < items.length; i++) {
      const item = items[i];
      if (item.kind === 'file' && String(item.type || '').indexOf('image/') === 0) {
        const file = item.getAsFile();
        if (file) files.push(file);
      }
    }
  }
  if (files.length) return files;
  const html = clipboardData && clipboardData.getData ? clipboardData.getData('text/html') : '';
  if (!html || html.length > 100000000 || !/<img[\s>]/i.test(html)) return files;
  try {
    const doc = new DOMParser().parseFromString(html, 'text/html');
    const imgs = doc.querySelectorAll('img[src^="data:image/"]');
    let n = 0;
    for (const img of imgs) {
      const file = lingerMobileDataUrlToFile(img.getAttribute('src'), 'paste-' + Date.now() + '-' + n + '.png');
      if (file) {
        files.push(file);
        n += 1;
      }
    }
  } catch (e) { /* 粘贴页没有 DOMParser 时只走文件项 */ }
  return files;
}

/** 定位到聊天内容末尾，长消息也落在末尾。 */
function lingerMobileLatestMessageScrollTop(metrics) {
  const view = Math.max(0, Number(metrics && metrics.clientHeight) || 0);
  const scrollHeight = Math.max(0, Number(metrics && metrics.scrollHeight) || 0);
  return view > 0 ? Math.max(0, scrollHeight - view) : 0;
}

function lingerMobileStateFrameTs(frame) {
  const ts = Number(frame && frame.ts);
  return Number.isFinite(ts) ? ts : 0;
}

function lingerMobileTranscriptCount(frame) {
  const session = frame && frame.activeSession;
  if (!session || !Array.isArray(session.messages)) return -1;
  return session.messages.length;
}

/**
 * 晚到的旧快照不能盖住已经画上的更新。
 * 列表帧不带正文，和带正文的帧比时间；同一毫秒里，同一会话消息更多的那帧留下。
 */
/**
 * 列表帧已经带了回复中 / 等待回复会话的最后一条。
 * 缓存里已有正文时，用它把最新回复补进去。
 * 第一次点进来还没有缓存：这一条不是详情。聊天区继续转圈，等 /api/view 的全量。
 * 列表正文去掉了图片 data URL，所以更短的尾巴不能盖住缓存里更完整的那条。
 */
function lingerMobileFollowupTexts(items) {
  if (!Array.isArray(items)) return [];
  const out = [];
  for (const item of items) {
    const text = String(item == null ? '' : item).trim();
    if (!text) continue;
    out.push(text);
    if (out.length >= 4) break;
  }
  if (out.length === 3 && out[0] === '继续' && out[1] === '换个做法' && out[2] === '先这样') return [];
  return out;
}

function lingerMobileIsProgressBody(body) {
  return String(body == null ? '' : body).trimStart().startsWith('⏳');
}

/** 正文自己没有推荐时，用它后面进度行上已经记下的。进度行不是这一轮的答复。 */
function lingerMobileTrailingProgressFollowups(messages, lastAssistant) {
  if (!lastAssistant || !messages || !messages.length) return [];
  let start = messages.indexOf(lastAssistant);
  if (start < 0) {
    const id = lastAssistant.id != null ? String(lastAssistant.id) : '';
    if (!id) return [];
    start = messages.findIndex((message) => message && String(message.id) === id);
  }
  if (start < 0) return [];
  for (let i = messages.length - 1; i > start; i--) {
    const message = messages[i];
    if (!message || message.role !== 'assistant' || !lingerMobileIsProgressBody(message.body)) continue;
    const chips = lingerMobileFollowupTexts(message.followups);
    if (chips.length) return chips;
  }
  return [];
}

/** 这一轮的推荐。气泡上有就用气泡；否则用列表尾巴；再否则用当前等待。
 * 各处都没有模型推荐时保持空，不自动补固定选项。
 * 进度行（⏳）不当成这一轮的答复。关掉设置则两端都不画。
 */
function lingerMobileFollowupsForView(session, front, enabled) {
  if (enabled === false) return [];
  const messages = session && Array.isArray(session.messages) ? session.messages : [];
  let lastUser = -1;
  for (let i = messages.length - 1; i >= 0; i--) {
    if (messages[i] && messages[i].role === 'user') {
      lastUser = i;
      break;
    }
  }
  let lastAssistant = null;
  for (let i = messages.length - 1; i > lastUser; i--) {
    if (messages[i] && messages[i].role === 'assistant' && !lingerMobileIsProgressBody(messages[i].body)) {
      lastAssistant = messages[i];
      break;
    }
  }
  const own = lingerMobileFollowupTexts(lastAssistant && lastAssistant.followups);
  if (own.length) return own;
  const tail = session && session.lastMessage;
  const tailInTurn = tailFollowsThisTurn(messages, lastAssistant, tail)
    && !(tail && lingerMobileIsProgressBody(tail.body));
  if (tailInTurn) {
    const fromTail = lingerMobileFollowupTexts(tail.followups);
    if (fromTail.length) return fromTail;
  }
  const fromProgress = lingerMobileTrailingProgressFollowups(messages, lastAssistant);
  if (fromProgress.length) return fromProgress;
  const fromFront = lingerMobileFollowupTexts(front && front.followups);
  if (fromFront.length) return fromFront;
  return [];
}

/**
 * 这次藏住的推荐是不是当前这条会话的。
 * 没记下会话时沿用旧的全局旗，卡住的那一拍仍能放开。
 * 记下了就只藏那一条，别的会话照常画自己的推荐。
 */
function lingerMobileFollowupHideApplies(input) {
  if (!(input && input.sending)) return false;
  const owner = input.hideSession == null ? '' : String(input.hideSession);
  const view = input.view == null ? '' : String(input.view);
  if (!owner || !view) return true;
  return owner === view;
}

/**
 * 发出去之后先藏推荐。新答复已经落上、并且不在回复中，就放回来。
 * 手打发送记不住发送前的签名。发送臂过期后只要已经不在回复中，也要放回来。
 * 臂还在、签名没变、等待也还是发送前那一条时继续藏，避免新气泡还没到就露出上一轮。
 * 藏的时候如果新答复已经写进会话，签名会和现在一样，单靠签名放不出来。
 * 队首换成另一条等待，就是这一轮已经答完，推荐必须回来。
 * 不在回复中、发送臂也过期了、输入框里那句已经进了会话：尾巴若是助手答复，推荐也要回来。
 * 签名没变不能再当成「新答复还没到」——藏的时候答复可能已经写上了。
 * 本地还挂着未入账的发送时继续藏，避免把上一轮的推荐露出来。
 * 藏在另一条会话上时，这里不放开，也不要把那边的推荐一起清掉。
 */
function lingerMobileFollowupHideRelease(input) {
  if (!lingerMobileFollowupHideApplies(input)) return { release: false, clearArm: false };
  const frontId = input.frontId ? String(input.frontId) : '';
  const hideFront = input.hideFrontId == null ? null : String(input.hideFrontId);
  if (frontId && hideFront != null && frontId !== hideFront) {
    return { release: true, clearArm: true };
  }
  if (input.replying) return { release: false, clearArm: false };
  const sig = input.sig ? String(input.sig) : '';
  const hide = input.hideSig == null ? null : String(input.hideSig);
  if (hide != null && sig && sig !== hide) return { release: true, clearArm: true };
  if (!input.armLive && !input.pendingSend && sig.indexOf('assistant:') === 0) {
    return { release: true, clearArm: false };
  }
  if (!input.armLive && hide == null) return { release: true, clearArm: false };
  return { release: false, clearArm: false };
}

/** 列表尾巴能不能补本轮的推荐。用户消息已经排在那条后面时，不能用它。 */
function tailFollowsThisTurn(messages, lastAssistant, tail) {
  if (!tail || tail.role === 'user') return false;
  const tailId = tail.id != null ? String(tail.id) : '';
  if (lastAssistant) {
    const assistantId = lastAssistant.id != null ? String(lastAssistant.id) : '';
    return !!(tailId && assistantId && tailId === assistantId);
  }
  if (!tailId || !messages.length) return true;
  const idx = messages.findIndex((message) => message && String(message.id) === tailId);
  if (idx < 0) return true;
  for (let i = idx + 1; i < messages.length; i++) {
    if (messages[i] && messages[i].role === 'user') return false;
  }
  return true;
}

function lingerMobileApplyTailFollowups(message, last) {
  if (!message || !last) return message;
  const followups = lingerMobileFollowupTexts(last.followups);
  if (!followups.length) return message;
  const cur = lingerMobileFollowupTexts(message.followups);
  if (cur.length === followups.length && cur.every((item, i) => item === followups[i])) return message;
  return Object.assign({}, message, { followups: followups });
}

function lingerMobileSessionWithLatest(session, meta) {
  const last = meta && meta.lastMessage;
  if (!last || last.id == null || last.id === '') return session || null;
  const incomingBody = last.body != null ? String(last.body) : '';
  // Older hosts only mark omitted attachments in the preview text.
  const imagePreviewCount = last.role === 'user' && /^\[图片\](?:\r?\n\r?\n|$)/.test(incomingBody)
    ? (last.imagePreviewCount ?? Infinity) : 0;
  const base = session && Array.isArray(session.messages) ? session.messages : [];
  const id = String(last.id);
  const idx = base.findIndex((m) => m && String(m.id) === id);
  const dispatch = last.role === 'user' && last.workflowDispatchId;
  const applyTail = message => lingerMobileApplyTailFollowups(dispatch && message.workflowDispatchId !== dispatch
    ? { ...message, workflowDispatchId: dispatch } : message, last);
  if (!incomingBody) {
    if (idx < 0) return session || null;
    const next = applyTail(base[idx]);
    if (next === base[idx]) return session;
    const messages = base.slice();
    messages[idx] = next;
    return Object.assign({}, session, { messages: messages });
  }
  if (idx >= 0) {
    const cached = base[idx];
    const cachedBody = cached.body != null ? String(cached.body) : '';
    let current = cached;
    let replacesTruncatedResult = false;
    const mirror = globalThis.lingerChatgptMirror;
    if (last.role === 'assistant' && cached.role === 'assistant' && cachedBody.length > incomingBody.length &&
        cachedBody.includes('```linger-workflow-result')) {
      const verifiedDispatch = last.workflowResultDispatchId;
      if (cachedBody.trimEnd().endsWith('```')) {
        const ownerDispatch = verifiedDispatch ||
          base.findLast((row, index) => index < idx && row?.role === 'user')?.workflowDispatchId;
        const shown = mirror?.workflowReplyStep?.({ kind: 'text', detail: cachedBody }, ownerDispatch);
        if (shown && shown.detail !== cachedBody) current = { ...cached, body: shown.detail };
      } else if (verifiedDispatch) {
        replacesTruncatedResult = mirror?.workflowTruncatedResultMatches?.(cachedBody, verifiedDispatch) === true;
      }
    }
    // Keep the full visible answer if the host sent a clipped list preview.
    const cur = current === cached ? cachedBody : current.body;
    const replacesProtocol = replacesTruncatedResult || dispatch && mirror?.workflowPromptDispatch?.(cur) === dispatch;
    if (cur === incomingBody || cur.length > incomingBody.length && !replacesProtocol) {
      const next = applyTail(current);
      if (next === base[idx]) return session;
      const messages = base.slice();
      messages[idx] = next;
      return Object.assign({}, session, { messages: messages });
    }
    const messages = base.slice();
    messages[idx] = applyTail(Object.assign({}, messages[idx], {
      role: last.role || messages[idx].role,
      ts: last.ts != null ? last.ts : messages[idx].ts,
      body: incomingBody,
      imagePreviewCount,
    }));
    return Object.assign({}, session, { messages: messages });
  }
  const messages = base.concat([applyTail({
    id: id,
    role: last.role || 'assistant',
    ts: Number(last.ts) || 0,
    body: incomingBody,
    imagePreviewCount,
  })]);
  const shell = session || {
    id: meta.id,
    title: meta.title,
    workspace: meta.workspace,
    projectWorkspace: meta.projectWorkspace,
    workspaceSource: meta.workspaceSource,
    gitBranch: meta.gitBranch,
  };
  return Object.assign({}, shell, { messages: messages });
}

/**
 * 列表上的最后一条不是会话详情。
 * 全量帧（activeSession.messages）或已经盖住 messageCount 的缓存到了，才收起加载。
 * messageCount 为 0 的空会话不转圈。
 */
function lingerMobileChatAwaitingTranscript(spec) {
  const sessionId = spec && spec.sessionId ? String(spec.sessionId) : '';
  if (!sessionId) return false;
  const active = spec.activeSession;
  if (active && String(active.id) === sessionId && Array.isArray(active.messages) &&
      (typeof spec.messageCount !== 'number' || spec.messageCount < 0 || active.messages.length >= spec.messageCount)) return false;
  const have = Number(spec.cachedCount) || 0;
  const count = spec.messageCount;
  if (typeof count === 'number' && count >= 0 && have >= count) return false;
  if ((typeof count !== 'number' || count < 0) && have > 0) return false;
  return true;
}

function lingerMobileHasTranscript(frame, sessionId) {
  const active = frame?.activeSession;
  if (!active || active.id !== sessionId || !Array.isArray(active.messages)) return false;
  const expected = frame.sessions?.find(session => session.id === sessionId)?.messageCount;
  return typeof expected !== 'number' || expected < 0 || active.messages.length >= expected;
}

function lingerMobilePreferStateFrame(current, incoming) {
  if (!incoming) return false;
  if (!current) return true;
  const prevN = lingerMobileTranscriptCount(current);
  const nextN = lingerMobileTranscriptCount(incoming);
  // State freshness also wins over a late transcript. requestViewFrame keeps
  // that transcript in cache without rolling the newer list/statuses back.
  const prev = lingerMobileStateFrameTs(current);
  const next = lingerMobileStateFrameTs(incoming);
  if (prev && next && next < prev) return false;
  if (prev && next && next === prev) {
    const prevId = current.activeSession && current.activeSession.id;
    const nextId = incoming.activeSession && incoming.activeSession.id;
    if (prevId && prevId === nextId && prevN >= 0 && nextN >= 0 && nextN < prevN) return false;
  }
  return true;
}

function lingerFitViewport() {
  const vv = window.visualViewport;
  const h = vv && vv.height ? vv.height : window.innerHeight;
  if (!h || h < 80) return;
  const top = vv && Number.isFinite(vv.offsetTop) ? vv.offsetTop : 0;
  const root = document.documentElement;
  root.style.setProperty('--vv-h', Math.ceil(h) + 'px');
  root.style.setProperty('--vv-top', Math.round(top) + 'px');
  root.classList.toggle('mobile-compact', h < 480);
}

function startAccountGate($) {
  const err = $('account-err');
  const loginForm = $('account-login');
  const loginEmail = $('account-login-email');
  const loginPassword = $('account-login-pass');
  loginForm.noValidate = true;
  for (const input of [loginEmail, loginPassword]) input.setAttribute('aria-describedby', 'account-err');
  if (err) { err.setAttribute('role', 'status'); err.setAttribute('aria-live', 'polite'); err.setAttribute('aria-atomic', 'true'); }
  // The login gate is also shown before an app context exists. Keep its button
  // and feedback inside the visible viewport when the phone keyboard opens.
  lingerFitViewport();
  window.addEventListener('resize', lingerFitViewport);
  window.visualViewport?.addEventListener('resize', lingerFitViewport);
  window.visualViewport?.addEventListener('scroll', lingerFitViewport);
  function loginFeedback(text, state = 'error', field) {
    if (!err) return;
    err.dataset.state = state; err.textContent = text;
    if (field) { field.setAttribute('aria-invalid', 'true'); field.focus({ preventScroll: true }); }
    if (err.isConnected && text) err.scrollIntoView({ block: 'nearest' });
  }
  let fcap = { id: '' };
  function show(name) {
    $('account-login').hidden = name !== 'login';
    $('account-forgot').hidden = name !== 'forgot';
    $('account-title').textContent = name === 'forgot' ? '找回密码' : '登录 Linger';
    $('account-hint').textContent = name === 'forgot'
      ? '验证码会发到这个邮箱，通过后设置一个新密码。'
      : '用电脑上注册的邮箱登录。手机上不能注册。';
    const form = name === 'forgot' ? $('account-forgot') : loginForm;
    window.lingerInteractions?.view?.(form,name,{force:true,direction:name==='forgot'?1:-1});
    if (err) { form.querySelector('button[type="submit"]').after(err); err.textContent = ''; delete err.dataset.state; }
  }
  $('account-to-login').onclick = () => show('login');
  $('account-to-forgot').onclick = () => { show('forgot'); loadCaptcha(); };
  function loadCaptcha() {
    fetch('/_account/captcha').then((r) => r.json()).then((j) => {
      fcap = j || {};
      const img = $('account-fcap');
      if (img) img.src = 'data:image/svg+xml;charset=utf-8,' + encodeURIComponent(j.svg || '');
    }).catch(() => { if (err) err.textContent = '图形验证码没有取到'; });
  }
  const refresh = $('account-fcap-refresh');
  if (refresh) refresh.onclick = () => loadCaptcha();
  function post(url, body, onProgress) {
    if (url === '/_account/login' || url === '/_account/reset') return window.LingerMobileAccounts.accountRequest(url, body, onProgress);
    return fetch(url, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
    }).then((r) => r.json().then((j) => { j.status = r.status; return j; }));
  }
  function cool(btn) {
    let left = 60;
    btn.disabled = true;
    const timer = setInterval(() => {
      left -= 1;
      btn.textContent = left > 0 ? ('发送验证码（' + left + '）') : '发送验证码';
      if (left <= 0) { clearInterval(timer); btn.disabled = false; }
    }, 1000);
  }
  async function enter(j) {
    if (j.stored) return;
    if (!j.ok || !j.token) { if (err) err.textContent = j.error || '没有成功'; return; }
    try { await window.LingerMobileAccounts.saveLogin(j); }
    catch (error) { if (err) err.textContent = error.message || String(error); }
  }

  $('account-fsend').onclick = () => {
    const btn = $('account-fsend');
    if (err) err.textContent = '';
    post('/_account/forgot', {
      email: $('account-forgot-email').value,
      captchaId: fcap.id,
      captcha: $('account-forgot-cap').value,
    }).then((j) => {
      if (!j.ok) { if (err) err.textContent = j.error || '没有发出'; loadCaptcha(); return; }
      cool(btn);
      loadCaptcha();
    }).catch(() => { if (err) err.textContent = '没有发出'; });
  };
  for (const input of [loginEmail, loginPassword]) input.oninput = () => {
    input.removeAttribute('aria-invalid');
    if (err?.dataset.state === 'error') { err.textContent = ''; delete err.dataset.state; }
  };
  loginForm.onsubmit = (ev) => {
    ev.preventDefault();
    const button = loginForm.querySelector('button[type="submit"]');
    if (button.disabled) return;
    const email = loginEmail.value.trim(); loginEmail.value = email;
    loginEmail.removeAttribute('aria-invalid'); loginPassword.removeAttribute('aria-invalid');
    if (!email) { loginFeedback('请输入登录邮箱', 'error', loginEmail); return; }
    if (email.length > 254 || !/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(email)) {
      loginFeedback('邮箱格式不正确，请输入完整邮箱，例如 name@example.com', 'error', loginEmail); return;
    }
    if (!loginPassword.value) { loginFeedback('请输入密码', 'error', loginPassword); return; }
    button.disabled = true; button.textContent = '正在登录…';
    loginEmail.readOnly = true; loginPassword.readOnly = true;
    document.activeElement?.blur();
    let verified = false;
    loginFeedback('正在处理登录，请稍候…', 'pending');
    post('/_account/login', {
      email,
      password: loginPassword.value,
      kind: 'phone',
    }, text => {
      if (text.startsWith('账号密码已验证')) { verified = true; button.textContent = '正在切换…'; }
      loginFeedback(text, 'pending');
    }).then(enter).catch((error) => {
      const reason = error.name === 'AbortError' || error.name === 'TimeoutError' ? '请求超时，请检查网络后重试' : error.message || '登录未完成，请重试';
      loginFeedback((verified ? '账号密码已验证，切换未完成：' : '') + reason);
    }).finally(() => { button.disabled = false; button.textContent = '登录'; loginEmail.readOnly = false; loginPassword.readOnly = false; });
  };
  $('account-forgot').onsubmit = (ev) => {
    ev.preventDefault();
    post('/_account/reset', {
      email: $('account-forgot-email').value,
      emailCode: $('account-forgot-code').value,
      password: $('account-forgot-pass').value,
    }).then((j) => {
      if (!j.ok) { if (err) err.textContent = j.error || '没有重置'; return; }
      if (!j.stored) window.LingerMobileAccounts.resetTarget($('account-forgot-email').value).catch(error => { if (err) err.textContent = error.message; });
      show('login');
      if (err) err.textContent = '密码已重置，请登录';
    }).catch(() => { if (err) err.textContent = '没有重置'; });
  };
  show('login');
}

/** 只承认这一代草稿回包。更早的响应丢掉；这一代写下时草稿已经变了，再报一次。 */
function lingerMobileAcceptBusyDraftReport(currentGen, responseGen, responseOn, draftNow) {
  if (responseGen !== currentGen) return null;
  return {
    reported: !!responseOn,
    reportAgain: !!draftNow !== !!responseOn,
  };
}

/** 组头记下的 Agent 只属于这一次打开。关掉或被新的打开取代时不要再选它。 */
function lingerMobileClaimComposeAgent(pendingId, openGen, closeGen) {
  if (openGen !== closeGen) return null;
  return String(pendingId || '');
}

let lingerMobileWorkflowAssets;
let lingerMobileHighlightRequested = false;
function lingerMobileLoadWorkflows() {
  if (lingerMobileWorkflowAssets) return lingerMobileWorkflowAssets;
  const style = document.createElement('link');
  style.rel = 'stylesheet';
  style.href = '/workflows.css?v=workflow-draft-20261220';
  const script = window.lingerWorkflows ? null : document.createElement('script');
  if (script) script.src = '/workflows.js?v=workflow-review-mcp-20261221';
  const assets = script ? [style, script] : [style];
  lingerMobileWorkflowAssets = Promise.all(assets.map(asset => new Promise((resolve, reject) => {
    asset.addEventListener('load', resolve, { once: true });
    asset.addEventListener('error', reject, { once: true });
    document.head.append(asset);
  }))).then(() => {
    if (!window.lingerWorkflows) throw Error('Workflow failed to initialize');
    return window.lingerWorkflows;
  }).catch(error => {
    for (const asset of assets) asset.remove();
    lingerMobileWorkflowAssets = undefined;
    throw error;
  });
  return lingerMobileWorkflowAssets;
}

// Creation modes travel with app.js so existing remote relays can load them.
function lingerMobileInitCreateModes(document = globalThis.document, window = globalThis.window) {
  const sheet = document.getElementById('create-mode-sheet');
  if (!sheet) return;
  const trigger = document.getElementById('compose-btn');
  const first = document.getElementById('create-conversation');
  const title = document.getElementById('create-mode-title');
  const panel = sheet.querySelector('.create-mode-panel');
  const workflow = document.getElementById('workflow-launch');
  let workflowIntent = 0;
  let conversationAction = null;
  let afterClose = null;
  let activeHistory = false;
  let closing = false;
  let returnFocus = null;
  let releaseBackground = null;
  let drag = null;
  let dismissTimer = null;
  let suppressClickUntil = 0;

  function resetDrag() {
    drag = null;
    window.clearTimeout(dismissTimer);
    dismissTimer = null;
    panel.inert = false;
    sheet.classList.remove('is-dragging', 'is-dismissing', 'is-gestured');
    sheet.style.removeProperty('--create-mode-offset');
  }

  function paintDrag(offset) {
    sheet.style.setProperty('--create-mode-offset', offset + 'px');
  }

  function dismissPanel() {
    if (sheet.hidden || closing || dismissTimer !== null) return;
    if (window.matchMedia('(prefers-reduced-motion: reduce)').matches) { close(); return; }
    // Cancel navigation immediately, including a pending workflow module load.
    workflowIntent += 1;
    panel.inert = true;
    sheet.classList.add('is-dismissing', 'is-gestured');
    paintDrag(panel.offsetHeight + 16);
    dismissTimer = window.setTimeout(() => close(), 180);
  }

  // Keep native option scrolling until a downward gesture starts at its top.
  // Touch events avoid competing with iOS compatibility pointer events.
  panel.addEventListener('touchstart', event => {
    if (sheet.hidden || closing || dismissTimer !== null) return;
    if (event.touches.length !== 1) { resetDrag(); return; }
    const touch = event.touches[0];
    drag = {
      id: touch.identifier, x: touch.clientX, y: touch.clientY,
      lastY: touch.clientY, lastTime: performance.now(), velocity: 0,
      offset: 0, active: false, scroller: event.target.closest('.create-mode-options'),
    };
  }, { passive: true });
  panel.addEventListener('touchmove', event => {
    if (!drag) return;
    if (event.touches.length !== 1) { resetDrag(); return; }
    const touch = Array.from(event.touches).find(item => item.identifier === drag.id);
    if (!touch) return;
    const dx = touch.clientX - drag.x, dy = touch.clientY - drag.y;
    if (!drag.active) {
      if (Math.max(Math.abs(dx), Math.abs(dy)) < 8) return;
      if (dy <= 0 || Math.abs(dx) >= dy || (drag.scroller && drag.scroller.scrollTop > 0)) {
        drag = null;
        return;
      }
      if (!event.cancelable) { drag = null; return; }
      drag.active = true;
      sheet.classList.add('is-dragging', 'is-gestured');
    }
    event.preventDefault();
    const now = performance.now();
    drag.velocity = (touch.clientY - drag.lastY) / Math.max(1, now - drag.lastTime);
    drag.lastY = touch.clientY;
    drag.lastTime = now;
    drag.offset = Math.max(0, dy);
    paintDrag(drag.offset);
  }, { passive: false });
  function endDrag(event) {
    if (!drag) return;
    const current = drag;
    drag = null;
    if (!current.active) return;
    if (event.cancelable) event.preventDefault();
    suppressClickUntil = performance.now() + 400;
    sheet.classList.remove('is-dragging');
    const threshold = Math.min(96, Math.max(56, panel.offsetHeight * .25));
    const flick = current.offset >= 24 && current.velocity > .5 && performance.now() - current.lastTime < 100;
    if (event.type === 'touchcancel' || (current.offset < threshold && !flick)) {
      paintDrag(0);
      return;
    }
    dismissPanel();
  }
  panel.addEventListener('touchend', endDrag, { passive: false });
  panel.addEventListener('touchcancel', endDrag, { passive: false });
  sheet.addEventListener('click', event => {
    // A swipe starting on an option must never launch it on finger release.
    if (dismissTimer !== null || (event.detail && performance.now() < suppressClickUntil)) {
      event.preventDefault();
      event.stopImmediatePropagation();
    }
  }, true);

  function hide(restoreFocus = true) {
    workflowIntent += 1;
    sheet.hidden = true;
    resetDrag();
    trigger.setAttribute('aria-expanded', 'false');
    releaseBackground?.();
    releaseBackground = null;
    if (restoreFocus && returnFocus?.isConnected) returnFocus.focus({ preventScroll: true });
  }

  function show({ fromHistory = false, focusFirst = false } = {}) {
    if (closing || !sheet.hidden) return;
    resetDrag();
    suppressClickUntil = 0;
    returnFocus = document.activeElement;
    const tools = document.getElementById('list-tools');
    if (tools) tools.open = false;
    if (!fromHistory) {
      history.pushState({ ...(history.state || {}), lingerCreateMode: true }, '', location.href);
    }
    activeHistory = true;
    sheet.toggleAttribute('data-keyboard-open', focusFirst);
    sheet.hidden = false;
    panel.querySelector('.create-mode-options').scrollTop = 0;
    trigger.setAttribute('aria-expanded', 'true');
    releaseBackground = lingerMobileIsolatePanel(sheet);
    // WebKit can show :focus-visible on a button focused after a tap.
    (focusFirst ? first : title).focus({ preventScroll: true });
  }

  function close(action = null) {
    if (closing) return;
    afterClose = typeof action === 'function' ? action : null;
    hide(!afterClose);
    if (activeHistory && history.state?.lingerCreateMode) {
      closing = true;
      history.back();
      return;
    }
    activeHistory = false;
    const next = afterClose;
    afterClose = null;
    if (next) next();
  }

  // Capture before the chat and workflow listeners: dismissing this chooser must
  // neither leave the app nor navigate the screen it is about to open.
  window.addEventListener('popstate', event => {
    if (event.state?.lingerCreateMode) {
      event.stopImmediatePropagation();
      show({ fromHistory: true });
      return;
    }
    if (!activeHistory && !closing) return;
    event.stopImmediatePropagation();
    activeHistory = false;
    closing = false;
    const next = afterClose;
    afterClose = null;
    hide(!next);
    if (next) next();
  }, true);

  first.addEventListener('click', () => {
    if (typeof conversationAction === 'function') close(conversationAction);
  });
  async function openWorkflows(event) {
    const button = event.currentTarget;
    if (button.getAttribute('aria-busy') === 'true') return;
    const intent = ++workflowIntent;
    const stillHere = () => intent === workflowIntent && button.isConnected
      && !button.closest('[hidden], [inert]');
    button.setAttribute('aria-busy', 'true');
    window.lingerInteractions?.busy(button, true);
    let module;
    try { module = await lingerMobileLoadWorkflows(); }
    catch {
      if (stillHere()) window.lingerInteractions?.notify('加载工作流失败，请重试', 'error', { target: button });
      return;
    } finally {
      window.lingerInteractions?.busy(button, false);
      button.removeAttribute('aria-busy');
    }
    if (!stillHere()) return;
    close(() => {
      trigger.focus({ preventScroll: true });
      module.open();
    });
  }
  workflow.addEventListener('click', openWorkflows);
  document.getElementById('create-mode-cancel').addEventListener('click', dismissPanel);
  document.getElementById('create-mode-backdrop').addEventListener('click', dismissPanel);
  sheet.addEventListener('keydown', event => {
    if (dismissTimer !== null) {
      event.preventDefault();
      event.stopPropagation();
      return;
    }
    if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      returnFocus = trigger;
      dismissPanel();
    }
    if (event.key === 'Tab') {
      returnFocus = trigger;
      const buttons = Array.from(panel.querySelectorAll('button:not(:disabled)'));
      const last = buttons[buttons.length - 1];
      const wrapFrom = event.shiftKey ? buttons[0] : last;
      if (document.activeElement === title || document.activeElement === wrapFrom) {
        event.preventDefault();
        (event.shiftKey ? last : buttons[0]).focus();
      }
    }
  });
  window.lingerCreateModes = {
    open(onConversation, { focusFirst = false } = {}) {
      if (closing) return;
      if (typeof onConversation === 'function') conversationAction = onConversation;
      show({ focusFirst });
    },
    close,
    get handlesHistory() { return activeHistory || closing; },
  };
}

// Opt-in, account-local diagnostics. Reports contain only versions, durations
// and counts; never retain frames, URLs with credentials, bodies or identities.
function lingerMobileInitSyncDiagnostics(context, readStatus, refresh, copy, linkedFirstReplyUntil = 0) {
  const { document, window } = context;
  let until = 0, samples = [], events = [], firstReplies = [], dialog = null, busy = false, serverVersion = null;
  const active = () => !context.stopped && Date.now() < until;
  const rounded = n => Number.isFinite(n) ? Math.round(n * 10) / 10 : null;
  const version = value => String(value || '').replace(/[^a-zA-Z0-9._-]/g, '').slice(0, 80);
  const counts = data => {
    const statuses = Object.values(data?.waitSnapshot?.sessionRuntimeStatuses || {});
    return { replying: statuses.filter(s => s?.status === 'replying').length,
      waiting: statuses.filter(s => s?.status === 'waitingUser').length };
  };
  function report() {
    if (context.stopped) return { format: 'linger-sync-diagnostics-v1', stopped: true, samples: [], events: [], firstReplies: [] };
    const script = new URL(context.root.ownerDocument.querySelector('script[src^="/app.js"]')?.getAttribute('src') || '/app.js', window.location.origin);
    return { format: 'linger-sync-diagnostics-v1', diagnosticRevision: 'sync-diagnostics-20261115', collectedAt: new Date().toISOString(),
      loadedAppRevision: version(script.searchParams.get('v')), loadedStateRevision: version(script.searchParams.get('state')),
      observedServerVersion: serverVersion, origin: window.location.origin,
      userAgent: navigator.userAgent, standalone: navigator.standalone === true || window.matchMedia('(display-mode: standalone)').matches,
      visibility: document.hidden ? 'hidden' : 'visible', recording: active(),
      e2eeRequired: context.metadata?.e2ee?.required === true, ...readStatus(),
      samples: samples.map(row => ({ ...row })), events: events.map(row => ({ ...row })),
      firstReplies: firstReplies.map(row => ({ ...row })) };
  }
  function render() {
    if (!dialog?.open || context.stopped) return;
    const data = report(), last = data.samples.at(-1), firstReply = data.firstReplies.at(-1);
    const outcomes = { applied: '已更新', discarded: '旧快照已忽略', superseded: '旧请求已替换', aborted: '已取消',
      'http-error': '服务返回错误', 'parse-error': '解析失败', 'apply-error': '界面更新失败', 'network-error': '请求失败' };
    dialog.querySelector('[data-report]').value = JSON.stringify(data, null, 2);
    dialog.querySelector('[data-summary]').textContent = '本页版本：' + data.loadedStateRevision
      + '\n服务器版本：' + (serverVersion || '尚未核对')
      + (last ? '\n最近状态请求：' + last.totalMs + 'ms（' + (outcomes[last.outcome] || '未完成') + '）' : '\n等待采样')
      + (firstReply ? '\n最近一次静默首发：点击到发送回执 ' + firstReply.totalMs + ' 毫秒'
        + '\n创建 ' + firstReply.createMs + ' 毫秒，准备发送 ' + firstReply.prepareMs + ' 毫秒，等待回执 ' + firstReply.receiptMs + ' 毫秒' : '');
  }
  function beginFirstReply(event) {
    const expiresAt = Math.max(until, linkedFirstReplyUntil);
    if (context.stopped || context.frozen || Date.now() >= expiresAt || event?.type !== 'click' || !event.isTrusted) return null;
    const now = performance.now();
    // Some WebViews use an epoch timestamp for events. Keep all phases on the same monotonic clock.
    const clickedAt = event.timeStamp > 0 && event.timeStamp <= now ? event.timeStamp : now;
    return { clickedAt, expiresAt };
  }
  function acceptFirstReply(ticket) {
    if (!ticket || ticket.sample || context.stopped || context.frozen || Date.now() >= ticket.expiresAt) return;
    const receivedAt = performance.now();
    ticket.sample = { totalMs: rounded(receivedAt - ticket.clickedAt), createMs: rounded(ticket.createdAt - ticket.clickedAt),
      prepareMs: rounded(ticket.preparedAt - ticket.createdAt), receiptMs: rounded(receivedAt - ticket.preparedAt) };
    firstReplies.push(ticket.sample);
    firstReplies = firstReplies.slice(-10);
    render();
  }
  function begin(force) {
    return active() ? { started: performance.now(), source: force ? 'forced' : 'reconcile', outcome: 'network-error', status: null } : null;
  }
  function decoded(ticket, data) {
    if (!ticket || !active()) return;
    ticket.counts = counts(data);
    try { ticket.payloadBytes = new TextEncoder().encode(JSON.stringify(data)).length; } catch { ticket.payloadBytes = null; }
  }
  function end(ticket) {
    if (!ticket || !active()) return;
    const ended = performance.now();
    samples.push({ atMs: rounded(ticket.started), source: ticket.source, outcome: ticket.outcome,
      status: ticket.status, requestAndTransferMs: rounded(ticket.requestAndTransferMs),
      parseMs: rounded(ticket.parseMs), applyMs: rounded(ticket.applyMs), totalMs: rounded(ended - ticket.started),
      payloadBytes: ticket.payloadBytes ?? null, ...(ticket.counts || { replying: 0, waiting: 0 }) });
    samples = samples.slice(-20); render();
  }
  function event(type) {
    if (!active() || !['sse-state', 'sse-open', 'sse-error', 'hidden', 'visible', 'pageshow'].includes(type)) return;
    events.push({ type, atMs: rounded(performance.now()) }); events = events.slice(-30); render();
  }
  async function checkVersion() {
    const controller = new AbortController(), timer = window.setTimeout(() => controller.abort(), 8000);
    try {
      const response = await context.fetch('/phone/', { cache: 'no-store', signal: controller.signal });
      await response.arrayBuffer();
      if (!context.stopped && response.ok) serverVersion = version(response.headers.get('x-linger-phone-version')) || null;
    } catch { /* The local report remains usable when the public entry is offline. */ }
    finally { clearTimeout(timer); }
  }
  async function measure() {
    if (busy || context.stopped) return;
    until = Date.now() + 10 * 60000; busy = true;
    const button = dialog.querySelector('[data-measure]'), status = dialog.querySelector('[data-status]');
    button.disabled = true; button.setAttribute('aria-busy', 'true'); status.textContent = '正在核对版本并测量状态请求…';
    const reset = window.lingerInteractions?.feedback(button, 'pending');
    await Promise.allSettled([refresh(), checkVersion()]);
    reset?.();
    if (context.stopped) return;
    busy = false; button.disabled = false; button.setAttribute('aria-busy', 'false');
    status.textContent = ''; render();
    window.lingerInteractions?.feedback(button, 'success', { message: '诊断采样完成' });
  }
  const button = document.createElement('button');
  const accountPanel = context.root.ownerDocument.getElementById('mobile-account-panel');
  button.id = 'sync-diagnostics-btn'; button.type = 'button';
  button.innerHTML = '<svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M3 12h4l3-7 4 14 3-7h4"/></svg><span>同步诊断</span>';
  button.setAttribute('aria-haspopup', 'dialog'); button.setAttribute('aria-controls', 'sync-diagnostics-dialog');
  accountPanel?.querySelector('.account-menu-links')?.appendChild(button);
  button.addEventListener('click', () => {
    if (context.stopped || context.frozen) return;
    if (!dialog) {
      dialog = document.createElement('dialog'); dialog.id = 'sync-diagnostics-dialog'; dialog.className = 'group-delete-dialog';
      dialog.setAttribute('aria-labelledby', 'sync-diagnostics-title');
      dialog.innerHTML = '<h2 id="sync-diagnostics-title">同步诊断</h2><p class="group-delete-description">开启后采样 10 分钟，只含版本、耗时和状态计数。复现后复制报告，粘贴到当前会话。</p><p data-summary class="group-delete-description" style="white-space:pre-line"></p><p data-status class="group-delete-description" role="status" aria-live="polite"></p><details style="margin-top:12px"><summary>查看报告</summary><textarea data-report rows="6" readonly aria-label="同步诊断报告" style="display:block;width:100%;box-sizing:border-box;margin-top:8px;padding:10px;border:1px solid var(--border);border-radius:10px;background:var(--bg);color:var(--text);font:12px/1.5 ui-monospace,monospace;resize:vertical"></textarea></details><div class="group-delete-actions"><button type="button" data-measure>重测</button><button type="button" data-copy style="flex:1.3">复制报告</button><button type="button" data-close>关闭</button></div>';
      context.root.appendChild(dialog);
      dialog.querySelector('[data-measure]').addEventListener('click', measure);
      dialog.querySelector('[data-copy]').addEventListener('click', async () => {
        const button = dialog.querySelector('[data-copy]');
        if (button.getAttribute('aria-busy') === 'true') return;
        const reset = window.lingerInteractions?.feedback(button, 'pending');
        const text = JSON.stringify(report(), null, 2), ok = await copy(text);
        reset?.();
        if (context.stopped) return;
        dialog.querySelector('[data-status]').textContent = '';
        if (ok) window.lingerInteractions?.feedback(button, 'success', { message: '诊断报告已复制' });
        else window.lingerInteractions?.notify('复制失败，请展开报告并长按复制。', 'error', { target: button });
      });
      dialog.querySelector('[data-close]').addEventListener('click', () => dialog.close());
      dialog.addEventListener('close', () => {
        if (!context.stopped) context.root.querySelector('#mobile-account-entry')?.focus({ preventScroll: true });
      });
    }
    until = Date.now() + 10 * 60000;
    accountPanel?.close();
    if (!dialog.open) dialog.showModal(); render(); measure();
  });
  context.life.signal.addEventListener('abort', () => {
    samples = []; events = []; firstReplies = []; until = 0; dialog?.close(); dialog?.remove(); button.remove();
  }, { once: true });
  return { begin, decoded, end, event, report, beginFirstReply, acceptFirstReply };
}

// Smooth only real, received prefixes. Historical snapshots, edits, terminal
// output and reduced motion align immediately; no synthetic progress or text.
// A transport refresh may temporarily move retained nodes. Preserve the native
// selection endpoints so selecting execution text remains usable for copying.
function lingerMobileSaveSelection(root) {
  const selection = root.ownerDocument.getSelection();
  if (!selection?.rangeCount || selection.isCollapsed || !root.contains(selection.anchorNode) || !root.contains(selection.focusNode)) return () => {};
  const { anchorNode, anchorOffset, focusNode, focusOffset } = selection;
  return () => {
    const length = node => node.nodeType === 3 ? node.length : node.childNodes.length;
    if (root.contains(anchorNode) && root.contains(focusNode)) selection.setBaseAndExtent(anchorNode, Math.min(anchorOffset, length(anchorNode)), focusNode, Math.min(focusOffset, length(focusNode)));
  };
}

function lingerMobileCreateTurnTyping({ window, signal, afterPaint }) {
  const records = new Map();
  const segmenter = window.Intl?.Segmenter ? new window.Intl.Segmenter(undefined, { granularity: 'grapheme' }) : null;
  const units = text => segmenter ? Array.from(segmenter.segment(text), part => part.segment) : Array.from(text);
  const cancel = row => { if (row.raf) window.cancelAnimationFrame(row.raf); row.raf = 0; };
  function write(node, text) {
    if (node.data === text) return;
    if (text.startsWith(node.data)) { node.appendData(text.slice(node.length)); return; }
    if (node.data.startsWith(text)) { node.deleteData(text.length, node.length - text.length); return; }
    let prefix = 0;
    while (prefix < node.length && prefix < text.length && node.data[prefix] === text[prefix]) prefix++;
    node.replaceData(prefix, node.length - prefix, text.slice(prefix));
  }
  function paint(row) {
    if (!row.node?.isConnected) return;
    const length = row.offsets[row.shown] || 0;
    for (const leaf of row.leaves) write(leaf.node, leaf.text.slice(0, Math.max(0, length - leaf.start)));
    const pending = row.shown < row.parts.length;
    row.node.classList.toggle('is-typing', pending);
    row.node.setAttribute('aria-busy', String(pending));
    afterPaint();
  }
  function run(row) {
    if (row.raf || row.shown >= row.parts.length) return;
    row.raf = window.requestAnimationFrame(now => {
      row.raf = 0;
      if (signal.aborted || !row.node?.isConnected) return;
      if (window.document.hidden || window.matchMedia('(prefers-reduced-motion: reduce)').matches) row.shown = row.parts.length;
      else {
        // Keep one continuous cursor across incoming chunks. Catch up large
        // batches in about a second instead of flashing hundreds of characters.
        const elapsed = Math.min(48, Math.max(0, now - row.last));
        row.credit += elapsed * Math.max(110, (row.parts.length - row.shown) / .65) / 1000;
        const count = Math.floor(row.credit);
        row.credit -= count;
        row.shown = Math.min(row.parts.length, row.shown + count);
      }
      row.last = now;
      paint(row);
      run(row);
    });
  }
  function bind(node, step, animate, rich = false) {
    const key = String(step.bubbleId || '');
    let row = records.get(key);
    const streaming = !window.matchMedia('(prefers-reduced-motion: reduce)').matches && !window.document.hidden;
    let text, leaves;
    if (row?.node === node) { text = row.text; leaves = row.leaves; }
    else if (rich) {
      leaves = []; text = '';
      const walker = window.document.createTreeWalker(node, 4 /* SHOW_TEXT; window is a scoped facade */);
      let leaf;
      while ((leaf = walker.nextNode())) {
        // Disclosure labels and controls must stay operable while content types.
        if (leaf.parentElement.closest('button, summary, svg, [hidden], [aria-hidden="true"]')) continue;
        leaves.push({ node: leaf, text: leaf.data, start: text.length });
        text += leaf.data;
      }
    } else {
      text = String(step.detail || '');
      const leaf = node.firstChild?.nodeType === 3 ? node.firstChild : node.appendChild(window.document.createTextNode(''));
      leaves = [{ node: leaf, text, start: 0 }];
    }
    // A retained plain streaming node receives its next real prefix directly.
    if (!rich && row?.node === node) { text = String(step.detail || ''); leaves = [{ node: node.firstChild, text, start: 0 }]; }
    if (!row) {
      row = { text:'', parts:[], offsets:[0], shown:0, raf:0, credit:0, last:window.performance.now() };
      records.set(key, row);
      if (!animate) row.shown = units(text).length;
    }
    row.node = node; row.leaves = leaves;
    if (text !== row.text) {
      const append = text.startsWith(row.text);
      row.parts = append && row.parts.length
        ? [...row.parts.slice(0, -1), ...units(row.parts[row.parts.length - 1] + text.slice(row.text.length))]
        : units(text);
      let offset = 0;
      row.offsets = [0, ...row.parts.map(part => (offset += part.length))];
      if (!append || !streaming || !animate) row.shown = row.parts.length;
      row.shown = Math.min(row.shown, row.parts.length);
      row.text = text;
    }
    if (!streaming || !animate) { cancel(row); row.shown = row.parts.length; }
    if (!row.raf) row.last = window.performance.now();
    node.classList.add('turn-step-stream');
    node.classList.toggle('is-streaming', lingerMobileStepBusy(step));
    paint(row);
    // New rows are painted before they are connected to the retained body.
    if (!node.isConnected) {
      const length = row.offsets[row.shown] || 0;
      for (const leaf of row.leaves) write(leaf.node, leaf.text.slice(0, Math.max(0, length - leaf.start)));
      node.classList.toggle('is-typing', row.shown < row.parts.length);
    }
    run(row);
  }
  function reset() { for (const row of records.values()) cancel(row); records.clear(); }
  function retain(keys) { for (const [key, row] of records) if (!keys.has(key)) { cancel(row); records.delete(key); } }
  signal.addEventListener('abort', reset, { once:true });
  return { bind, reset, retain };
}

/** One scroll follower for the execution viewport; never scroll the chat. */
function lingerMobileCreateTurnFollow({ window, signal, host, onChange }) {
  let body = null, following = true, frame = 0, lastTop = 0, lastTime = 0, touchY = 0, pointerDown = false;
  const reduced = () => window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  const cancel = () => { if (frame) window.cancelAnimationFrame(frame); frame = 0; };
  const selecting = () => { const s = window.document.getSelection(); return s && !s.isCollapsed && host.contains(s.anchorNode); };
  function controls() { const button = host.querySelector('#turn-latest'); const hidden = following || !body || body.hidden || host.classList.contains('collapsed'); if (button && button.hidden !== hidden) button.hidden = hidden; onChange?.(); }
  function pause() { following = false; cancel(); controls(); }
  function tick(now) {
    frame = 0;
    if (!body?.isConnected || body.hidden || host.hidden || selecting() || window.document.hidden || body.clientHeight < 1) return;
    const target = Math.max(0, body.scrollHeight - body.clientHeight), delta = target - body.scrollTop;
    const elapsed = Math.min(48, now - (lastTime || now - 16)); lastTime = now;
    body.scrollTop = reduced() || Math.abs(delta) < 1 ? target : body.scrollTop + delta * (1 - Math.exp(-elapsed / 42));
    lastTop = body.scrollTop;
    if (following && Math.abs(target - body.scrollTop) > .5) frame = window.requestAnimationFrame(tick);
    controls();
  }
  function update(immediate = false) {
    if (!body || !following || selecting()) { controls(); return; }
    if (immediate || reduced()) { cancel(); body.scrollTop = body.scrollHeight; lastTop = body.scrollTop; }
    else if (!frame) { lastTime = 0; frame = window.requestAnimationFrame(tick); }
    controls();
  }
  host.addEventListener('wheel', event => { if (event.deltaY < 0 && body?.contains(event.target)) pause(); }, { passive:true, signal });
  host.addEventListener('touchstart', event => { touchY = event.touches[0]?.clientY || 0; }, { passive:true, signal });
  host.addEventListener('touchmove', event => { const y = event.touches[0]?.clientY || 0; if (y > touchY + 2 && body?.contains(event.target)) pause(); touchY = y; }, { passive:true, signal });
  host.addEventListener('pointerdown', event => { pointerDown = !!body?.contains(event.target); }, { passive:true, signal });
  window.document.addEventListener('pointerup', () => { pointerDown = false; }, { passive:true, signal });
  window.document.addEventListener('pointercancel', () => { pointerDown = false; }, { passive:true, signal });
  host.addEventListener('keydown', event => {
    if (!body?.contains(event.target)) return;
    if (['ArrowUp','PageUp','Home'].includes(event.key)) pause();
    if (event.key === 'End') { following = true; update(); }
  }, { signal });
  host.addEventListener('focusin', event => { if (body?.contains(event.target)) pause(); }, { signal });
  function scrolled() {
    // Geometry clamps during folding/keyboard resize are not a reading gesture.
    if (pointerDown && body.scrollTop < lastTop - 1) pause();
    else if (body.scrollHeight - body.clientHeight - body.scrollTop < 2) following = true;
    lastTop = body.scrollTop; controls();
  }
  function bind(next, reset = false) {
    if (body !== next) { cancel(); body?.removeEventListener('scroll', scrolled); body = next; body?.addEventListener('scroll', scrolled, { passive:true }); lastTop = body?.scrollTop || 0; }
    if (reset) following = true;
    update(reset);
  }
  function resume() { following = true; update(); }
  window.document.addEventListener('selectionchange', () => { if (!selecting()) update(); }, { signal });
  signal.addEventListener('abort', () => { cancel(); body?.removeEventListener('scroll', scrolled); body = null; }, { once:true });
  return { bind, update, resume, get following() { return !!body && following; } };
}

window.lingerStartMobile = async function (context) {
  const { document, window, localStorage, fetch, EventSource, setTimeout, setInterval, requestAnimationFrame } = context;
  const $ = (id) => document.getElementById(id);
  const sessionListUi = window.lingerSessionList;
  const statusStrip = $('status-filter');
  const updateStatusStripEdges = () => {
    const { scrollLeft, scrollWidth, clientWidth } = statusStrip;
    statusStrip.toggleAttribute('data-overflow-start', scrollLeft > 1);
    statusStrip.toggleAttribute('data-overflow-end', scrollWidth - clientWidth - scrollLeft > 1);
  };
  function revealSelectedStatusFilter() {
    if (!statusStrip.clientWidth || statusStrip.scrollWidth <= statusStrip.clientWidth) return;
    const selected = statusStrip.querySelector('[aria-checked="true"]:not(:disabled)');
    if (!selected) return;
    const bounds = statusStrip.getBoundingClientRect();
    const chip = selected.getBoundingClientRect();
    const inset = Math.min(16, Math.max(0, (bounds.width - chip.width) / 2));
    const right = Math.min(chip.right, chip.left + bounds.width);
    if (chip.left < bounds.left + inset) statusStrip.scrollLeft += chip.left - bounds.left - inset;
    else if (right > bounds.right - inset) statusStrip.scrollLeft += right - bounds.right + inset;
  }
  const statusStripResize = window.ResizeObserver ? new window.ResizeObserver(() => {
    revealSelectedStatusFilter();
    updateStatusStripEdges();
  }) : null;
  statusStripResize?.observe(statusStrip);
  statusStrip.addEventListener('scroll', updateStatusStripEdges, { passive: true, signal: context.life.signal });
  context.life.signal.addEventListener('abort', () => statusStripResize?.disconnect(), { once: true });
  const turnLiveHost = $('turn-live');
  const turnStopButton = $('stop-btn');
  const turnFollow = lingerMobileCreateTurnFollow({ window, signal:context.life.signal, host:turnLiveHost });
  const turnTyping = lingerMobileCreateTurnTyping({ window, signal:context.life.signal, afterPaint:() => turnFollow.update() });
  turnLiveHost.addEventListener('toggle', () => fitExecutionHistory(turnLiveHost), { capture: true, signal: context.life.signal });
  lingerMobileInitCreateModes(document, window);
  lingerFitViewport();
  if (window.visualViewport) {
    visualViewport.addEventListener('resize', lingerFitViewport);
    visualViewport.addEventListener('scroll', lingerFitViewport);
  }
  window.addEventListener('resize', lingerFitViewport);

  // 账号层在启动前已读取配对或登录凭据。
  const token = context.identity.direct ? context.identity.token : '';
  const accountSession = context.identity.direct ? '' : context.identity.token;
  const clientId = context.clientId;

  // ---- 全局状态 ----------------------------------------------------------
  let decisionNeedsRefresh = false;
  const decisionDrafts = new Map(), deferredDecisions = new Set();
  let frame = null;            // 最近一帧 state
  let view = null;             // 正在看的 sessionId；null = 会话列表
  let workflowView = null;
  let workflowOpenRequest = 0;
  let workflowConversation;
  let workflowListScroll = 0;
  let viewOpenedFromClientPicker = false;
  let createdChat = null;      // 本次打开由手机新建确认，先用本地内容出画
  let mirrorComposer = null;   // 当前会话的执行记录来源
  let mirrorMeta = {};
  const mirrorBodies = new Map();
  let mirrorOrder = [];
  // The archive owns complete turns when available, so a
  // bounded SSE replay cannot evict steps or move the current-turn boundary.
  const mirrorArchiveFeed = { openId: { value: '' }, chatgptComplete: null };
  const mirrorCache = new Map();
  const retiredMirrors = new Set();
  let mirrorArchiveScope = null, mirrorArchiveSnapshot = null;
  let mirrorArchivePaintQueued = false;
  context.life.signal.addEventListener('abort', stopMirrorArchive, { once: true });
  let mirrorRefetching = false;
  let mirrorRecoveryTimer = 0, mirrorRefetchFailures = 0;
  let countdownTimer = null;
  let sending = false;         // 普通回复仍串行提交。
  const firstRepliesInFlight = new Set(); // 首句交给聊天页后，只锁住它所属会话的发送。
  let pendingSends = [];       // 已从输入框飞进对话、还没被权威帧认领的气泡
  const replyDeliveries = new Map();
  const activeReplyTasks = new Map();
  let resendBusyId = '';       // 按下重发到这一轮画出来之前，按钮停在转圈
  // 每条会话自己的「推荐先藏着」。值是藏下时的尾巴签名。换到别的会话再发送，不能把这场清掉。
  const followupHides = new Map();
  // 刚把一句交出去：先亮回复中，并按住发送前那一回合的过程卡片。
  // 新的等待（requestId 变了）或 20 秒到了就放开。
  let sendArm = null;
  // sessionId -> composerId。cursorComposerStatuses 只在有等待时存在，
  // 而镜像最有用的时刻恰是回复之后 agent 干活时——所以见过一次就记下来。
  const composerOf = new Map(
    Object.entries(JSON.parse(localStorage.getItem('linger.mobile.composers') || '{}'))
  );
  // 进过的会话留下消息，再点进来先画缓存，不必每次空白等帧。
  const SESSION_CACHE_MAX = 8;
  const CHAT_FIRST_PAINT = 12;
  const CHAT_HISTORY_BATCH = 24;
  const sessionCache = new Map();
  const turnExecutionCache = new Map();
  const sessionPreviews = new Map();
  let viewGen = 0;
  let viewRequest = null;
  let transcriptErrorFor = '';
  let chatPaint = null;
  context.life.signal.addEventListener('abort', cancelChatPaint, { once: true });
  /** 进入详情、发送问题和收到新回复时定位最新。 */
  let chatSnapSessionId = '';
  let chatReplySeen = null, chatReplyPending = '';
  let chatReadingAnchor = null, chatScrollSlack = 0, chatScrollLeading = 0;
  let chatResizeObserver = null;
  const chatJumps = window.lingerInteractions?.chatJumps?.($('messages'), {
    controls: $('chat-history-jumps'), jump: jumpChatHistory, signal: context.life.signal,
  });
  let snapReleaseToken = 0;
  let snapReleaseFor = '';
  // 打开会话的全量帧回来之前不松开定位。缓存里的尾条可能不是最新回复。
  let openFrameSeq = 0;
  let openFrameWait = 0;
  // 列表条数超过正文时补拉；连续旧快照用延迟恢复，不能耗尽次数后永久停在预览。
  let transcriptGapFor = '';
  let transcriptGapTries = 0;
  let transcriptGapRounds = 0;
  let transcriptGapTimer = null;
  context.life.signal.addEventListener('abort', () => clearTimeout(transcriptGapTimer), { once: true });
  /** 翻阅或切换会话后，忽略之前定位的异步回调。 */
  let anchorEpoch = 0;

  const withAuth = (path) => {
    const auth = token
      ? ('k=' + encodeURIComponent(token))
      : ('s=' + encodeURIComponent(accountSession));
    return path + (path.includes('?') ? '&' : '?') +
      auth + '&client=' + encodeURIComponent(clientId) + '&workspaceId=' + encodeURIComponent(context.metadata.workspaceId) + '&generation=' + encodeURIComponent(context.metadata.generation);
  };


  let netInflight = 0;
  let connBusy = false;
  const flightWhy = Object.create(null);
  let flightHoldUntil = 0;
  let flightHoldTimer = 0;
  const FLIGHT_HOLD_MS = 680;
  function paintNet() {
    // Only foreground requests drive the header ring. Background refreshes
    // and presence reports must not make a loaded conversation look busy.
    const app = $('app');
    if (app) app.classList.toggle('is-net', netInflight > 0);
  }
  function flightCovered() {
    // Full-screen loader is for a user-initiated open or send only.
    // `conn` covers the empty first paint, but a frame on screen or a
    // socket that has already come up clears it. Do not keep a hold timer:
    // that timer was turning the overlay back on after the reason ended.
    if (flightWhy.conn && (frame || everConnected)) delete flightWhy.conn;
    return !!(flightWhy.open || flightWhy.send || flightWhy.conn);
  }
  function paintFlight() {
    const el = $('flight-overlay');
    if (!el) return;
    clearTimeout(flightHoldTimer);
    flightHoldTimer = 0;
    const live = flightCovered();
    if (!live) flightHoldUntil = 0;
    el.hidden = !live;
  }
  function flightOn(reason) {
    flightWhy[reason] = 1;
    paintFlight();
  }
  function flightOff(reason) {
    delete flightWhy[reason];
    paintFlight();
  }

  async function api(path, body, options = {}) {
    const foreground = options.background !== true;
    const showProgress = foreground && options.showNetworkProgress !== false;
    if (showProgress) { netInflight += 1; paintNet(); }
    try {
      const res = await fetch(withAuth(path), {
        ...(body === undefined ? {} : {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify(body),
        }),
        signal: options.signal,
        cache: options.cache,
        onDownloadProgress: options.onDownloadProgress,
      });
      if (res.status === 401 || res.status === 403) {
        if (foreground) showToast(res.status === 403
          ? '桌面端已关闭手机同步'
          : (token ? '配对已失效，请重新扫码' : '登录已失效，请重新登录'));
        throw new Error('auth ' + res.status);
      }
      if (res.status === 503) {
        if (foreground) showToast('桌面 Linger 不在线');
        throw new Error('offline');
      }
      if (!res.ok) {
        const payload = await res.json().catch(() => null);
        const retryHeader = res.headers.get('Retry-After');
        const retrySeconds = retryHeader && (/^\d+$/.test(retryHeader) ? Number(retryHeader) : Math.ceil((Date.parse(retryHeader) - Date.now()) / 1000));
        const retryAfterMs = Number(payload && payload.retryAfterMs) || Math.max(0, retrySeconds || 0) * 1000;
        const fallback = res.status === 429 ? '请求过于频繁，请稍后重试（消息内容已保留）' : 'HTTP ' + res.status;
        const missingReplyReceipt = res.status === 404 && payload?.deliveryUnknown === true &&
          path.startsWith('/api/reply-status?');
        const error = new Error(missingReplyReceipt
          ? '桌面端暂时查不到原提交的回执，请先核对原会话'
          : (payload && payload.error) || fallback);
        error.serverResponse = true;
        error.code = payload?.code;
        error.status = res.status;
        error.requestId = payload?.requestId;
        error.retryAfterMs = retryAfterMs;
        error.deliveryUnknown = !!(payload && payload.deliveryUnknown);
        error.deliveryRejected = payload?.deliveryRejected === true;
        error.deliveryCancelled = payload?.deliveryCancelled === true;
        if (missingReplyReceipt && payload.retryOriginal === true) {
          error.retryOriginal = true;
        }
        throw error;
      }
      return await res.json();
    } finally {
      if (showProgress) { netInflight = Math.max(0, netInflight - 1); paintNet(); }
    }
  }

  // A workflow receipt may survive a reload inside this authenticated workspace,
  // but must never be reused after an account, pairing or workspace change.
  api.workflowReceiptScope = () => !context.stopped && !context.frozen && context.scope
    ? JSON.stringify([context.scope, context.identityEpoch, context.metadata?.generation]) : null;
  // Editor drafts survive reconnects and host restarts while staying isolated per account and workspace.
  api.workflowDraftScope = () => !context.stopped && !context.frozen && context.scope
    ? context.scope : null;
  window.lingerMobileApi = api;
  const chatgptLifecycleUi = window.lingerChatgptLifecycle;
  const requestChatgptLifecycle = args => api('/api/chatgpt/lifecycle', args, { background: true });
  const lifecycleSession = () => frame?.sessions?.find(row => row.id === view);
  const lifecycleBlocked = () => !!chatgptLifecycleUi?.blocked(lifecycleSession());
  const lifecyclePanel = chatgptLifecycleUi?.panel({
    context: lifecycleSession,
    request: requestChatgptLifecycle,
    refresh: id => view === id && requestViewFrame(id),
    newSession: session => {
      const snapshot = currentComposerDraft();
      const saved = composerDrafts.get(session.id);
      if (saved?.replyOriginId && sameComposerDraft(saved, snapshot) &&
          !replyDeliveries.get(saved.replyOriginId)?.terminal) {
        showToast('这份草稿的原投递仍待确认，请先核对回执');
        return;
      }
      openLifecycleDraft(session, snapshot);
    },
  });
  function openLifecycleDraft(session, draft) {
    if (clientEngine !== 'chatgpt' || view !== session?.id) return;
    pendingComposeGrokCwd = session.workspace || '';
    const text = [draft.text, draft.review?.body].filter(Boolean).join('\n\n');
    return openComposeSheet(document.activeElement, undefined, { draft: { text, images: draft.images }, transport: session.chatgptTransport, engine: 'chatgpt' });
  }
  const taskResumeControl = window.lingerChatgptResume?.create({
    getContext: taskResumeContext,
    request: args => api('/api/chatgpt/resume', args, { background: true }),
    recoveryRequest: args => api('/api/chatgpt/task-recovery', args, { background: true }),
    onNavigateSession: id => { if (id && view !== id) openSession(id, sessionTitleOf(id)); },
  });
  function taskResumeContext() {
    const session = sessionForView();
    const live = view && lingerMobileComposerLiveOf(frame, view);
    return { session, status: frame?.waitSnapshot?.sessionRuntimeStatuses?.[view]?.status,
      chatgptActiveAccount: frame?.chatgptActiveAccount || null,
      blocked: lifecycleBlocked() || sendingInView() || !view || !!live?.pendingDecision || live?.decisionCount > 0 || outboxItems().length > 0
        || modelSavingInView() };
  }
  function renderTaskResume() { taskResumeControl?.update($('task-resume'), taskResumeContext()); }
  window.lingerReadArtifact = (id, options = {}) => api('/api/artifacts/' + encodeURIComponent(id), undefined, { background: true, ...options });

  async function replyRequest(path, body, timeoutMs) {
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), Math.max(1, timeoutMs));
    try { return await api(path, body, { signal: controller.signal, background: true }); }
    finally { clearTimeout(timer); }
  }

  function receiptPath(id, session) {
    return '/api/reply-status?requestId=' + encodeURIComponent(id) + '&sessionId=' + encodeURIComponent(session);
  }

  async function sendReplyRequest(body, resume = false) {
    const id = body.requestId;
    if (!id) throw Error('提交记录未保存，暂未发送');
    if (activeReplyTasks.has(id)) return activeReplyTasks.get(id);
    const task = recoverReply(body, resume);
    activeReplyTasks.set(id, task);
    try { return await task; }
    finally { activeReplyTasks.delete(id); }
  }

  async function recoverReply(body, resume) {
    const { requestId, sessionId } = body;
    const original = await context.replyRecord?.(requestId);
    if (original?.sessionId && original.sessionId !== sessionId) throw Error('原提交所属会话已变化');
    if (original?.state === 'accepted') return { ok: true, accepted: true, requestId };
    if (original?.state === 'queued') return { ok: true, queued: true, id: original.deliveryId, requestId };
    const deadline = original?.recoverUntil ?? Date.now() + 120000;
    const remaining = () => Math.max(0, deadline - Date.now());
    const unknown = () => Object.assign(Error('未收到桌面确认'), { deliveryUnknown: true, requestId, sessionId });
    const live = () => !context.stopped && !context.frozen && remaining() > 0;
    const expectedLifecycleRevision = original?.expectedLifecycleRevision ?? body.expectedLifecycleRevision;
    const submission = { sessionId, text: body.text, images: (body.images || []).map(({ name, mimeType, data }) => ({ name, mimeType, data })),
      ...(Number.isSafeInteger(expectedLifecycleRevision) ? { expectedLifecycleRevision } : {}),
      ...(typeof body.queue === 'boolean' ? { queue: body.queue } : {}), requestId };
    const path = receiptPath(requestId, sessionId);
    let acknowledged = !!original?.acknowledged, misses = 0, delay = 1000;
    const final = result => result && (!result.requestId || result.requestId === requestId) && !result.pending && !result.deliveryUnknown &&
      (result.ok === true || result.deliveryRejected || result.deliveryCancelled || result.ok === false);

    if (!live()) throw unknown();
    if (!resume && !original?.readFirst) {
      try {
        const result = await replyRequest('/api/reply', submission, Math.min(110000, remaining()));
        if (final(result)) return result;
        acknowledged ||= !!result?.pending && !result.deliveryUnknown;
      } catch (error) {
        if (error.status === 429) delay = Math.max(delay, error.retryAfterMs || 5000);
        else if (!error.deliveryUnknown && (error.deliveryRejected || error.deliveryCancelled ||
          error.serverResponse && error.status >= 400 && error.status < 500 && error.status !== 408) ||
          /^auth (401|403)$/.test(error.message)) throw error;
      }
    }
    while (live()) {
      await new Promise(resolve => setTimeout(resolve, Math.min(delay, remaining())));
      if (!live()) break;
      try {
        const result = await replyRequest(path, undefined, Math.min(10000, remaining()));
        if (final(result)) return result;
        acknowledged ||= !!result?.pending && !result.deliveryUnknown;
        misses = 0;
        delay = Math.min(delay + 500, 5000);
      } catch (error) {
        if (error.deliveryRejected || error.deliveryCancelled) throw error;
        if (/^auth (401|403)$/.test(error.message)) throw unknown();
        if (error.status === 429) { delay = Math.max(1500, error.retryAfterMs || 5000); continue; }
        const missing = error.status === 404 && error.retryOriginal && error.requestId === requestId;
        misses = missing ? misses + 1 : 0;
        delay = Math.min(Math.max(delay + 500, 1500), 5000);
        const originalTarget = frame?.sessions?.find(row => row.id === sessionId);
        if (acknowledged || misses < 2 || !live() || document.hidden || chatgptLifecycleUi?.blocked(originalTarget) ||
            (originalTarget?.chatgptLifecycle?.revision || 0) !== (expectedLifecycleRevision ?? 0) ||
            !await context.claimReplyRetry?.(requestId, sessionId)) continue;
        if (!live()) break;
        misses = 0;
        try {
          const result = await replyRequest('/api/reply?retryOriginal=1', submission, Math.min(110000, remaining()));
          acknowledged ||= !!result?.pending && !result.deliveryUnknown;
        } catch (_) { /* A competing original upload may already be accepted. Read its receipt. */ }
      }
    }
    throw unknown();
  }

  function replyLabel(row, connectionFailed) {
    if (row.stage === 'accepted') return row.firstReplyTiming?.sample ? '已发送 · ' + row.firstReplyTiming.sample.totalMs + ' 毫秒' : '已发送';
    if (row.stage === 'queued') return '发送中 · 等待会话空闲';
    if (row.stage === 'failed') {
      if (!row.terminal) return '发送状态待确认 · 未收到桌面回执';
      if (connectionFailed && row.repairMessage) return row.repairMessage;
      if (connectionFailed) return '电脑端 ChatGPT 暂时无法连接，消息已保留';
      return '发送失败 · ' + row.reason;
    }
    return '发送中';
  }

  function replyConnectionFailed(row) {
    return row.terminal && /^ChatGPT (?:已在运行，但本机调试端口 \d+ 暂不可用|本机调试端口 \d+（IPv4\/IPv6）(?:没开|没有起来))/.test(row.reason);
  }

  function canRetryFailedReply(row, session) {
    return row.stage === 'failed' && row.terminal && !row.missingContent &&
      (row.draft || row.text || row.attachmentIds?.length) &&
      (replyConnectionFailed(row) || lingerMobileSessionIsChatgpt(session) && lingerMobileChatgptTransport(session) === 'desktop');
  }

  function replyConnectionHelp() {
    const help = document.createElement('details');
    help.className = 'msg-delivery-help';
    const summary = document.createElement('summary');
    summary.textContent = '查看修复方法';
    const steps = document.createElement('p');
    steps.textContent = '点「修复连接」，按提示操作。恢复后点「重试发送」。也可以在电脑端 Linger 打开这条会话，点「需处理 → ChatGPT 连接」。如需重启，先保存电脑草稿，等正在运行的任务结束，再点「重启并修复」。连接恢复后回来重试。';
    const diagnostics = document.createElement('details');
    const diagnosticsSummary = document.createElement('summary');
    diagnosticsSummary.textContent = '诊断详情';
    const reason = document.createElement('p');
    reason.className = 'msg-delivery-diagnostic';
    diagnostics.append(diagnosticsSummary, reason);
    help.append(summary, steps, diagnostics);
    return help;
  }

  function paintReplyActions(label, row, connectionFailed) {
    const meta = label.parentElement;
    let controls = meta.querySelector('.msg-delivery-actions');
    const failed = row.stage === 'failed';
    const action = !failed ? '' : !row.terminal ? 'check' : canRetryFailedReply(row, sessionForView()) ? 'retry' : '';
    if (!action && !connectionFailed) { controls?.remove(); return; }
    const variant = action + (connectionFailed ? '-connection' : '');
    if (controls?.dataset.variant !== variant) {
      controls?.remove();
      controls = document.createElement('div');
      controls.className = 'msg-delivery-actions';
      controls.dataset.variant = variant;
      if (connectionFailed) {
        const repair = document.createElement('button');
        repair.type = 'button';
        repair.className = 'msg-delivery-action';
        repair.dataset.replyAction = 'repair';
        controls.append(repair);
      }
      if (action) {
        const button = document.createElement('button');
        button.type = 'button';
        button.className = 'msg-delivery-action';
        button.dataset.replyAction = action;
        controls.append(button);
      }
      if (connectionFailed) controls.append(replyConnectionHelp());
      label.after(controls);
    }
    if (connectionFailed) {
      const repair = controls.querySelector('[data-reply-action="repair"]');
      repair.textContent = row.repairing ? '修复中…' : '修复连接';
      repair.disabled = !!(row.repairing || row.retrying);
      repair.setAttribute('aria-busy', String(!!row.repairing));
      const detail = controls.querySelector('.msg-delivery-diagnostic');
      if (detail.textContent !== row.reason) detail.textContent = row.reason;
    }
    const button = action && controls.querySelector('[data-reply-action="' + action + '"]');
    if (!button) return;
    const retry = action === 'retry';
    const busy = retry ? !!(row.retrying || row.repairing) : !!row.manualCheck;
    const text = retry ? (busy ? '正在重试…' : '重试发送') : (busy ? '正在核对…' : '核对发送状态');
    if (button.textContent !== text) button.textContent = text;
    button.disabled = busy || retry && sendBlockedInView();
    button.setAttribute('aria-busy', String(busy));
  }

  function paintReplyNode(node, row) {
    const meta = node?.querySelector('.msg-meta');
    if (!meta) return;
    let label = meta.querySelector('.msg-delivery');
    if (!label) {
      label = document.createElement('span'); label.className = 'msg-delivery';
      label.setAttribute('role', 'status'); meta.prepend(label);
    }
    const connectionFailed = row.stage === 'failed' && replyConnectionFailed(row);
    const text = replyLabel(row, connectionFailed);
    if (label.textContent !== text) label.textContent = text;
    label.dataset.state = row.stage;
    label.classList.toggle('msg-delivery-unconfirmed', row.stage === 'failed' && !row.terminal);
    if (row.requestId) node.dataset.replyId = row.requestId;
    meta.querySelector('.msg-resend').hidden = row.stage === 'failed';
    paintReplyActions(label, row, connectionFailed);
  }

  function setReplyStage(row, stage, reason = '') {
    if (row.stage === 'accepted' && stage !== 'accepted') return;
    row.stage = stage; row.reason = reason;
    repaintReply(row);
  }

  function repaintReply(row) {
    if (!context.stopped && !context.frozen && view === row.sessionId && replyDeliveries.get(row.requestId) === row) {
      const node = [...$('messages').children].find(el => el.dataset.replyId === row.requestId ||
        row.local && el.dataset.localId === row.local.id || row.echoId && el.dataset.msgId === row.echoId);
      if (node) paintReplyNode(node, row);
    }
  }

  function trackReply(sessionId, requestId, text, images, local = null) {
    let row = replyDeliveries.get(requestId);
    if (!row) {
      row = { sessionId, requestId, createdAt: Date.now(), recoverUntil: Date.now() + 120000 };
      replyDeliveries.set(requestId, row);
    }
    row.draft = { text, images };
    row.body = pendingImageBody(text, images);
    row.local = local || row.local;
    row.nextCheck = 0;
    setReplyStage(row, 'sending');
    return row;
  }

  async function loadReplyDraft(row) {
    if (row.draft) return row.draft;
    if (!row.draftJob) row.draftJob = context.submissionDraft(row.requestId, row.sessionId, true)
      .then(draft => { row.body = pendingImageBody(draft.text, draft.images); return row.draft = draft; })
      .finally(() => { row.draftJob = null; });
    return row.draftJob;
  }

  function deliveryComposerEmpty(sessionId) {
    if (view === sessionId && imageJobs) return false;
    const draft = view === sessionId ? currentComposerDraft() : composerDrafts.get(sessionId);
    return !draft?.text && !draft?.images?.length && !draft?.review;
  }

  async function failReplyDelivery(row, reason) {
    if (row.stage === 'accepted' || context.stopped || context.frozen) return;
    reason = reason || '未收到桌面确认';
    setReplyStage(row, 'failed', reason);
    if (row.failing) return row.failing;
    row.failing = (async () => {
      let draft;
      try { draft = await loadReplyDraft(row); } catch (_) { /* A legacy summary may be all that survived. */ }
      if (context.stopped || context.frozen || row.stage !== 'failed') return;
      const restore = !!draft && deliveryComposerEmpty(row.sessionId);
      const saved = await context.failReply?.(row.requestId, row.sessionId, row.reason, restore);
      if (context.stopped || context.frozen) return;
      if (saved?.state === 'accepted' || saved?.state === 'queued') {
        settleReplyNotice(row.requestId, saved.state); return;
      }
      if (saved?.state === 'rejected' && !row.terminal) {
        row.terminal = true;
        repaintReply(row);
      }
      if ((saved?.revision || !context.failReply && restore) && restore && row.stage === 'failed' && deliveryComposerEmpty(row.sessionId)) {
        const { text, images, review, instruction } = draft;
        composerDrafts.set(row.sessionId, { text: review ? instruction : text, review, images, replyOriginId: row.requestId });
        if (view === row.sessionId) {
          const box = $('messages');
          const label = box.querySelector('[data-reply-id="' + CSS.escape(row.requestId) + '"] .msg-delivery');
          const bottom = label?.getBoundingClientRect().bottom;
          const wasVisible = bottom > box.getBoundingClientRect().top && bottom <= box.getBoundingClientRect().bottom + 1;
          showComposerDraft(row.sessionId);
          if (wasVisible) {
            box.scrollTop += Math.max(0, label.getBoundingClientRect().bottom - box.getBoundingClientRect().bottom + 4);
            rememberChatPosition();
          }
        }
      }
    })();
    try { await row.failing; } finally { row.failing = null; }
  }

  function settleReplyNotice(id, state, result = {}) {
    const row = replyDeliveries.get(id);
    if (!row) return;
    if (state === 'accepted') {
      if (row.firstReplyTiming && result.ok && !result.queued && !result.pending && !result.deliveryUnknown
        && !result.deliveryRejected && !result.deliveryCancelled
        && (!result.requestId || result.requestId === id) && (!result.sessionId || result.sessionId === row.sessionId)) {
        context.syncDiagnostics.acceptFirstReply(row.firstReplyTiming);
      }
      if (row.local) row.local.queued = false;
      setReplyStage(row, 'accepted');
      const draft = composerDrafts.get(row.sessionId);
      if (draft?.replyOriginId === id) consumeSubmittedComposer(row.sessionId, draft);
      if (row.echoId) releaseDeliveredContent(row);
    } else if (state === 'queued') setReplyStage(row, 'queued');
    else if (state === 'cancelled' || state === 'dismissed') {
      if (row.local) retractPending(row.local);
      replyDeliveries.delete(id);
    } else if (state === 'rejected' && !activeReplyTasks.has(id)) {
      row.terminal = true;
      failReplyDelivery(row, result.error || row.reason || '桌面拒绝了这条消息').catch(console.warn);
    }
  }

  function recallReply(row) {
    if (context.stopped || context.frozen || view !== row.sessionId || row.echoId || row.local) return;
    if (!row.body && row.attachmentIds?.length && !row.missingContent) {
      if (!row.draftJob) loadReplyDraft(row).catch(() => { row.missingContent = true; }).finally(() => recallReply(row));
      return;
    }
    const messages = sessionForView()?.messages || [];
    const anchor = row.afterId ? messages.findIndex(m => m.id === row.afterId) : -1;
    const preceding = anchor >= 0 ? messages.slice(0, anchor + 1) : messages.filter(m => Number(m.ts) < row.createdAt);
    row.local = { id: 'pending-' + row.requestId, requestId: row.requestId, sessionId: row.sessionId,
      ts: row.createdAt, text: row.body || row.text || row.caption || '图片消息', knownIds: preceding.filter(m => m.role === 'user').map(m => m.id),
      knownMessageIds: preceding.map(m => m.id) };
    pendingSends.push(row.local);
    if (!linkDeliveryEcho(row, messages)) appendPendingNode($('messages'), row.local);
  }

  function linkDeliveryEcho(row, messages) {
    if (row.echoId) return messages.some(message => message.id === row.echoId);
    if (!row.local || !row.body || row.terminal && row.stage === 'failed') return false;
    const known = row.local.knownIds;
    const anchor = row.afterId ? messages.findIndex(message => message.id === row.afterId) : -1;
    const match = messages.find((m, index) => m.role === 'user' && m.id && !known.includes(m.id) &&
      (!m.requestId || m.requestId === row.requestId) &&
      (anchor >= 0 ? index > anchor : !row.createdAt || Number(m.ts) >= row.createdAt - 1500) &&
      ![...replyDeliveries.values()].some(other => other !== row && other.sessionId === row.sessionId && other.echoId === m.id) &&
      (lingerMobileNormalizeBody(m.body).trim() === lingerMobileNormalizeBody(row.body).trim() ||
       row.body.includes('](data:image/') && pendingBodyMatches(m.body, row.body)));
    if (match && !row.echoId) {
      row.echoId = match.id;
      context.confirmReplyEcho?.(row.requestId, row.sessionId).catch(console.warn);
      if (row.stage === 'accepted') releaseDeliveredContent(row);
    }
    return !!match;
  }

  function releaseDeliveredContent(row) {
    row.draft = null;
    row.local = null;
    row.body = '';
    row.text = '';
  }

  function renderReplyDeliveries() {
    if (view) for (const row of replyDeliveries.values()) if (row.sessionId === view) recallReply(row);
  }

  function recheckReply(row) {
    if (row.checking) return row.checking;
    row.checking = (async () => {
      try {
        let result;
        if (row.stage === 'sending' && row.recoverUntil > Date.now() && !row.failedAt) {
          const { text, images } = await loadReplyDraft(row);
          if (context.stopped || context.frozen) return;
          result = await sendReplyRequest({ text, images, requestId: row.requestId, sessionId: row.sessionId,
            ...(typeof row.queue === 'boolean' ? { queue: row.queue } : {}) }, true);
        } else {
          result = await replyRequest(receiptPath(row.requestId, row.sessionId), undefined, 10000);
        }
        if (context.stopped || context.frozen || result.requestId && result.requestId !== row.requestId) return;
        if (result.deliveryCancelled) { settleReplyNotice(row.requestId, 'cancelled'); return; }
        if (result.ok && !result.pending && !result.deliveryUnknown) settleReplyNotice(row.requestId, result.queued ? 'queued' : 'accepted');
        else if (result.deliveryRejected) {
          row.terminal = true;
          await failReplyDelivery(row, result.error || '桌面拒绝了这条消息');
        } else if (row.stage === 'sending' || result.deliveryUnknown && row.stage === 'queued') await failReplyDelivery(row);
        if (row.stage === 'accepted' && view === row.sessionId) requestViewFrame(row.sessionId);
      } catch (error) {
        if (error.requestId && error.requestId !== row.requestId) return;
        if (error.deliveryRejected) {
          row.terminal = true;
          await failReplyDelivery(row, error.message);
        } else if (row.stage === 'sending') await failReplyDelivery(row);
      }
    })().finally(() => {
      row.checking = null;
      row.checkDelay = Math.min(60000, (row.checkDelay || 2500) * 2);
      row.nextCheck = Date.now() + row.checkDelay;
    });
    return row.checking;
  }

  async function checkFailedReply(row) {
    if (row.stage !== 'failed' || row.terminal || row.manualCheck) return;
    row.manualCheck = true;
    repaintReply(row);
    try {
      await recheckReply(row);
      if (!context.stopped && !context.frozen && view === row.sessionId &&
          replyDeliveries.get(row.requestId) === row && row.stage === 'failed' && !row.terminal) {
        showToast('仍未收到桌面回执，请稍后再核对');
      }
    } finally {
      row.manualCheck = false;
      repaintReply(row);
    }
  }

  function recheckUnknownReplies() {
    if (context.stopped || context.frozen || document.hidden) return;
    const candidates = [...replyDeliveries.values()];
    let slots = 2 - candidates.filter(row => row.checking).length;
    for (const row of candidates.sort((a,b) => Number(b.sessionId === view) - Number(a.sessionId === view))) {
      if (slots <= 0) break;
      if (row.checking || row.foreground || row.stage === 'accepted' || row.terminal || activeReplyTasks.has(row.requestId) || row.nextCheck > Date.now()) continue;
      slots--; recheckReply(row).catch(console.warn);
    }
  }

  async function restoreReplyDeliveries() {
    let legacy = [];
    try { legacy = JSON.parse(localStorage.getItem('linger.mobile.deliveryUnknown.v1') || '[]'); } catch (_) {}
    const records = await context.pendingReplyReceipts?.() || [];
    const durable = new Set(records.map(row => row.requestId));
    for (const item of [...records, ...(Array.isArray(legacy) ? legacy.filter(row => row && !durable.has(row.requestId)) : [])]) {
      if (typeof item.requestId !== 'string' || typeof item.sessionId !== 'string' || replyDeliveries.has(item.requestId)) continue;
      if (!durable.has(item.requestId) && ['accepted','cancelled','dismissed'].includes(await context.replyReceiptState?.(item.requestId, item.sessionId))) continue;
      const failed = item.state === 'rejected' || !!item.failedAt;
      const row = { ...item, stage: item.state === 'accepted' ? 'accepted' : failed ? 'failed' : item.state === 'queued' ? 'queued' : 'sending',
        reason: item.failureReason || '未收到桌面确认', createdAt: item.createdAt || Date.now(), terminal: item.state === 'rejected' };
      if (!item.attachmentIds?.length && typeof item.text === 'string') {
        row.draft = { text: item.text, images: [], review: item.review, instruction: item.instruction };
        row.body = item.text;
      }
      replyDeliveries.set(row.requestId, row);
      if (failed && !item.restoreHandled) failReplyDelivery(row, row.reason).catch(console.warn);
    }
    renderReplyDeliveries(); recheckUnknownReplies();
  }

  // ---- 小工具 -------------------------------------------------------------
  function fmtTime(ts) {
    if (!ts) return '';
    const d = new Date(ts);
    const now = new Date();
    const sameDay = d.toDateString() === now.toDateString();
    const two = (n) => String(n).padStart(2, '0');
    return sameDay
      ? two(d.getHours()) + ':' + two(d.getMinutes())
      : (d.getMonth() + 1) + '-' + d.getDate();
  }

  /**
   * Operation results stay on their surface. Conversation notifications keep
   * their independent showTurnNotice lifecycle.
   */
  function showToast(text, opts) {
    const tone = typeof opts === 'string' ? opts : opts?.tone;
    const options = typeof opts === 'object' ? opts : {};
    const chatgptNotReady = 'ChatGPT 新聊天页面尚未就绪，请稍后重试；本次内容未发送';
    if (typeof text === 'string' && text.startsWith(chatgptNotReady)) {
      window.lingerInteractions?.notify(text, 'error', {
        ...options,
        title: '消息未发送',
        summary: 'ChatGPT 新聊天尚未就绪，请稍后重试。' + text.slice(chatgptNotReady.length),
        autoDismissMs: text === chatgptNotReady ? 2000 : undefined,
      });
      return;
    }
    // Callers with a confirmed result use showSuccess. Missing/ambiguous
    // outcomes remain visible, independent of names and wording in the message.
    window.lingerInteractions?.notify(text, tone || 'warning', options);
  }
  function showSuccess(text, opts = {}) {
    window.lingerInteractions?.notify(text, 'success', { ...opts, confirmed: true });
  }

  // ---- 完成提醒 ---------------------------------------------------------------
  // 「回来了」= 会话从回复中 / 无状态变成 waitingUser。前台正在看的会话不弹页面内卡片
  //（等待条本身就是提醒）。页面在后台时，正在看的这场也要系统通知：人看不到等待条。
  // 首帧与重连后的首帧只记状态不提醒——那是全量快照，不是事件。
  let prevStatuses = null;
  // Keep the last observed waiting round across missing status frames and SSE
  // reconnects. A full snapshot replay is not another completed turn.
  const noticedTurns = new Map();
  /**
   * 「看过的轮次」台账：sessionId → 你进去看过的那一轮等待的 `since`。存 localStorage，
   * 所以刷新页面、重连、第二天再打开都还认得。
   *
   * 未读**不是**存出来的，是每次现算的（`lingerMobileUnreadSessions`：在等 ∧ 台账里没有
   * 这一轮）。这样「未读」在任何时刻问都得到同一个答案——不像跨帧跃迁那样只在
   * 「回来的那一瞬」成立、刷新一下就全没了。
   *
   * 出口两个：顶栏那个 chip（`renderBadge`）说得出有几条，行上那枚圆点（`sessionItem`）
   * 说得出是哪几条。
   */
  const LINGER_SEEN_TURNS_KEY = 'linger.mobile.seenTurns.v1';
  let seenTurns = lingerMobileParseSeenTurns(localStorage.getItem(LINGER_SEEN_TURNS_KEY));

  /** 当前未读的会话 id。渲染与角标共用这一个口，两者不可能各算一套。 */
  function unreadIds() {
    return lingerMobileFrameUnreadIds(frame, seenTurns);
  }

  function listedUnreadSessions() {
    const unread = new Set(unreadIds());
    return [...ordinaryChats(frame?.sessions || []), ...workflowRows(unread)]
      .filter(session => session.workflowUnread || unread.has(session.id));
  }

  /**
   * 上一次真画出列表时的未读集合。列表每帧整张 replaceChildren，行上那枚气泡的弹入动画
   * 要是直接挂在类上，每来一帧就重弹一次；所以只给「这一帧刚变成未读」的（在 unreadSet 里、
   * 不在这里）挂 `pop`。只在 renderList 真的画了之后更新——拖动中欠下的那一帧不算画过。
   */
  let poppedUnread = new Set();

  /**
   * 「这一轮我看过了」。进会话时记下它当前那一轮的 `since`。
   *
   * 没有 `since`（状态表里没这条 = 不在等待）时记 `Date.now()`：下次它真的回来时
   * `since` 会更大，仍然算未读。
   */
  function markSeen(sessionId) {
    if (!sessionId) return false;
    const st = runtimeStatusOf(sessionId);
    const since = (st && Number(st.since)) || Date.now();
    if (Number(seenTurns[sessionId]) === since) return false;
    seenTurns = { ...seenTurns, [sessionId]: since };
    persistSeenTurns();
    return true;
  }

  function persistSeenTurns() {
    const stored = lingerMobileParseSeenTurns(localStorage.getItem(LINGER_SEEN_TURNS_KEY));
    for (const [id, since] of Object.entries(stored)) {
      if (!(id in seenTurns) || Number(seenTurns[id]) < since) seenTurns[id] = since;
    }
    seenTurns = lingerMobilePruneSeenTurns(
      seenTurns, ((frame && frame.sessions) || []).map((s) => s && s.id));
    try {
      localStorage.setItem(LINGER_SEEN_TURNS_KEY, JSON.stringify(seenTurns));
    } catch (e) { /* 隐私模式写不了就算了，退化成内存态 */ }
  }

  function sessionTitleOf(id) {
    const meta = frame && frame.sessions && frame.sessions.find((s) => s.id === id);
    return (meta && (meta.title || meta.id)) || id;
  }

  function renderBadge() {
    const n = listedUnreadSessions().length;
    if (frame) context.reportUnread?.(n);
    document.title = (n ? '(' + n + ') ' : '') + 'Linger';
    const badge = $('turn-badge');
    badge.hidden = n === 0;
    badge.toggleAttribute('data-many-unread', n >= 10);
    badge.querySelector('.unread-badge-count').textContent = n ? (n > 99 ? '99+' : n) : '';
    badge.setAttribute('aria-label', '查看全部客户端的 ' + n + ' 个未读会话');
    if (!n) closeUnreadPanel();
    else if (!$('unread-panel').hidden) renderUnreadPanel();
  }

  let unreadExit = null;
  let unreadEnter = null;
  function clearUnreadExit() {
    if (!unreadExit) return;
    unreadExit.animation.cancel();
    unreadExit.node.remove();
    unreadExit = null;
  }

  function closeUnreadPanel(restoreFocus = false) {
    const panel = $('unread-panel');
    const hadFocus = panel.contains(document.activeElement);
    if (!panel.hidden && !matchMedia('(prefers-reduced-motion: reduce)').matches && panel.animate) {
      clearUnreadExit();
      // The live panel stops receiving input immediately; only its inert visual fades out.
      const style = getComputedStyle(panel);
      const ghost = panel.cloneNode(true);
      ghost.removeAttribute('id');
      ghost.querySelectorAll('[id]').forEach(node => node.removeAttribute('id'));
      ghost.setAttribute('aria-hidden', 'true');
      ghost.inert = true;
      ghost.style.pointerEvents = 'none';
      ghost.style.opacity = style.opacity;
      ghost.style.transform = style.transform;
      panel.parentElement.append(ghost);
      const animation = ghost.animate([
        { opacity: style.opacity, transform: style.transform },
        { opacity: 0, transform: 'translateY(-4px) scale(.985)' }
      ], { duration: 120, easing: 'cubic-bezier(.2,0,0,1)', fill: 'forwards' });
      const exit = unreadExit = { node: ghost, animation };
      animation.finished.then(() => { ghost.remove(); if (unreadExit === exit) unreadExit = null; }).catch(() => {});
    }
    unreadEnter?.cancel();
    unreadEnter = null;
    panel.hidden = true;
    $('turn-badge').setAttribute('aria-expanded', 'false');
    if (restoreFocus || hadFocus) {
      ($('turn-badge').hidden ? $('engine-more') : $('turn-badge'))?.focus({ preventScroll: true });
    }
  }

  function renderUnreadPanel() {
    const panel = $('unread-panel');
    const sessions = listedUnreadSessions()
      .sort((a, b) => (Number(b.lastTs) || 0) - (Number(a.lastTs) || 0));
    const list = $('unread-list');
    const signature = JSON.stringify(sessions.map(session => [session.id, session.title, session.platform]));
    if (list.dataset.signature !== signature) {
    list.dataset.signature = signature;
    // State frames may arrive while using the keyboard: keep focus and scroll stable.
    const focusedId = list.contains(document.activeElement) ? document.activeElement.dataset.unreadSession : null;
    const scrollTop = list.scrollTop;
    list.replaceChildren(...sessions.map(session => {
      const engine = lingerMobileEngineOptions().find(opt => lingerMobileSessionMatchesEngine(session, opt.value));
      const row = document.createElement('button');
      row.type = 'button';
      row.className = 'unread-item';
      row.dataset.unreadSession = session.id;
      const copy = document.createElement('span');
      copy.className = 'unread-item-copy';
      const title = document.createElement('span');
      title.className = 'unread-item-title';
      title.textContent = session.title || session.id;
      const meta = document.createElement('span');
      meta.className = 'unread-item-meta';
      meta.textContent = engine?.label || session.platform || '其他客户端';
      copy.append(title, meta);
      row.append(lingerMobileClientIcon(engine?.value || session.platform), copy);
      return row;
    }));
    if (focusedId) {
      const target = Array.from(list.children).find(row => row.dataset.unreadSession === focusedId);
      (target || $('unread-close')).focus({ preventScroll: true });
    }
    list.scrollTop = scrollTop;
    }
    const top = Math.round($('turn-badge').getBoundingClientRect().bottom + 8);
    panel.style.setProperty('--unread-panel-top', top + 'px');
  }

  function toggleUnreadPanel() {
    if (!$('unread-panel').hidden) { closeUnreadPanel(true); return; }
    const from = unreadExit ? { opacity: getComputedStyle(unreadExit.node).opacity, transform: getComputedStyle(unreadExit.node).transform }
      : { opacity: 0, transform: 'translateY(-6px) scale(.985)' };
    clearUnreadExit();
    engineMoreOpen = false;
    renderEngineFilter();
    hideTurnNotice();
    renderUnreadPanel();
    $('unread-panel').hidden = false;
    if (!matchMedia('(prefers-reduced-motion: reduce)').matches && $('unread-panel').animate) {
      unreadEnter = $('unread-panel').animate([from, { opacity: 1, transform: 'translateY(0) scale(1)' }],
        { duration: 180, easing: 'cubic-bezier(.16,1,.3,1)' });
    }
    $('turn-badge').setAttribute('aria-expanded', 'true');
    $('unread-close').focus({ preventScroll: true });
  }

  // ---- 「回来了」小提示：右上角贴顶栏下，整张可点，几秒后自己走 ---------------
  // 不挡正在看的内容（新消息与输入框都在底部）。可见期间又有别的会话回来就并成一条：
  // 单条点了直达那个会话，多条点了回列表——列表上每一行都有未读圆点。
  const TURN_NOTICE_MS = 5000;
  let turnNoticeTimer = null;
  let turnNoticeIds = [];

  /** 贴到当前可见顶栏的正下方。量不到顶栏（配对页）就交给 CSS 兜底值。 */
  function positionTurnNotice() {
    const el = $('turn-notice');
    const bar = document.querySelector('.screen:not([hidden]) > .topbar:not([hidden])');
    if (bar) el.style.top = Math.round(bar.getBoundingClientRect().bottom + 8) + 'px';
    else el.style.removeProperty('top');
  }

  function showTurnNotice(ids) {
    turnNoticeIds = [...new Set([...turnNoticeIds, ...ids])];
    const single = turnNoticeIds.length === 1;
    $('turn-notice-title').textContent = single
      ? sessionTitleOf(turnNoticeIds[0])
      : turnNoticeIds.length + ' 个会话回来了';
    $('turn-notice-sub').textContent = single ? '回来了，等你回复 · 点击查看' : '等你回复 · 点击回列表';
    positionTurnNotice();
    $('turn-notice').classList.add('show');
    clearTimeout(turnNoticeTimer);
    turnNoticeTimer = setTimeout(hideTurnNotice, TURN_NOTICE_MS);
  }

  function hideTurnNotice() {
    clearTimeout(turnNoticeTimer);
    turnNoticeTimer = null;
    turnNoticeIds = [];
    $('turn-notice').classList.remove('show');
  }

  /**
   * 「回来了」提醒。一帧里同时回来好几个就聚合成一条；提示卡片、振动、后台时的系统通知各走各的。
   */
  function notifyTurns(ids) {
    if (ids.length === 0) return;
    // 未读现算（在等 ∧ 台账里没这一轮），这里不用往集合里塞——刚回来的那条必然满足。
    renderBadge();
    showTurnNotice(ids);
    if (navigator.vibrate) {
      try { navigator.vibrate([40, 60, 40]); } catch (e) { /* 不支持就算了 */ }
    }
    // 页面切了后台但 JS 还活着（Android）：由 SW 弹系统通知。iOS 后台页面是冻结的，
    // 到不了这里——那边靠桌面推送（push.js / sw.js），回复完成就推，不看前后台。
    showBackgroundSystemNotice(ids);
  }

  /** 后台系统通知。没订阅、系统拒了通知权限时 showLocal 自己返回，这里不加第二道门。 */
  function showBackgroundSystemNotice(ids) {
    if (!document.hidden || !window.lingerPush) return;
    for (const id of ids) {
      window.lingerPush.showLocal('Linger · ' + sessionTitleOf(id), '回来了，等你回复', 'linger-turn-' + id, id)
        .catch(() => {});
    }
  }

  function detectTurns(nextStatuses) {
    const listed = lingerMobileListedRuntimeStatuses(ordinaryChats(frame?.sessions || []), nextStatuses);
    const next = Object.fromEntries(Object.entries(listed).map(([id, st]) =>
      [id, lingerMobileHasPendingDecision(frame, id) ? { ...st, interactionKind: 'decision' } : st]));
    let turned = [];
    if (prevStatuses) {
      const armed = busyPendingIds();
      turned = lingerMobileTurnedSessions(prevStatuses, next).filter((id) => {
        if (armed.has(id)) return false;
        const since = Number(next[id].since) || 0;
        if (!noticedTurns.has(id)) return true;
        return since > 0 ? since > noticedTurns.get(id) : prevStatuses[id]?.status === 'replying';
      });
    }
    // Seed initial/reconnected waits as observed too, and retain high-water
    // marks while a status is absent. DND/auto-reply must not defer old alerts.
    for (const [id, st] of Object.entries(next)) {
      if (st.status === 'waitingUser' && st.interactionKind !== 'decision') {
        noticedTurns.set(id, Math.max(noticedTurns.get(id) || 0, Number(st.since) || 0));
      }
    }
    const remaining = turnNoticeIds.filter((id) => next[id]?.status === 'waitingUser' && next[id]?.interactionKind !== 'decision');
    if (remaining.length !== turnNoticeIds.length) {
      hideTurnNotice();
      if (remaining.length) showTurnNotice(remaining);
    }
    if (prevStatuses) {
      // 免打扰：一道门关掉页面内全部出口——提示音、提示卡片、振动、后台本地通知。
      // 未读角标在门外照常重算：「别吵我」不等于「别让我知道」。锁屏推送那个出口在桌面
      //（push_targets_for_turn），由 toggleDnd 经 /api/push/mute 同步过去。
      if (!dndEnabled) {
        // 提示音连正在看的会话也响：手机放在桌上时，等待条本身叫不动人。
        if (turned.length > 0 && !document.hidden) playChime();
        // 前台卡片仍跳过正在看的这场。后台系统通知用完整列表，连这场也弹。
        notifyTurns(lingerMobileAlertIds(turned, view, false));
        if (document.hidden) showBackgroundSystemNotice(turned.filter((id) => id === view));
      }
    }
    // 角标每帧重算：判据里就带着「还在等吗」，桌面那边先回掉的自然掉出去，
    // 不再需要一个单独的清理循环（`render()` 也会调 renderBadge，这里是为了
    // notifyTurns 那条路径上先有正确的数字）。
    renderBadge();
    prevStatuses = next;
    return turned;
  }

  // ---- 提醒设置：锁屏推送（push.js）+ 前台提示音 ----------------------------
  const LINGER_SOUND_STORAGE_KEY = 'linger.mobile.sound.v1';
  let soundEnabled = localStorage.getItem(LINGER_SOUND_STORAGE_KEY) === '1';
  // 免打扰。手机这份是权威：页面内四个出口直接看它；桌面那份（推送门）由 toggleDnd 同步、
  // 每次上报订阅时随体带上（push.js 的 isMuted），所以桌面永远不会比手机「更静」。
  const LINGER_DND_STORAGE_KEY = 'linger.mobile.dnd.v1';
  let dndEnabled = localStorage.getItem(LINGER_DND_STORAGE_KEY) === '1';
  const CHIME_PROFILE_KEY = 'linger.mobile.sound.profile.v1';
  let chimeProfile = localStorage.getItem(CHIME_PROFILE_KEY);
  if (!Object.hasOwn(lingerMobileChimeOptions, chimeProfile)) chimeProfile = 'default';
  let chime = null, chimeUrl = null, loadedProfile = null;
  let cancelChimeUnlock = () => {};

  function ensureChime() {
    if (!chime) {
      chime = new Audio();
      chime.preload = 'auto';
    }
    if (loadedProfile !== chimeProfile) {
      if (chimeUrl) URL.revokeObjectURL(chimeUrl);
      chimeUrl = URL.createObjectURL(new Blob([lingerMobileChimeWav(chimeProfile)], { type: 'audio/wav' }));
      chime.src = chimeUrl;
      loadedProfile = chimeProfile;
    }
    return chime;
  }

  function playChime() {
    if (!soundEnabled) return;
    const audio = ensureChime();
    audio.muted = false;
    try { audio.currentTime = 0; } catch (e) { /* 元数据还没到，从头放就是从头 */ }
    audio.play().catch(() => { /* 还没被手势解锁：这次不响，下次点过页面就好 */ });
  }

  /**
   * iOS 要先在用户手势里放过一次，之后才允许程序自己放。上次开着提示音的话，本次页面
   * 第一次点按就静音地放一下把元素解锁，用户听不到。
   */
  function unlockChimeOnFirstGesture() {
    if (!soundEnabled) return;
    const unlock = (event) => {
      // The Preview click itself unlocks playback; do not mute that cue.
      if (event.target?.closest?.('[data-reply-sound-preview]')) return;
      cancelChimeUnlock();
      const audio = ensureChime();
      audio.muted = true;
      audio.play()
        .then(() => { audio.pause(); audio.currentTime = 0; audio.muted = false; })
        .catch(() => { audio.muted = false; });
    };
    document.addEventListener('touchend', unlock, { passive: true });
    document.addEventListener('click', unlock);
    cancelChimeUnlock = () => {
      document.removeEventListener('touchend', unlock);
      document.removeEventListener('click', unlock);
    };
  }

  const ALERTS_STATUS_TEXT = {
    'need-https': '这个地址是局域网 http，浏览器不允许锁屏提醒。用桌面配对页里的「远程地址」（https）重新打开并添加到主屏幕。',
    'need-home-screen': '在 Safari 里点「分享」→「添加到主屏幕」，从主屏幕图标打开 Linger 后再来这里开启。',
    unsupported: '这个浏览器不支持锁屏提醒。iPhone 需要 iOS 16.4 以上，并把 Linger 添加到主屏幕。',
    denied: '通知权限已被拒绝。到 设置 → 通知 → Linger 打开后再试。',
    ready: '开启后，回复完成就会推系统通知，页面在后台也推。免打扰和系统通知权限会挡住。',
    'ready-stale': '桌面的推送密钥换过了，需要重新开启一次。',
    subscribed: '已开启。回复完成会推系统通知，页面在后台也推。免打扰打开时不推。',
  };

  const { view: alertsView, trigger: alertsTrigger } = context.accountAlerts;
  const alertControl = id => alertsView.querySelector('#' + id);
  const alertsAreCurrent = () => alertsView.isConnected && !context.life.signal.aborted;

  function renderAlerts() {
    if (!alertsAreCurrent()) return;
    const push = window.lingerPush;
    const cap = push ? push.capability() : 'unsupported';
    alertsTrigger.classList.toggle('is-on', cap === 'subscribed');
    alertsTrigger.classList.toggle('is-dnd', dndEnabled);
    const key = cap === 'ready' && push.keyChanged() ? 'ready-stale' : cap;
    alertControl('alerts-push-status').textContent = ALERTS_STATUS_TEXT[key] || '';
    alertControl('alerts-enable').hidden = cap !== 'ready';
    alertControl('alerts-test').hidden = cap !== 'subscribed';
    alertControl('alerts-disable').hidden = cap !== 'subscribed';
    alertControl('alerts-sound').checked = soundEnabled;
    alertControl('alerts-dnd').checked = dndEnabled;
  }

  let alertsPending = false;
  async function alertsAction(id, label, work) {
    if (alertsPending || !alertsAreCurrent() || context.frozen) return;
    alertsPending = true;
    const btn = alertControl(id), previous = btn.textContent;
    const controls = ['alerts-enable', 'alerts-test', 'alerts-disable'].map(alertControl);
    controls.forEach(n => { n.disabled = true; });
    btn.textContent = label;
    window.lingerInteractions?.busy(btn, true);
    try { await work(); }
    catch (error) { if (alertsAreCurrent()) showToast('没有完成：' + (error?.message || String(error))); }
    finally {
      alertsPending = false;
      btn.textContent = previous;
      window.lingerInteractions?.busy(btn, false);
      controls.forEach(n => { n.disabled = false; });
      renderAlerts();
    }
  }
  async function enableAlerts() {
    return alertsAction('alerts-enable', '正在开启…', async () => {
      const result = await window.lingerPush.enable();
      if (!alertsAreCurrent()) return;
      if (result.ok) showSuccess('已开启锁屏提醒', { target: alertControl('alerts-enable') }); else showToast('没开成：' + result.reason);
    });
  }

  async function testAlerts() {
    return alertsAction('alerts-test', '正在安排测试…', async () => {
      const result = await window.lingerPush.test();
      if (!alertsAreCurrent()) return;
      if (result.ok) showSuccess(Math.round(result.delayMs / 1000) + ' 秒后推送测试通知，现在可以锁屏了', { target: alertControl('alerts-test') });
      else showToast('推不出去：' + result.reason);
    });
  }

  async function disableAlerts() {
    return alertsAction('alerts-disable', '正在关闭…', async () => {
    const result = await window.lingerPush.disable();
    if (result.ok) showSuccess('已关闭锁屏提醒', { target: alertControl('alerts-disable') }); else showToast('没关成：' + result.reason);
    });
  }

  function toggleSound(ev) {
    if (!alertsAreCurrent() || context.frozen) return;
    soundEnabled = ev.target.checked;
    localStorage.setItem(LINGER_SOUND_STORAGE_KEY, soundEnabled ? '1' : '0');
    if (!soundEnabled) return;
    // 这次点击就是解锁手势：顺便放一声当确认。
    const audio = ensureChime();
    audio.muted = false;
    audio.play().catch(() => { if (alertsAreCurrent()) showToast('浏览器没放出声音，再点一次试试'); });
  }

  /**
   * 免打扰开关。本机四个出口立刻生效（detectTurns 看 dndEnabled）；推送的门在桌面，同步过去——
   * 同步失败时如实说「锁屏推送可能仍会来」，下次页面加载订阅对账会带上 muted 自愈（push.js）。
   */
  async function toggleDnd(ev) {
    if (!alertsAreCurrent() || context.frozen) return;
    dndEnabled = ev.target.checked;
    localStorage.setItem(LINGER_DND_STORAGE_KEY, dndEnabled ? '1' : '0');
    renderAlerts();
    const synced = window.lingerPush ? await window.lingerPush.setMuted(dndEnabled) : { ok: true };
    if (!alertsAreCurrent()) return;
    if (synced.ok) {
      showSuccess(dndEnabled ? '已开启免打扰：回复完成时不再提醒，未读照常' : '已关闭免打扰');
    } else if (dndEnabled) {
      showToast('本机已静音，但桌面没同步到，锁屏推送可能仍会来：' + synced.reason, { duration: 5000 });
    } else {
      showToast('桌面没同步到：' + synced.reason, { duration: 5000 });
    }
  }

  // 通知点进来 / SW 转过来的「打开某会话」：首帧没到就先记着，到了再开。
  let pendingOpen = null;

  function openPendingSession() {
    if (!pendingOpen || !frame) return;
    const id = pendingOpen;
    // 通知可能先于列表帧抵达；保留到目标元数据到齐，再校正客户端和列表。
    if ((frame.sessions || []).some(session => session.id === id)) pendingOpen = null;
    revealTurnSessions([id]);
    if (view !== id) openSession(id, sessionTitleOf(id));
  }

  /**
   * 页面可见性上报：切后台/锁屏 → 桌面才给这台手机推系统通知。
   * 切后台那一刻页面随时会被冻结，普通 fetch 可能发不出去，用 sendBeacon（服务端不看
   * Content-Type，body 是 JSON 就行）；回到前台用普通请求。
   */
  function reportVisibility(hidden) {
    const isHidden = typeof hidden === 'boolean' ? hidden : document.hidden;
    const body = { sessionId: view, hidden: isHidden };
    if (isHidden && navigator.sendBeacon) {
      try {
        navigator.sendBeacon(withAuth('/api/view'), new Blob([JSON.stringify(body)], { type: 'application/json' }));
        return;
      } catch (e) { /* 退回普通请求 */ }
    }
    api('/api/view', body, { background: true }).catch(() => {});
  }

  // 全量历史还在路上时，列表帧的 sessionFronts 先顶上，避免先画成「没有等待」。
  const waitOf = (sessionId) => lingerMobileWaitForSession(frame, sessionId, view);

  /** 列表已经标着等待回复，但这一会话的全量帧还没回来。 */
  function listKnowsWait(sessionId) {
    if (!sessionId || (frame && frame.viewSessionId === sessionId)) return false;
    const session = sessionId === view ? (sessionForView() || { id: sessionId }) : { id: sessionId };
    return lingerMobileSessionStatusKind(runtimeStatusOf(sessionId), session) === 'waitingUser';
  }

  // ---- 会话列表（按项目分组） --------------------------------------------
  let searchQuery = '';
  /** Record whether the reply in progress belongs to a Review the user is reading. */
  let replyListReturn = null;
  let statusFilter = lingerMobileParseStatusFilter(
    localStorage.getItem(LINGER_STATUS_FILTER_STORAGE_KEY));
  let statusFilterUserSelected = false;
  let collapsedGroups = lingerMobileParseCollapsedGroups(
    localStorage.getItem(LINGER_GROUP_COLLAPSED_STORAGE_KEY));
  // 按客户端记住移除的空项目壳；真实会话形成的分组始终照常显示。
  const dismissedGroups = new Set(lingerMobileParseCollapsedGroups(
    localStorage.getItem(LINGER_GROUP_DISMISSED_STORAGE_KEY)));
  let clientEngine = lingerMobileNormalizeEngine(
    localStorage.getItem(LINGER_MOBILE_ENGINE_KEY));
  let composeEngine = clientEngine;
  let clientSessionHistory = Object.create(null);
  try { clientSessionHistory = lingerMobileParseClientSessions(localStorage.getItem(LINGER_MOBILE_CLIENT_SESSION_KEY)); } catch (e) { /* Privacy mode. */ }
  function rememberClientSession(session) {
    if (!session || !session.id) return;
    const engine = lingerMobileEngineOptions().find(opt => lingerMobileSessionMatchesEngine(session, opt.value))?.value;
    if (!engine || clientSessionHistory[engine] === session.id) return;
    clientSessionHistory[engine] = session.id;
    try { localStorage.setItem(LINGER_MOBILE_CLIENT_SESSION_KEY, JSON.stringify(clientSessionHistory)); } catch (e) { /* Keep in-memory history. */ }
  }
  let recentClientEngines = [];
  try { recentClientEngines = lingerMobileParseRecentEngines(localStorage.getItem(LINGER_MOBILE_ENGINE_RECENTS_KEY)); } catch (e) { /* 隐私模式 */ }
  if (!recentClientEngines.length) recentClientEngines = [clientEngine];
  /** Wall-clock of last explicit engine-tab tap; preferBusy must not steal soon after. */
  let engineUserSelectedAt = 0;
  /** 客户端卡片面板。 */
  let engineMoreOpen = false;
  let grokBotAgents = [];
  let grokBotAgentsNote = '';
  let grokBotStatus = null;
  let bridgeRepair = null;
  let bridgeRepairError = '';
  let antigravityQuotaRepair = null;
  let antigravityQuotaRepairError = '';
  let environmentIssuesOpen = false;
  let composeAgentId = '';
  let pendingComposeAgentId = '';
  let composeGrokCwd = '';
  let composeUnavailableWorkspaces = new Set();
  let pendingComposeGrokCwd = '';
  let pendingComposeCursorWorkspace = '';
  let composeCursorFromGroup = false;
  let composeClientsOpen = false;
  let composeGrokWorkspaceOpen = false;

  function setClientEngine(next, { animateList = true } = {}) {
    const mode = lingerMobileNormalizeEngine(next);
    const same = mode === clientEngine;
    recentClientEngines = [mode, ...recentClientEngines.filter(value => value !== mode)];
    engineUserSelectedAt = Date.now();
    try {
      localStorage.setItem(LINGER_MOBILE_ENGINE_KEY, mode);
      localStorage.setItem(LINGER_MOBILE_ENGINE_RECENTS_KEY, JSON.stringify(recentClientEngines));
    } catch (e) { /* 隐私模式 */ }
    engineMoreOpen = false;
    if (same) { renderEngineFilter(); return; }
    finishStatusSwipe(true);
    clearStatusListMotion();
    clientEngine = mode;
    setEnvironmentIssuesOpen(false);
    if (mode !== 'antigravity') {
      antigravityQuotaRepairError = '';
      if ($('bridge-repair-dialog')?.open && $('bridge-repair-dialog').dataset.purpose === 'quota') {
        $('bridge-repair-dialog').close('cancel');
      }
    }
    pendingComposeAgentId = '';
    pendingComposeGrokCwd = '';
    pendingComposeCursorWorkspace = '';
    composeCursorFromGroup = false;
    renderEngineFilter();
    renderBridgeChip();
    renderList();
    renderQuota();
    if (animateList) animateSessionList(`client:${mode}`, { axis: 'y', distance: 12 });
    if (mode === 'grok-bot') refreshGrokBotAgents();
  }

  function engineFilterChip(opt, on) {
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.id = 'engine-more';
    btn.className = 'status-chip engine-more' + (on ? ' on' : '');
    btn.dataset.engine = opt.value;
    btn.setAttribute('aria-haspopup', 'menu');
    btn.setAttribute('aria-controls', 'engine-more-menu');
    const name = document.createElement('span');
    name.className = 'engine-current-name';
    name.textContent = opt.label;
    const affordance = document.createElement('span');
    affordance.className = 'engine-trigger-affordance';
    const otherUnread = Math.max(0, Math.floor(Number(opt.otherUnread) || 0));
    if (otherUnread > 0) {
      const unreadBadge = document.createElement('span');
      unreadBadge.className = 'engine-unread-badge';
      unreadBadge.setAttribute('aria-hidden', 'true');
      const dot = document.createElement('span');
      dot.className = 'engine-unread-dot';
      unreadBadge.append(dot);
      affordance.appendChild(unreadBadge);
    }
    affordance.insertAdjacentHTML('beforeend', '<svg class="engine-trigger-chevron" viewBox="0 0 20 20" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.7" aria-hidden="true"><path d="m6 8 4 4 4-4" stroke-linecap="round" stroke-linejoin="round"/></svg>');
    btn.append(lingerMobileClientIcon(opt.value), name, affordance);
    btn.setAttribute('aria-label', '切换客户端，当前 ' + opt.label
      + (otherUnread > 0 ? '，其他客户端有 ' + otherUnread + ' 条未读回复' : '')
      + '，' + opt.count + ' 个会话等待回复');
    return btn;
  }

  function engineMoreItem(opt) {
    const btn = document.createElement('button');
    btn.type = 'button';
    const active = opt.value === clientEngine && !opt.disabled;
    const unreadCount = opt.disabled ? 0 : Math.max(0, Math.floor(Number(opt.unreadCount) || 0));
    const destination = opt.destination;
    const destinationTitle = destination ? destination.title || destination.id : '';
    btn.className = 'engine-more-item' + (active ? ' on' : '') + (unreadCount > 0 ? ' has-unread' : '');
    btn.dataset.engine = opt.value;
    btn.setAttribute('role', 'menuitemradio');
    btn.setAttribute('aria-checked', active ? 'true' : 'false');
    btn.disabled = !!opt.disabled;
    btn.setAttribute('aria-label', opt.label + (opt.disabled
      ? '，未接入'
      : (unreadCount ? '，' + unreadCount + ' 条未读回复' : '') + '，' + opt.count + ' 个会话等待回复'
        + (destination ? '，打开会话 ' + destinationTitle : '，查看会话列表')));
    if (destination) btn.dataset.destination = destination.id;
    if (opt.disabled) btn.setAttribute('aria-disabled', 'true');
    const mark = document.createElement('span');
    mark.className = 'engine-more-mark';
    mark.appendChild(lingerMobileClientIcon(opt.value));
    const text = document.createElement('span');
    text.className = 'engine-more-text';
    const name = document.createElement('span');
    name.className = 'engine-more-name';
    name.textContent = opt.label;
    const meta = document.createElement('span');
    meta.className = 'engine-more-meta';
    meta.textContent = opt.vendorLabel + ' · ' + opt.kind;
    text.append(name, meta);
    const badges = document.createElement('span');
    badges.className = 'engine-more-badges';
    const unread = document.createElement('span');
    unread.className = 'engine-more-unread';
    const unreadDot = document.createElement('span');
    unreadDot.className = 'engine-more-unread-dot';
    unreadDot.setAttribute('aria-hidden', 'true');
    const unreadText = document.createElement('span');
    unreadText.className = 'engine-more-unread-text';
    unreadText.textContent = opt.disabled ? '' : '未读 ' + unreadCount;
    unread.append(unreadDot, unreadText);
    unread.hidden = !!opt.disabled || !unreadCount;
    const count = document.createElement('span');
    count.className = 'engine-more-count' + (opt.count > 0 ? ' is-busy' : '');
    count.textContent = opt.disabled ? '' : '待回复 ' + opt.count;
    count.hidden = !!opt.disabled || !opt.count;
    badges.append(unread, count);
    badges.hidden = !!opt.disabled || (!unreadCount && !opt.count);
    const action = document.createElement('span');
    action.className = 'engine-more-destination';
    action.textContent = destination ? '打开 · ' + destinationTitle : '查看会话列表';
    if (destination) action.title = destinationTitle;
    action.hidden = !!opt.disabled;
    text.append(badges, action);
    const state = document.createElement('span');
    state.className = 'engine-more-state';
    state.setAttribute('aria-hidden', 'true');
    state.textContent = opt.disabled ? '未接入' : active ? '✓' : '';
    btn.append(mark, text);
    (opt.disabled ? text : btn).append(state);
    return btn;
  }

  /** 厂商信息归入卡片副标题，减少重复组头。 */
  function engineMoreNodes(rows) {
    const unreadClients = rows.filter(row => !row.disabled && row.unreadCount > 0).length;
    const heading = document.createElement('div');
    heading.className = 'engine-more-heading';
    const text = document.createElement('div');
    const title = document.createElement('strong');
    title.textContent = '切换客户端';
    const hint = document.createElement('span');
    hint.textContent = unreadClients ? unreadClients + ' 个客户端有新回复' : '最近使用的客户端优先显示';
    hint.classList.toggle('has-unread', unreadClients > 0);
    text.append(title, hint);
    const close = document.createElement('button');
    close.id = 'engine-more-close';
    close.type = 'button';
    close.textContent = '×';
    close.setAttribute('aria-label', '关闭客户端选择');
    heading.append(text, close);
    const grid = document.createElement('div');
    grid.className = 'engine-more-grid';
    grid.setAttribute('role', 'group');
    grid.setAttribute('aria-label', '客户端');
    grid.append(...rows.map(engineMoreItem));
    return [heading, grid];
  }

  function renderEngineFilter() {
    const bar = $('engine-filter');
    const menu = $('engine-more-menu');
    if (!bar || !menu) return;
    const nativeUnread = unreadIds();
    const runs = workflowRows(new Set(nativeUnread));
    const rawSessions = [...ordinaryChats(frame?.sessions || []), ...runs];
    const statuses = (frame && frame.waitSnapshot && frame.waitSnapshot.sessionRuntimeStatuses) || {};
    const counts = lingerMobileEngineWaitingCounts(rawSessions, statuses);
    const unread = [...nativeUnread, ...runs.filter(row => row.workflowUnread).map(row => row.id)];
    const unreadSummary = lingerMobileEngineUnreadSummary(rawSessions, statuses, unread);
    const otherUnread = lingerMobileEngineUnreadOthers(unreadSummary, clientEngine);
    // Keep the current client beside the brand; all clients and wait counts remain in the menu.
    const split = lingerMobileEngineRowSplit(clientEngine, lingerMobileEngineBusyCounts(rawSessions, statuses));
    for (const row of [...split.visible, ...split.overflow]) {
      row.count = counts[row.value] || 0;
      row.otherUnread = row.value === clientEngine ? otherUnread : 0;
    }
    const destinations = engineMoreOpen && !selecting ? lingerMobileEngineOptions().map(opt => [
      opt.value, lingerMobileClientOpenTarget(rawSessions, opt.value, clientSessionHistory, unread, statuses, unreadSummary),
    ]) : [];
    const unreadSig = Object.entries(unreadSummary).map(([k, v]) => k + ':' + v.count + ':' + v.latestId + ':' + v.latestTitle).join(',');
    const destinationSig = JSON.stringify(destinations.map(([value, target]) => [value, target?.id, target?.title]));
    const sig = clientEngine + '|'
      + lingerMobileEngineOptions().map(row => row.label + ':' + row.kind).join(',') + '|'
      + recentClientEngines.join(',') + '|'
      + otherUnread + '|' + unreadSig + '|' + destinationSig + '|'
      + split.visible.map((row) => row.value + ':' + row.count).join(',')
      + '>' + split.overflow.map((row) => row.value + ':' + row.count).join(',');
    if (bar.dataset.engineSig !== sig) {
      bar.dataset.engineSig = sig;
      const restoreTriggerFocus = bar.contains(document.activeElement);
      const menuFocus = menu.contains(document.activeElement) ? document.activeElement : null;
      const menuScroll = menu.querySelector('.engine-more-grid')?.scrollTop || 0;
      bar.replaceChildren(...split.visible.filter(opt => opt.value === clientEngine).map(opt => engineFilterChip(opt, true)));
      if (restoreTriggerFocus) $('engine-more').focus();
      const byClient = new Map(destinations);
      const cards = lingerMobileClientVendors().flatMap(group => group.items.map(item => {
        return {
          ...item,
          vendorLabel: group.label,
          count: Math.max(0, Math.floor(Number(counts[item.value]) || 0)),
          unreadCount: unreadSummary[item.value]?.count || 0,
          destination: byClient.get(item.value),
        };
      }));
      menu.replaceChildren(...engineMoreNodes(lingerMobileOrderEngines(cards, recentClientEngines)));
      menu.querySelector('.engine-more-grid').scrollTop = menuScroll;
      if (engineMoreOpen && menuFocus) {
        const replacement = menuFocus.dataset.engine
          ? menu.querySelector(`[data-engine="${CSS.escape(menuFocus.dataset.engine)}"]`) : $('engine-more-close');
        replacement?.focus({ preventScroll: true });
      }
    }
    const showMore = lingerMobileEngineOptions().length > 1;
    const moreBtn = $('engine-more');
    if (moreBtn) {
      moreBtn.hidden = !showMore;
      moreBtn.setAttribute('aria-expanded', engineMoreOpen && showMore ? 'true' : 'false');
    }
    menu.hidden = !(engineMoreOpen && showMore);
    if (!menu.hidden) {
      const vv = window.visualViewport;
      const top = bar.closest('.engine-filter-wrap').getBoundingClientRect().bottom + 6 - (vv ? vv.offsetTop : 0);
      menu.style.setProperty('--engine-menu-top', Math.round(top) + 'px');
    }
    const note = $('engine-note');
    if (note) {
      note.hidden = true;
      note.textContent = '';
    }
  }
  async function refreshGrokBotAgents() {
    try {
      const [agentsRes, statusRes] = await Promise.all([
        api('/api/grok-bot/agents'),
        api('/api/grok-bot/status'),
      ]);
      grokBotAgents = Array.isArray(agentsRes && agentsRes.agents) ? agentsRes.agents : [];
      grokBotAgentsNote = agentsRes && agentsRes.note ? String(agentsRes.note) : '';
      grokBotStatus = statusRes && typeof statusRes === 'object' ? statusRes : null;
    } catch (e) {
      grokBotAgents = [];
      grokBotAgentsNote = 'Agent 列表暂时拉不到（电脑端同步中断）';
      grokBotStatus = null;
    }
    renderEngineFilter();
    renderBridgeChip();
    if (clientEngine === 'grok-bot') renderList();
  }

  function engineSessions(all) {
    return lingerMobileSessionsForEngine(all, clientEngine);
  }

  let sessionTypeMemory = sessionListUi?.read(localStorage, 'linger.mobile.session-types', {}) || {};
  const workflowRead = sessionListUi?.runReadState(localStorage, 'linger.mobile.workflow-conversation-read');
  let listSheet = null;
  let closingListSheet = false;
  let afterListSheet = null;
  function sessionType() {
    return Array.isArray(frame?.sessionWorkflowRuns) ? sessionListUi?.normalize(sessionTypeMemory[clientEngine]) || 'all' : 'all';
  }
  function typeSessions(all) {
    const sessions = engineSessions(ordinaryChats(all)).filter(row => chatgptLifecycleUi?.inMain(row) !== false);
    return sessionListUi?.scoped(sessions, sessionType()) || sessions;
  }
  function ordinaryChats(rows) {
    return sessionListUi?.visibleChats(rows) || rows;
  }
  function workflowRows(unread) {
    return sessionListUi?.workflowRows(frame?.sessionWorkflowRuns,
      run => workflowRead?.unread(run) || run.dedicatedSessionIds?.some(id => unread.has(id))) || [];
  }
  function listSessions(all, unread) {
    const sessions = typeSessions(all);
    if (selecting) return sessions;
    const runs = workflowRows(unread).filter(row => row.platform === clientEngine && sessionListUi.matches(row, sessionType()));
    return [...sessions, ...runs];
  }
  function setSessionType(next, draw = true) {
    finishStatusSwipe(true);
    clearStatusListMotion();
    sessionTypeMemory = { ...sessionTypeMemory, [clientEngine]: next };
    sessionListUi?.save(localStorage, 'linger.mobile.session-types', sessionTypeMemory);
    if (selecting) {
      const visible = new Set(visibleSessionIds());
      for (const id of selectedIds) if (!visible.has(id)) selectedIds.delete(id);
    }
    if (draw) renderList({ preserveScroll: true });
  }
  function showListSheet(dialog, opener) {
    if (listSheet || closingListSheet) return;
    finishStatusSwipe(true);
    const marker = dialog.id;
    listSheet = dialog;
    history.pushState({ ...(history.state || {}), sessionListSheet: marker }, '', location.href);
    opener.setAttribute('aria-expanded', 'true');
    dialog.showModal();
    dialog.addEventListener('close', () => {
      if (listSheet === dialog) listSheet = null;
      opener.setAttribute('aria-expanded', 'false');
      if (context.life.signal.aborted) return;
      if (history.state?.sessionListSheet === marker) {
        closingListSheet = true;
        history.back();
      }
      if (opener.getClientRects().length && !opener.closest('details:not([open]) .list-tools-menu')) opener.focus({ preventScroll: true });
      else $('list-tools-trigger').focus({ preventScroll: true });
    }, { once: true });
  }
  const typeSheet = $('session-type-sheet');
  typeSheet.querySelector('[data-list-sheet-close]').addEventListener('click', () => typeSheet.close(), { signal: context.life.signal });
  typeSheet.addEventListener('click', event => { if (event.target === typeSheet) typeSheet.close(); }, { signal: context.life.signal });
  context.life.signal.addEventListener('abort', () => { if (listSheet?.open) listSheet.close(); }, { once: true });
  $('session-type-trigger')?.addEventListener('click', event => {
    sessionListUi.menuItems($('session-type-options'), sessionType(), value => {
      setSessionType(value);
      typeSheet.close();
    });
    showListSheet(typeSheet, event.currentTarget);
    typeSheet.querySelector('[aria-checked="true"]')?.focus({ preventScroll: true });
  }, { signal: context.life.signal });
  $('empty-clear-type')?.addEventListener('click', () => setSessionType('all'), { signal: context.life.signal });
  $('automation-history-button')?.addEventListener('click', () => {
    $('list-tools').open = false;
    sessionListUi.openAutomationRecords({
      show: dialog => showListSheet(dialog, $('list-tools-trigger')),
      go: (dialog, id) => { afterListSheet = () => openLinkedSession(id); dialog.close(); },
    });
  }, { signal: context.life.signal });

  const archivePage = $('session-archive-page');
  const archiveTabs = $('session-archive-tabs');
  const archiveButtons = [...archiveTabs.querySelectorAll('[role="tab"]')];
  const archiveRestoring = new Set();
  let archiveTab = 'archived';
  let archiveSignature = '';
  let trashLoad = 0;
  const hasLifecycleArchive = () => clientEngine === 'chatgpt' && !!chatgptLifecycleUi;
  const hasTrash = () => Array.isArray(frame?.sessionWorkflowRuns);

  $('session-archive-button').addEventListener('click', event => {
    if (listSheet || closingListSheet) return;
    $('list-tools').open = false;
    archiveTabs.hidden = !hasLifecycleArchive();
    $('session-tab-trash').hidden = !hasTrash();
    $('session-archive-heading').textContent = $('session-archive-menu-label').textContent;
    showListSheet(archivePage, event.currentTarget);
    selectArchiveTab(hasLifecycleArchive() ? 'archived' : 'trash');
  });
  $('session-archive-back').addEventListener('click', () => archivePage.close());
  archiveTabs.addEventListener('click', event => {
    const tab = event.target.closest('[data-archive-tab]');
    if (tab && tab.dataset.archiveTab !== archiveTab) selectArchiveTab(tab.dataset.archiveTab);
  });
  archiveTabs.addEventListener('keydown', event => {
    const keys = ['ArrowLeft', 'ArrowRight', 'Home', 'End'];
    if (!keys.includes(event.key)) return;
    const buttons = archiveButtons.filter(button => !button.hidden);
    const index = buttons.indexOf(event.target);
    if (index === -1) return;
    const step = event.key === 'ArrowLeft' ? -1 : 1;
    const next = event.key === 'Home' ? buttons[0] : event.key === 'End' ? buttons.at(-1)
      : buttons[(index + step + buttons.length) % buttons.length];
    event.preventDefault();
    selectArchiveTab(next.dataset.archiveTab);
    next.focus({ preventScroll: true });
  });

  function selectArchiveTab(tab) {
    archiveTab = tab;
    archiveSignature = '';
    for (const button of archiveButtons) {
      const selected = button.dataset.archiveTab === tab;
      button.tabIndex = selected ? 0 : -1;
      button.setAttribute('aria-selected', String(selected));
      $(button.getAttribute('aria-controls')).hidden = !selected;
    }
    $('session-archive-scroll').scrollTop = 0;
    if (tab === 'trash') loadTrash();
    else renderLifecycleArchive();
  }

  function openArchivedHistory(row) {
    afterListSheet = () => openSession(row.id, row.title);
    archivePage.close();
  }

  function archiveRow(entry, kind) {
    const row = document.createElement('div');
    row.className = 'session-archive-row';
    row.dataset.archiveSession = entry.id;
    const details = document.createElement(kind === 'archived' ? 'button' : 'div');
    const title = document.createElement('strong');
    const name = entry.title || entry.id;
    title.textContent = name;
    const meta = document.createElement('small');
    const when = fmtTime(kind === 'trash' ? entry.deletedAt : entry.lastTs);
    meta.textContent = [lingerMobileGroupDisplayName(entry.workspace),
      kind === 'trash' && when ? '移入于 ' + when : when,
      kind === 'deleted' ? '待处理草稿' : ''].filter(Boolean).join(' · ');
    details.append(title);
    if (meta.textContent) details.append(meta);
    if (kind === 'archived') {
      details.type = 'button';
      details.className = 'session-archive-title';
      details.setAttribute('aria-label', '查看「' + name + '」的历史');
      details.onclick = () => openArchivedHistory(entry);
    }
    const action = document.createElement('button');
    action.type = 'button';
    action.className = 'sl-dialog-button';
    const label = { archived: '恢复原会话', unavailable: '查看历史', deleted: '处理草稿', trash: '恢复会话' }[kind];
    action.textContent = label;
    action.setAttribute('aria-label', label + '「' + name + '」');
    if (kind === 'archived' || kind === 'trash') {
      action.dataset.archiveRestore = entry.id;
      action.disabled = archiveRestoring.has(entry.id);
      action.onclick = () => restoreArchiveSession(entry, kind);
    } else {
      action.onclick = () => openArchivedHistory(entry);
    }
    row.append(details, action);
    return row;
  }

  function archiveMessage(items, text, retry) {
    const message = document.createElement('div');
    message.className = 'session-archive-empty';
    const description = document.createElement('p');
    description.textContent = text;
    message.append(description);
    if (retry) {
      const action = document.createElement('button');
      action.type = 'button';
      action.className = 'sl-dialog-button';
      action.textContent = '重试';
      action.dataset.archiveRetry = 'true';
      action.onclick = () => retry();
      message.append(action);
    }
    items.replaceChildren(message);
  }

  function renderLifecycleArchive() {
    if (!archivePage.open || archiveTab === 'trash') return;
    const rows = (frame?.sessions || []).filter(lingerMobileSessionIsChatgpt).filter(row => {
      const state = chatgptLifecycleUi.status(row);
      if (state === archiveTab) return true;
      if (archiveTab !== 'unavailable' || state !== 'deleted') return false;
      const draft = composerDrafts.get(row.id);
      return !!(draft?.text || draft?.images?.length || draft?.review || frame?.outboxCounts?.[row.id]);
    });
    const signature = JSON.stringify(rows.map(row =>
      [row.id, row.title, row.workspace, row.lastTs, row.chatgptLifecycle.state, row.chatgptLifecycle.revision]));
    if (signature === archiveSignature) return;
    archiveSignature = signature;
    const items = $('session-' + archiveTab + '-items');
    const focused = items.contains(document.activeElement) ? document.activeElement : null;
    const focusId = focused?.closest('[data-archive-session]')?.dataset.archiveSession;
    if (rows.length) items.replaceChildren(...rows.map(row => archiveRow(row, chatgptLifecycleUi.status(row))));
    else archiveMessage(items, archiveTab === 'archived' ? '暂无已归档会话' : '暂无不可用会话');
    if (focused) {
      const selector = focused.classList.contains('session-archive-title') ? '.session-archive-title' : '.sl-dialog-button';
      const target = focusId && items.querySelector('[data-archive-session="' + CSS.escape(focusId) + '"] ' + selector + ':enabled');
      (target || $('session-tab-' + archiveTab)).focus({ preventScroll: true });
    }
  }

  function trashFocus(items, control) {
    if (!items.contains(control)) return null;
    const row = control.closest('[data-archive-session]');
    const tab = $('session-tab-trash');
    return { id: row?.dataset.archiveSession, index: [...items.children].indexOf(row),
      fallback: tab.hidden || archiveTabs.hidden ? $('session-archive-back') : tab };
  }

  async function loadTrash(retainedFocus) {
    const load = ++trashLoad;
    const current = () => archivePage.open && archiveTab === 'trash' && load === trashLoad;
    const items = $('session-trash-items');
    const status = $('session-trash-status');
    const focus = trashFocus(items, document.activeElement) || retainedFocus;
    if (focus && items.contains(document.activeElement)) focus.fallback.focus({ preventScroll: true });
    const restoreFocus = () => {
      if (!focus || document.activeElement !== focus.fallback) return;
      const actions = [...items.querySelectorAll('[data-archive-restore]:enabled')];
      const next = actions.find(action => action.dataset.archiveRestore === focus.id)
        || actions[Math.min(Math.max(focus.index, 0), actions.length - 1)]
        || items.querySelector('[data-archive-retry]');
      next?.focus({ preventScroll: true });
    };
    status.textContent = '正在读取回收站…';
    archiveMessage(items, status.textContent);
    try {
      const response = await api('/api/sessions/trash', undefined, { background: true });
      if (response?.ok !== true || !Array.isArray(response.sessions)) throw Error('回收站读取失败');
      if (!current()) return;
      if (response.sessions.length) items.replaceChildren(...response.sessions.map(entry => archiveRow(entry, 'trash')));
      else archiveMessage(items, '回收站为空');
      status.textContent = response.sessions.length ? '回收站已更新，共 ' + response.sessions.length + ' 个会话' : '回收站为空';
      restoreFocus();
    } catch {
      if (!current()) return;
      status.textContent = '暂时无法读取回收站';
      archiveMessage(items, status.textContent, loadTrash);
      restoreFocus();
    }
  }

  async function restoreArchiveSession(entry, kind) {
    const { id } = entry;
    if (context.stopped || context.frozen || archiveRestoring.has(id)) return;
    archiveRestoring.add(id);
    const selector = '[data-archive-restore="' + CSS.escape(id) + '"]';
    const fromTrash = kind === 'trash';
    const focused = document.activeElement;
    const focus = fromTrash && focused?.matches(selector) ? trashFocus($('session-trash-items'), focused) : null;
    focus?.fallback.focus({ preventScroll: true });
    archivePage.querySelectorAll(selector).forEach(button => { button.disabled = true; });
    const feedback = () => ({ surface: archivePage.open ? archivePage : null });
    try {
      const result = fromTrash
        ? await api('/api/sessions/restore', { sessionId: id }, { background: true })
        : await requestChatgptLifecycle({ sessionId: id, action: 'restore', expectedRevision: entry.chatgptLifecycle.revision });
      if (result?.ok !== true || (!fromTrash && result.lifecycle?.state !== 'active')) throw Error('恢复未确认');
      if (context.stopped) return;
      if (fromTrash && !result.restored) showToast('会话已处理，请查看会话列表', feedback());
      else showSuccess(fromTrash ? '会话已恢复' : '原会话已恢复', feedback());
    } catch {
      if (!context.stopped) showToast('暂时无法确认恢复结果，请重试', { ...feedback(), tone: 'error' });
    } finally {
      archiveRestoring.delete(id);
      archivePage.querySelectorAll(selector).forEach(button => { button.disabled = false; });
      if (!context.stopped) {
        if (fromTrash && archivePage.open && archiveTab === 'trash') loadTrash(focus);
        probeState(true);
      }
    }
  }

  function openLinkedSession(id, automation = false, refreshed = false) {
    const session = frame?.sessions?.find(row => row.id === id);
    if (!session) {
      if (refreshed) showToast('当前无法打开这条会话');
      else probeState(true).then(() => {
        if (!context.life.signal.aborted && !view) openLinkedSession(id, automation, true);
      });
      return false;
    }
    const open = () => {
      const origin = clientEngine;
      const engine = lingerMobileEngineOptions().find(opt => lingerMobileSessionMatchesEngine(session, opt.value))?.value || origin;
      if (engine !== origin) setClientEngine(engine, { animateList: false });
      const opened = openSession(id, session.title || id);
      if (opened && automation && !window.lingerSessionAutonomy?.reveal()) context.chatAutomation?.open();
    };
    return window.lingerWorkflows?.handlesHistory ? window.lingerWorkflows.closeForNavigation(open) : (open(), true);
  }
  window.lingerOpenListSession = openLinkedSession;
  const openWorkflowRepairDraft = (id, { text, review } = {}) => {
    if (!text || !review?.body || context.life.signal.aborted || context.frozen || !frame?.sessions?.some(session => session.id === id)) return 'unavailable';
    const current = view === id ? currentComposerDraft() : composerDrafts.get(id);
    const occupied = Boolean(current?.text?.trim() || current?.images?.length || current?.review);
    if (occupied && current.review?.id !== review.id) return 'existing_draft';
    if ((view !== id || window.lingerWorkflows?.state?.open) && !openLinkedSession(id)) return 'unavailable';
    if (!occupied || current.review?.workflow?.revision !== review.workflow?.revision) {
      composerDrafts.set(id, occupied ? { ...current, review } : { text, review, images: [] });
      if (view === id) showComposerDraft(id);
      context.scheduleSave();
      reportBusyDraft(id);
    }
    return 'opened';
  };
  window.lingerOpenWorkflowRepairDraft = openWorkflowRepairDraft;
  context.life.signal.addEventListener('abort', () => {
    if (window.lingerOpenWorkflowRepairDraft === openWorkflowRepairDraft) delete window.lingerOpenWorkflowRepairDraft;
  }, { once: true });

  function buildSidebarGroups(sessions, statuses, searching, opts) {
    if (clientEngine === 'grok-bot') {
      return lingerMobileBuildGrokBotAgentGroups(
        sessions, grokBotAgents, opts?.forceExpand ? [] : collapsedGroups, searching, statuses);
    }
    return lingerMobileBuildGroups(sessions, statuses, collapsedGroups, searching, opts);
  }

  function sidebarGroupsFor(engineSessionList, statuses, searching, allSessions, filter = statusFilter) {
    let groups = buildSidebarGroups(engineSessionList, statuses, searching);
    const busyChip = !searching && (filter === 'unread' || filter === 'waitingUser' || filter === 'replying');
    if (clientEngine !== 'grok-bot' && !searching && filter === 'all' && sessionType() === 'all') {
      groups = lingerMobileMergeShellGroups(
        groups,
        lingerMobileCollectKnownWorkspacePaths(allSessions).filter((path) =>
          !dismissedGroups.has(clientEngine + '|' + lingerMobileNormalizeGroupKey(path))),
        collapsedGroups,
      );
    }
    if (busyChip) {
      groups = groups.filter((g) => g && ((g.count || 0) > 0 || (Array.isArray(g.sessions) && g.sessions.length > 0)));
    }
    return groups;
  }

  window.addEventListener('linger:workflow-project-groups', ({detail}) => {
    const sessions = frame?.sessions || [];
    const groups = clientEngine === 'grok-bot'
      ? lingerMobileMergeShellGroups([], lingerMobileCollectKnownWorkspacePaths(sessions), [])
      : sidebarGroupsFor(engineSessions(sessions), frame?.waitSnapshot?.sessionRuntimeStatuses, false, sessions, 'all');
    detail.selectedKey = lingerMobileNormalizeGroupKey(detail.workspace);
    detail.isDismissed = key => clientEngine !== 'grok-bot' && dismissedGroups.has(clientEngine + '|' + key);
    detail.groups = groups.filter(group => group.head && group.path).map(({key, name, path}) => ({key, name, path}));
  }, {signal:context.life.signal});

  function emptyCopyForEngine() {
    if (clientEngine === 'grok-bot') {
      return {
        title: '还没有 Grok Bot 会话',
        sub: grokBotAgents.length
          ? '点右上角 ＋，选择 Bot Agent 新建会话'
          : '先在电脑启动 Grok Bot（建议 CDP），再点右上角 ＋ 同步 Agent 并建会话',
      };
    }
    if (clientEngine === 'grok') {
      return {
        title: '还没有 Grok 会话',
        sub: '点右上角 ＋，选一个项目目录新建 Grok 会话',
      };
    }
    if (clientEngine === 'antigravity') {
      return {
        title: '还没有 Antigravity 会话',
        sub: '点右上角 ＋，或点项目分组上的 ＋，在该项目里新建',
      };
    }
    if (clientEngine === 'chatgpt') {
      return {
        title: '还没有 ChatGPT 会话',
        sub: '点右上角 ＋，或点项目分组上的 ＋，在该项目里新建',
      };
    }
    if (clientEngine === 'kiro') {
      return {
        title: '还没有 Kiro 会话',
        sub: '点右上角 ＋，或点项目分组上的 ＋，在该项目里新建',
      };
    }
    if (clientEngine === 'claude') {
      return {
        title: '还没有 Claude 会话',
        sub: '点右上角 ＋，或点项目分组上的 ＋，在该项目里新建',
      };
    }
    return {
      title: '还没有会话',
      sub: '在 Cursor 里让 agent 调一次 wait_for_user_input，会话就会出现在这里',
    };
  }

  function sessionListHasContent(sessions, groups) {
    return sessions.length > 0 || groups.some(group => group && group.head && group.path);
  }

  function paintEmptySessionList(empty, searching, filter, hasSessions) {
    const type = sessionType();
    const copy = type !== 'all' ? { title: '没有符合筛选条件的会话', sub: '可清除类型筛选后再查找' }
      : searching ? { title: '没有匹配的会话', sub: '换个关键词，或清空搜索框' }
      : filter !== 'all' && hasSessions
        ? { title: lingerMobileStatusFilterEmptyText(filter), sub: '换一个状态，或点「全部」' }
        : emptyCopyForEngine();
    empty.querySelector('#empty-title').textContent = copy.title;
    empty.querySelector('#empty-sub').textContent = copy.sub;
    empty.querySelector('#empty-clear').hidden = !searching;
    empty.querySelector('#empty-all').hidden = filter === 'all';
    const clearType = empty.querySelector('#empty-clear-type');
    if (clearType) clearType.hidden = type === 'all';
  }

  function toggleGroup(key) {
    const motion = window.lingerInteractions?.mobileGroupCapture($('session-list'));
    const expanding = collapsedGroups.includes(key);
    collapsedGroups = expanding
      ? collapsedGroups.filter((k) => k !== key)
      : collapsedGroups.concat(key);
    localStorage.setItem(LINGER_GROUP_COLLAPSED_STORAGE_KEY, JSON.stringify(collapsedGroups));
    renderList({ preserveScroll: true, groupMotion: motion, groupRevealKey: expanding ? key : '' });
  }

  function toggleAllGroups() {
    const motion = window.lingerInteractions?.mobileGroupCapture($('session-list'));
    const all = listSessions(frame?.sessions || [], new Set(unreadIds()));
    const statuses = (frame && frame.waitSnapshot && frame.waitSnapshot.sessionRuntimeStatuses) || {};
    const searching = searchQuery.trim() !== '';
    const sessions = lingerMobileFilterSessions(all, statuses, searchQuery, statusFilter, unreadIds());
    const groups = sidebarGroupsFor(sessions, statuses, searching, (frame && frame.sessions) || []);
    collapsedGroups = lingerMobileToggleAllCollapsedKeys(collapsedGroups, groups);
    localStorage.setItem(LINGER_GROUP_COLLAPSED_STORAGE_KEY, JSON.stringify(collapsedGroups));
    renderList({ preserveScroll: true, groupMotion: motion, revealLatest: true });
  }

  function revealLatestListSession(sessions, groups, list = $('session-list')) {
    if (selecting || groups.some(group => group.head && group.collapsed)) return;
    const latest = sessions.reduce((best, session) => !best || (Number(session.lastTs) || 0) > (Number(best.lastTs) || 0) ? session : best, null);
    const row = latest?.workflowRun
      ? list.querySelector('[data-workflow-run="' + CSS.escape(latest.workflowRun.id) + '"]')
      : [...list.querySelectorAll('.swipe-wrap')].find(el => el.dataset.sessionId === latest?.id && el.dataset.groupLeaving !== 'true');
    if (!row) return;
    let head = row.previousElementSibling;
    while (head && !head.classList.contains('group-head')) head = head.previousElementSibling;
    const transform = getComputedStyle(row).transform;
    const offset = transform && transform !== 'none' ? new DOMMatrix(transform).m42 : 0;
    list.scrollTo({ top: Math.max(0, list.scrollTop + row.getBoundingClientRect().top - offset
      - list.getBoundingClientRect().top - (head?.getBoundingClientRect().height || 0) - 8), behavior: 'instant' });
  }
  function queueSessionListReveal(id) {
    const version = ++listNavigationVersion;
    requestAnimationFrame(() => {
      if (view || $('list-screen').hidden || version !== listNavigationVersion) return;
      const list = $('session-list');
      const cancel = () => { if (version === listNavigationVersion) listNavigationVersion++; };
      list.addEventListener('wheel', cancel, { once: true, passive: true });
      list.addEventListener('touchstart', cancel, { once: true, passive: true });
      const animations = list.getAnimations({subtree:true}).filter(animation => animation.id.startsWith('linger-group-'));
      Promise.allSettled(animations.map(animation => animation.finished)).then(() => {
        list.removeEventListener('wheel', cancel);
        list.removeEventListener('touchstart', cancel);
        if (view || $('list-screen').hidden || version !== listNavigationVersion) return;
        const row = [...list.querySelectorAll('.swipe-wrap')].find(el => el.dataset.sessionId === id && el.dataset.groupLeaving !== 'true');
        if (!row) return;
        let head = row.previousElementSibling;
        while (head && !head.classList.contains('group-head')) head = head.previousElementSibling;
        const box = list.getBoundingClientRect(), rect = row.getBoundingClientRect();
        const top = box.top + (head?.getBoundingClientRect().height || 0);
        const delta = rect.top < top ? rect.top - top : rect.bottom > box.bottom ? rect.bottom - box.bottom : 0;
        if (delta) list.scrollTo({top:Math.max(0, list.scrollTop + delta), behavior:window.matchMedia('(prefers-reduced-motion: reduce)').matches ? 'auto' : 'smooth'});
      });
    });
  }

  /**
   * 展开之后把这一组滚进视野：组头在屏幕下半截时，新露出的会话全在折线以下，用户只看到箭头转了一下。
   * 滚多少取「让整组末行贴到底」与「让组头顶到顶」中的较小者——整组放得下就整组露出，放不下就组头到顶、
   * 能看多少看多少（组头本来就 sticky，不会被滚丢）。组头已吸在顶上时它的 rect.top 就是容器顶，min 取到 0，
   * 自然不滚。已经全在视野里也不动；折叠不滚（内容只会变少）。
   */
  function revealGroup(key) {
    const listEl = $('session-list');
    const head = [...listEl.querySelectorAll('.group-head')].find((el) => el.dataset.groupKey === key);
    if (!head) return;
    let last = head;
    for (let el = head.nextElementSibling; el && !el.matches('.group-head,.linger-project-decisions'); el = el.nextElementSibling) last = el;
    const box = listEl.getBoundingClientRect();
    // The stagger translates the wrapper upward while its space is already open.
    // Reveal the final layout bounds, not that temporary visual offset.
    const transform = getComputedStyle(last).transform;
    const translateY = transform && transform !== 'none' ? new DOMMatrix(transform).m42 : 0;
    const delta = Math.min(
      last.getBoundingClientRect().bottom - translateY - box.bottom,
      head.getBoundingClientRect().top - box.top);
    if (delta <= 0) return;
    listEl.scrollBy({ top: delta, behavior: matchMedia('(prefers-reduced-motion: reduce)').matches ? 'auto' : 'smooth' });
  }

  /** 「回复中 · 3 分钟」那种时长；不到一分钟不显示，免得每帧跳数字。 */
  function fmtSince(since) {
    if (!since) return '';
    const mins = Math.floor((Date.now() - since) / 60000);
    if (mins < 1) return '';
    return mins < 60 ? mins + ' 分钟' : Math.floor(mins / 60) + ' 小时';
  }

  // ---- 列表条目左滑删除 / 多选删除 -------------------------------------------
  // （聊天页「边缘右滑返回」是另一套手势，见下方「边缘右滑返回」段；这里一律叫 rowSwipe。）
  // 列表每一帧整体重画（replaceChildren），所以滑开的是哪一行、勾了哪些都记在这里、
  // 重画时重新套上；手指还在拖的时候来帧先记着，松手再画，否则元素在手底下被换掉。
  const ROW_SWIPE_ACTION_WIDTH = 160;  // 中断 80 + 删除 80，与 CSS 一致
  const ROW_SWIPE_TRIGGER_PX = 8;      // 任一方向位移超过它才判方向（小于它当点按）
  const ROW_SWIPE_AXIS_RATIO = 1.2;    // 留出对角线待定区，避免拇指轻微弧线被过早判成竖滚
  let rowSwipeOpenId = null;           // 当前露出操作的会话 / 分组，整张列表只开一行
  let rowSwipeDrag = null;             // 正在拖的那一行
  let rowSwipeSettle = null;           // 松手动画期间也不能 replaceChildren
  let listButtonPress = null;         // Preserve the button between pointerdown and click.
  let rowSwipeSuppressClick = false;   // 拖完松手紧跟着的那一下 click 不算点击
  let listRenderDeferred = false;
  let pendingListGroupMotion = null;
  let pendingStatusListTap = '';
  let statusSwipe = null;
  let statusListMotion = null;
  let selecting = false;
  const selectedIds = new Set();
  let deletePending = false;
  let deleteArmedTimer = null;
  let stopSelectPending = false;
  let stopSelectArmedTimer = null;
  let selectStopRequest = null;
  let stopAllPending = false;
  let stopAllArmedTimer = null;
  let allStopRequest = null;
  let cancelStopAllHold = null;

  function setRowSwipeOpen(id) {
    rowSwipeOpenId = id;
    for (const el of document.querySelectorAll('#session-list [data-swipe-id]')) {
      el.classList.toggle('open', el.dataset.swipeId === id);
    }
  }

  function flushRowSwipeRender() {
    if (!rowSwipeDrag && !rowSwipeSettle && !statusSwipe && !listButtonPress && listRenderDeferred) {
      listRenderDeferred = false;
      renderList();
    }
  }

  function paintRowSwipe(d) {
    d.raf = 0;
    d.el.firstElementChild.style.transform = 'translate3d(' + d.x + 'px, 0, 0)';
  }

  function releaseRowSwipeSettle() {
    const s = rowSwipeSettle;
    if (!s) return;
    rowSwipeSettle = null;
    clearTimeout(s.timer);
    s.el.firstElementChild.removeEventListener('transitionend', s.end);
    s.el.classList.remove('settling');
  }

  // 手指与鼠标共用方向锁定和动画；触摸用 non-passive touchmove 抢在原生滚动前取消横滑。
  // 手势开始以后再修改 touch-action 不影响当前手势，无法阻止 Safari 中途接管。
  function finishRowSwipe(d, ev) {
    if (rowSwipeDrag !== d) return;
    rowSwipeDrag = null;
    if (d.raf) cancelAnimationFrame(d.raf);
    if (!d.moved) {
      // click 派发后再补帧，避免点按目标在 pointerup/touchend 中被换掉。
      setTimeout(flushRowSwipeRender, 0);
      return;
    }
    // 鼠标松手后浏览器紧接着在同一轮里派发 click；手指拖动结束则根本没有 click。
    // 所以只挡这一轮：下一个宏任务就把标记清掉，免得吞掉紧接着点「删除」的那一下。
    rowSwipeSuppressClick = true;
    setTimeout(() => { rowSwipeSuppressClick = false; }, 0);
    if (d.swipe && !d.vertical) {
      const item = d.el.firstElementChild;
      if (ev.type === 'pointercancel' || ev.type === 'touchcancel') {
        // 浏览器把这次触摸判成了滚动（或切后台）：直接归位，下一帧再解除 dragging（其间 transition: none），
        // 不做 0.2s 滑回——否则竖向滚动起手误判那一下会让右侧红条晃一下。
        const el = d.el;
        item.style.transform = '';
        setRowSwipeOpen(null);
        requestAnimationFrame(() => { el.classList.remove('dragging'); flushRowSwipeRender(); });
      } else {
        // 即使最后一次 move 尚未到 rAF，也先提交手指位置，再从这个位置平滑吸附。
        paintRowSwipe(d);
        item.getBoundingClientRect();
        d.el.classList.add('settling');
        d.el.classList.remove('dragging');
        const s = { el: d.el, timer: 0, end: null };
        s.end = (e) => {
          if (e && (e.target !== item || e.propertyName !== 'transform')) return;
          if (rowSwipeSettle !== s) return;
          releaseRowSwipeSettle();
          flushRowSwipeRender();
        };
        rowSwipeSettle = s;
        item.addEventListener('transitionend', s.end);
        s.timer = setTimeout(s.end, 280);
        setRowSwipeOpen(d.x <= -d.actionWidth / 2 ? d.id : null);
        item.style.transform = '';
      }
    }
    if (d.vertical || !d.swipe) setTimeout(flushRowSwipeRender, 0);
  }

  function attachRowSwipe(wrap, id, actionWidth = ROW_SWIPE_ACTION_WIDTH) {
    wrap.dataset.swipeId = id;
    const start = (ev, point, input, pointerId) => {
      if (rowSwipeDrag || ev.target.closest('.swipe-stop, .swipe-delete, .group-del, input')
        || (ev.target.closest('button') && !ev.target.closest('.group-toggle'))) return;
      releaseRowSwipeSettle();
      rowSwipeDrag = {
        id, el: wrap, pointerId, input,
        startX: point.clientX, startY: point.clientY,
        base: rowSwipeOpenId === id ? -actionWidth : 0,
        actionWidth,
        // 多选模式下不滑，但仍要记「拖过了」：拖完那下 click 不能当成点选。
        swipe: !selecting,
        moved: false, x: rowSwipeOpenId === id ? -actionWidth : 0, raf: 0,
        vertical: false,  // 起手判成竖向滚动后置真，本次触摸不再接管
      };
      // Establish the gesture lock before settling the group's entrance. Native
      // event dispatch may run microtasks between capture and target listeners.
      if (wrap.classList.contains('swipe-wrap')) window.lingerInteractions?.mobileGroupFinish?.($('session-list'));
    };
    const move = (ev, point, input) => {
      const d = rowSwipeDrag;
      if (!d || d.el !== wrap || d.input !== input || (point.identifier !== undefined && point.identifier !== d.pointerId) || d.vertical) return;
      const dx = point.clientX - d.startX;
      const dy = point.clientY - d.startY;
      if (!d.moved) {
        if (Math.abs(dx) < ROW_SWIPE_TRIGGER_PX && Math.abs(dy) < ROW_SWIPE_TRIGGER_PX) return;
        // 明确竖向后永久交给原生滚动；对角线先不判，横向锁定后无论弧线如何都不竖滚。
        if (Math.abs(dy) >= Math.abs(dx) * ROW_SWIPE_AXIS_RATIO) { d.vertical = true; d.moved = true; return; }
        if (Math.abs(dx) < Math.abs(dy) * ROW_SWIPE_AXIS_RATIO) return;
        // 快速反向拖动可抓住尚未结束的动画，从当前画面的位置接着走。
        d.base = new DOMMatrix(getComputedStyle(wrap.firstElementChild).transform).m41;
        d.moved = true;
        // 捕获住：手指滑出这一行再松开，pointerup 也还回到这里收尾。
        if (input === 'pointer') {
          try { wrap.setPointerCapture(d.pointerId); } catch (e) { /* 老内核没有也无妨 */ }
        }
        if (!d.swipe) return;
        wrap.classList.add('dragging');
        if (rowSwipeOpenId && rowSwipeOpenId !== id) setRowSwipeOpen(null);
      }
      if (!d.swipe) return;
      if (ev.cancelable) ev.preventDefault();
      d.x = Math.max(-d.actionWidth, Math.min(0, d.base + dx));
      if (!d.raf) d.raf = requestAnimationFrame(() => paintRowSwipe(d));
    };
    wrap.addEventListener('touchstart', (ev) => {
      if (ev.touches.length === 1) start(ev, ev.touches[0], 'touch', ev.touches[0].identifier);
    }, { passive: true });
    wrap.addEventListener('touchmove', (ev) => {
      const d = rowSwipeDrag;
      if (!d || d.el !== wrap || d.input !== 'touch') return;
      if (ev.touches.length !== 1) { finishRowSwipe(d, { type: 'touchcancel' }); return; }
      move(ev, ev.touches[0], 'touch');
    }, { passive: false });
    wrap.addEventListener('pointerdown', (ev) => {
      // 真实触摸只走 Touch Events，避免浏览器 pointercancel 把已经锁定的横滑提前收尾。
      if (ev.pointerType !== 'touch' && ev.button === 0 && ev.isPrimary) start(ev, ev, 'pointer', ev.pointerId);
    });
    wrap.addEventListener('pointermove', (ev) => {
      if (rowSwipeDrag && ev.pointerId === rowSwipeDrag.pointerId) move(ev, ev, 'pointer');
    });
    const end = (ev) => {
      const d = rowSwipeDrag;
      if (d && d.el === wrap && d.input === 'pointer' && ev.pointerId === d.pointerId) finishRowSwipe(d, ev);
    };
    wrap.addEventListener('pointerup', end);
    wrap.addEventListener('pointercancel', end);
  }

  // 兜底：捕获没拿到（老内核）而松手落在行外时，别让 rowSwipeDrag 卡着把列表重画一直欠下去。
  for (const type of ['pointerup', 'pointercancel', 'touchend', 'touchcancel']) {
    document.addEventListener(type, (ev) => {
      const d = rowSwipeDrag;
      if (!d) return;
      if (d.input === 'touch') {
        if (!type.startsWith('touch') || ![...ev.changedTouches].some(t => t.identifier === d.pointerId)) return;
      } else if (!type.startsWith('pointer') || ev.pointerId !== d.pointerId) return;
      finishRowSwipe(d, ev);
    }, { passive: true });
  }

  /** 会话条目外面那层滑动壳：条目本体不变，右边藏「中断」和「删除」。 */
  function sessionRow(s, status, unreadSet, popSet, filter, canStop) {
    const wrap = document.createElement('div');
    wrap.className = 'swipe-wrap' + (rowSwipeOpenId === s.id ? ' open' : '');
    wrap.dataset.sessionId = s.id;
    const item = sessionItem(s, status, unreadSet, popSet, filter);
    const stop = document.createElement('button');
    stop.type = 'button';
    stop.className = 'swipe-stop';
    stop.textContent = '中断';
    stop.disabled = !canStop;
    stop.addEventListener('click', (ev) => {
      ev.stopPropagation();
      stopSessionFromSwipe(s.id);
    });
    const del = document.createElement('button');
    del.type = 'button';
    del.className = 'swipe-delete';
    del.textContent = lingerMobileSessionIsChatgpt(s) ? '移除' : '删除';
    del.setAttribute('aria-label', lingerMobileSessionIsChatgpt(s) ? '仅从 Linger 移除' : '移入回收站');
    del.addEventListener('click', (ev) => {
      ev.stopPropagation();
      deleteSessions([s.id], s.title || s.id);
    });
    wrap.append(item, stop, del);
    wrap.addEventListener('keydown', event => {
      if (!selecting && event.target === item && (event.key === 'ArrowLeft' || event.key === 'Delete')) {
        event.preventDefault();
        setRowSwipeOpen(s.id);
        (event.key === 'Delete' || stop.disabled ? del : stop).focus({ preventScroll: true });
      } else if (event.key === 'Escape' && rowSwipeOpenId === s.id) {
        event.preventDefault();
        event.stopPropagation();
        setRowSwipeOpen(null);
        item.focus({ preventScroll: true });
      }
    });
    const badge = !selecting && sessionListUi?.badge(s);
    if (badge) {
      const tag = document.createElement(badge.tone === 'workflow' ? 'span' : 'button');
      tag.className = 'sl-badge sl-phone-badge';
      tag.dataset.tone = badge.tone;
      tag.textContent = badge.label;
      if (tag.tagName === 'BUTTON') {
        tag.type = 'button';
        tag.addEventListener('click', event => {
          event.stopPropagation();
          openLinkedSession(s.id, true);
        });
      }
      wrap.classList.add('sl-has-badge');
      wrap.append(tag);
    }
    attachRowSwipe(wrap, s.id);
    return wrap;
  }

  async function stopSessionFromSwipe(id) {
    setRowSwipeOpen(null);
    if (!busyIdsAmong([id]).length) return;
    try {
      const res = await api('/api/stop', { sessionId: id, antigravityStopTarget: antigravityStopTarget(id) });
      if (res.ok) showSuccess(stopOutcomeMessage(res));
      else showToast('停止失败：' + (res.error || '未知原因'));
    } catch (e) {
      if (!String(e).includes('auth')) showToast('停止失败：' + (e?.serverResponse ? e.message : '连不上桌面端'));
    }
  }

  function onSessionTap(id, title) {
    if (selecting) {
      toggleSelected(id);
      return;
    }
    openSession(id, title);
  }

  // ---- 多选 ----
  function enterSelectMode() {
    finishStatusSwipe(true);
    clearStatusListMotion();
    selecting = true;
    selectedIds.clear();
    setRowSwipeOpen(null);
    renderList();
  }

  function exitSelectMode() {
    selecting = false;
    selectedIds.clear();
    resetDeleteButton();
    resetSelectStopButton();
    renderList();
  }

  function toggleSelected(id) {
    if (selectedIds.has(id)) selectedIds.delete(id);
    else selectedIds.add(id);
    resetDeleteButton();
    resetSelectStopButton();
    renderList();
  }

  /** 当前可见（搜索 ∩ 状态）的会话 id；「全选」只作用于它们。 */
  function visibleSessionIds() {
    // Same engine scope as the list / wait·replying chips (current clientEngine).
    const all = typeSessions((frame && frame.sessions) || []);
    const statuses = (frame && frame.waitSnapshot && frame.waitSnapshot.sessionRuntimeStatuses) || {};
    return lingerMobileFilterSessions(all, statuses, searchQuery, statusFilter, unreadIds()).map((s) => s.id);
  }

  function setStatusFilter(next) {
    let parsed = lingerMobileParseStatusFilter(next);
    if (parsed === statusFilter && parsed !== 'all') parsed = 'all';
    finishStatusSwipe(true);
    const changed = parsed !== statusFilter;
    statusFilterUserSelected = true;
    statusFilter = parsed;
    if (changed) pendingStatusListTap = statusListMotionContext();
    try { localStorage.setItem(LINGER_STATUS_FILTER_STORAGE_KEY, parsed); } catch (e) { /* 隐私模式 */ }
    renderList();
  }

  // The status strip and an inward swipe from the list's rightmost 44px own
  // paging immediately. Interior row swipes retain their stop/delete actions.
  function statusListBody() {
    return !$('list-empty').hidden ? $('list-empty') : $('session-list');
  }

  function cancelSessionListView() {
    window.lingerInteractions?.cancelView?.($('session-list'));
    window.lingerInteractions?.cancelView?.($('list-empty'));
  }

  function animateSessionList(identity, options) {
    const body = statusListBody();
    window.lingerInteractions?.cancelView?.(body === $('session-list') ? $('list-empty') : $('session-list'));
    window.lingerInteractions?.view?.(body, identity, { ...options, force: true });
  }

  function statusListMotionContext() {
    return JSON.stringify([clientEngine, statusFilter, searchQuery, sessionType()]);
  }

  function clearStatusListMotion() {
    if (!statusListMotion) return;
    const motion = statusListMotion;
    statusListMotion = null;
    motion.animations.forEach(animation => animation.cancel());
    motion.ghost?.remove();
    motion.preview?.remove();
  }

  function trackStatusListMotion(motion) {
    motion.context = statusListMotionContext();
    statusListMotion = motion;
    Promise.allSettled(motion.animations.map(animation => animation.finished)).then(() => {
      if (statusListMotion === motion) clearStatusListMotion();
    });
  }

  function statusPageTiming() {
    const style = getComputedStyle(statusStrip);
    return { duration: parseFloat(style.getPropertyValue('--status-page-duration')) || 250,
      easing: style.getPropertyValue('--status-page-easing').trim() || 'ease-out' };
  }

  function captureStatusList(direction = 0) {
    const body = statusListBody();
    const previous = statusListMotion;
    const reversing = direction && previous?.body === body && previous.direction === -direction;
    const style = getComputedStyle(body);
    const dragX = body.style.transform ? new DOMMatrix(style.transform).m41 : 0;
    const motionX = reversing ? new DOMMatrix(style.transform).m41 : 0;
    // During a reversal both pages can pick up from the positions already on screen.
    const continueMotion = Math.abs(motionX) > 1 && Math.abs(motionX) < body.offsetWidth - 1;
    clearStatusListMotion();
    cancelSessionListView();
    if ($('list-screen').hidden || lingerMobileMotionReduced()) return null;
    const box = body.getBoundingClientRect();
    if (!box.width || !box.height) return null;
    const ghost = body.cloneNode(true);
    ghost.removeAttribute('id');
    ghost.querySelectorAll('[id]').forEach(el => el.removeAttribute('id'));
    ghost.classList.add('status-list-ghost');
    ghost.inert = true;
    ghost.setAttribute('aria-hidden', 'true');
    Object.assign(ghost.style, { left: (box.left - dragX) + 'px', top: box.top + 'px',
      width: box.width + 'px', height: box.height + 'px', transform: 'none', opacity: style.opacity,
      paddingBottom: style.paddingBottom, scrollbarGutter: style.scrollbarGutter });
    document.body.append(ghost);
    ghost.scrollTop = body.scrollTop;
    return { ghost, width: box.width, x: continueMotion ? motionX : dragX };
  }

  function playStatusList(outgoing, direction) {
    if (!outgoing) return;
    if (!direction || $('list-screen').hidden) { outgoing.ghost.remove(); return; }
    const body = statusListBody();
    const distance = outgoing.width;
    const options = statusPageTiming();
    const animations = [
      outgoing.ghost.animate([{ transform: 'translateX(' + outgoing.x + 'px)' },
        { transform: 'translateX(' + (-direction * distance) + 'px)' }], options),
      body.animate([{ transform: 'translateX(' + (direction * distance + outgoing.x) + 'px)' },
        { transform: 'translateX(0)' }], options),
    ];
    trackStatusListMotion({ ghost: outgoing.ghost, animations, body, direction });
  }

  function createStatusSwipePreview(swipe, filter, direction) {
    const rawAll = frame?.sessions || [];
    const unreadSet = new Set(unreadIds());
    const all = listSessions(rawAll, unreadSet);
    const statuses = frame?.waitSnapshot?.sessionRuntimeStatuses || {};
    const searching = swipe.query.trim() !== '';
    const sessions = lingerMobileFilterSessions(all, statuses, swipe.query, filter, unreadSet);
    const groups = sidebarGroupsFor(sessions, statuses, searching, rawAll, filter);
    const hasList = sessionListHasContent(sessions, groups);
    const page = hasList ? document.createElement('div') : $('list-empty').cloneNode(true);
    if (hasList) {
      page.className = 'scroll';
      page.append(...buildSessionListNodes({ groups, sessions, statuses, searching, filter, unreadSet, query: swipe.query }));
    } else {
      paintEmptySessionList(page, searching, filter, all.length > 0);
      page.hidden = false;
      page.removeAttribute('id');
      page.querySelectorAll('[id]').forEach(el => el.removeAttribute('id'));
    }
    page.classList.add('status-list-preview');
    page.dataset.statusPreview = filter;
    const viewport = document.createElement('div');
    viewport.className = 'status-list-preview-viewport';
    viewport.inert = true;
    viewport.setAttribute('aria-hidden', 'true');
    const { left, top, width, height } = swipe.bounds;
    Object.assign(viewport.style, { left: left + 'px', top: top + 'px', width: width + 'px', height: height + 'px' });
    viewport.append(page);
    return { viewport, page, filter, direction, sessions, groups, hasList };
  }

  function updateStatusSwipePreview(swipe, direction) {
    const filter = swipe.next?.dataset.status;
    if (!filter || !swipe.distance) {
      swipe.preview?.viewport.remove();
      swipe.preview = null;
      return;
    }
    if (swipe.preview?.filter !== filter) {
      swipe.preview?.viewport.remove();
      // Paint each neighboring result at most once per gesture. Later touch
      // moves only translate the two pages that share the viewport.
      swipe.previews ??= new Map();
      let preview = swipe.previews.get(filter);
      if (!preview) {
        preview = createStatusSwipePreview(swipe, filter, direction);
        swipe.previews.set(filter, preview);
      }
      swipe.preview = preview;
      document.body.append(preview.viewport);
      if (preview.hasList) {
        preview.page.scrollTop = $('session-list').scrollTop;
        revealLatestListSession(preview.sessions, preview.groups, preview.page);
      }
    }
    const x = direction * swipe.width + swipe.distance;
    swipe.preview.page.style.transform = 'translate3d(' + x + 'px,0,0)';
  }

  function startStatusSwipe(ev, point, input) {
    const strip = ev.target.closest('#status-filter');
    if (statusSwipe || !frame || view || selecting || (!strip && rowSwipeOpenId) || listButtonPress
      || (!strip && (ev.target.closest('input, textarea, a, [contenteditable], .skel-list')
        || (ev.target.closest('button') && !ev.target.closest('.group-toggle'))))) return;
    const body = strip ? statusListBody() : ev.target.closest('#session-list, #list-empty');
    if (!body) return;
    statusSwipe = { input, id: point.identifier ?? point.pointerId, body,
      engine: clientEngine, filter: statusFilter, query: searchQuery, x: point.clientX, y: point.clientY,
      row: strip ? null : ev.target.closest('[data-swipe-id]'),
      edgeStart: !strip && point.clientX >= $('list-screen').getBoundingClientRect().right - 44,
      locked: false, vertical: false,
      dx: 0, offset: 0, lastX: point.clientX, lastAt: performance.now(), vx: 0 };
  }

  function moveStatusSwipe(ev, point) {
    const s = statusSwipe;
    if (!s || s.vertical) return;
    if (s.engine !== clientEngine || s.filter !== statusFilter || s.query !== searchQuery || view || selecting) {
      finishStatusSwipe(true); return;
    }
    const dx = point.clientX - s.x, dy = point.clientY - s.y;
    if (!s.horizontal) {
      if (Math.abs(dx) < ROW_SWIPE_TRIGGER_PX && Math.abs(dy) < ROW_SWIPE_TRIGGER_PX) return;
      if (Math.abs(dy) >= Math.abs(dx) * 1.2) { s.vertical = true; return; }
      if (Math.abs(dx) < Math.abs(dy) * 1.2) return;
      s.horizontal = true;
    }
    if (!s.locked) {
      // Edge paging locks before the row's handler can reveal destructive actions.
      const rowAction = s.row && dx < 0 && !s.edgeStart;
      if (rowAction && Math.abs(dx) < ROW_SWIPE_ACTION_WIDTH + 24) return;
      s.locked = true;
      clearStatusListMotion();
      cancelSessionListView();
      s.offset = rowAction ? -(ROW_SWIPE_ACTION_WIDTH + 4) : 0;
      s.bounds = s.body.getBoundingClientRect();
      s.width = s.bounds.width;
      s.threshold = Math.min(80, s.width * .22);
      const strip = $('status-filter');
      s.buttons = [...strip.querySelectorAll('[data-status]:not(:disabled)')];
      s.index = s.buttons.findIndex(btn => btn.dataset.status === statusFilter);
      s.indicator = window.lingerInteractions?.dragStrip?.(strip);
      const row = rowSwipeDrag;
      if (row) {
        if (row.raf) cancelAnimationFrame(row.raf);
        row.el.firstElementChild.style.transform = '';
        row.el.classList.remove('dragging');
        rowSwipeDrag = null;
      }
      releaseRowSwipeSettle();
      setRowSwipeOpen(null);
      window.lingerInteractions?.mobileGroupFinish?.($('session-list'));
    }
    if (ev.cancelable) ev.preventDefault();
    ev.stopPropagation();
    const now = performance.now();
    s.vx = (point.clientX - s.lastX) / Math.max(1, now - s.lastAt);
    s.lastX = point.clientX; s.lastAt = now; s.dx = dx;
    const travel = s.offset ? Math.min(0, dx - s.offset) : dx;
    const direction = travel < 0 ? 1 : -1;
    s.next = s.buttons[s.index + direction];
    s.travel = travel;
    s.distance = s.next ? Math.sign(travel) * Math.min(Math.abs(travel), s.width)
      : Math.sign(travel) * Math.min(48, Math.abs(travel) * .2);
    if (!lingerMobileMotionReduced()) {
      updateStatusSwipePreview(s, direction);
      s.body.style.transform = 'translate3d(' + s.distance + 'px,0,0)';
      s.indicator?.move(s.next, Math.abs(s.distance) / Math.max(1, s.width));
    }
  }

  function finishStatusSwipe(cancelled) {
    const s = statusSwipe;
    if (!s) return;
    statusSwipe = null;
    if (!s.locked) { setTimeout(flushRowSwipeRender, 0); return; }
    const sameContext = !view && !selecting && s.engine === clientEngine
      && s.filter === statusFilter && s.query === searchQuery;
    const travel = s.travel || 0;
    const commit = !cancelled && sameContext && s.next && (Math.abs(travel) >= s.threshold
      || (Math.abs(travel) > 24 && performance.now() - s.lastAt < 100
        && Math.abs(s.vx) > .45 && Math.sign(s.vx) === Math.sign(travel)));
    const outgoing = commit ? captureStatusList() : null;
    s.body.style.removeProperty('transform');
    if (commit) {
      s.preview?.viewport.remove();
      forceStatusFilter(s.next.dataset.status);
      playStatusList(outgoing, travel < 0 ? 1 : -1);
    } else if (sameContext && !lingerMobileMotionReduced()) {
      clearStatusListMotion();
      const timing = statusPageTiming();
      const animations = [s.body.animate([{ transform: 'translateX(' + (s.distance || 0) + 'px)' },
        { transform: 'translateX(0)' }], timing)];
      if (s.preview) {
        const edge = s.preview.direction * s.width;
        animations.push(s.preview.page.animate([{ transform: 'translateX(' + (edge + s.distance) + 'px)' },
          { transform: 'translateX(' + edge + 'px)' }], timing));
      }
      trackStatusListMotion({ animations, body: s.body, preview: s.preview?.viewport });
    } else s.preview?.viewport.remove();
    s.indicator?.release();
    flushRowSwipeRender();
  }

  /** 指定落到某一档。再点同一枚芯片会回「全部」，这里不能来回翻。 */
  function forceStatusFilter(next) {
    const parsed = lingerMobileParseStatusFilter(next);
    statusFilterUserSelected = true;
    if (statusFilter === parsed) return;
    statusFilter = parsed;
    try { localStorage.setItem(LINGER_STATUS_FILTER_STORAGE_KEY, parsed); } catch (e) { /* 隐私模式 */ }
    renderList();
  }

  /** 点进来时列表还标着回复中，先记住。真正跳走等这一轮变成等待回复。 */
  function armReplyingListReturn(id) {
    if (!id) return;
    const session = (frame && frame.sessions && frame.sessions.find((s) => s && s.id === id)) || { id };
    const kind = lingerMobileListStatusKind(runtimeStatusOf(id), session);
    if (statusFilter === 'replying' && kind === 'replying') rememberReplyingListReturn(session);
    else if (replyListReturn?.id !== id) replyListReturn = null;
  }

  function rememberReplyingListReturn(session) {
    const {id} = session;
    const reviewing = ['repairing','reviewing','stopping'].includes(session.sessionList?.repairStage);
    replyListReturn = {id, reviewing: reviewing || (replyListReturn?.id === id && replyListReturn.reviewing)};
  }

  /**
   * 正在看的会话是从「回复中」点进来的，这一轮变成等待回复：
   * 滤镜落到「等待回复」，并离开详情回到列表。停成离线先不动，中间闪一下不算答完。
   */
  function syncReplyingListReturn(turned) {
    // An explicit notification tap or decision stays in the chat as status catches up.
    if (view && (history.state?.fromNotification || lingerMobileHasPendingDecision(frame, view) || turnStopMatches(turnStopTarget)
      || turnStopFeedback?.stopped && turnStopMatches(turnStopFeedback))) {
      replyListReturn = null;
      return;
    }
    // On the list, another chat can finish while others keep replying. Its
    // notice must lead to a visible row, rather than a stale 回复中 filter.
    if (!view && !selecting && !searchQuery.trim() && statusFilter === 'replying') {
      const ids = new Set(turned || []);
      const returned = engineSessions(frame && frame.sessions).filter((s) => ids.has(s.id));
      if (returned.length) revealTurnSessions(returned.map((s) => s.id));
    }
    if (!view || statusFilter !== 'replying') {
      if (statusFilter !== 'replying') replyListReturn = null;
      return;
    }
    const session = (frame && frame.sessions && frame.sessions.find((s) => s && s.id === view)) || { id: view };
    const kind = lingerMobileListStatusKind(runtimeStatusOf(view), session);
    if (kind === 'replying') {
      rememberReplyingListReturn(session);
      return;
    }
    if (!lingerMobileShouldReturnToWaitingList(statusFilter, replyListReturn?.id, view, kind)) {
      if (replyListReturn?.id !== view) replyListReturn = null;
      return;
    }
    const followingReview = replyListReturn.reviewing || !!session.sessionList?.repairStage;
    replyListReturn = null;
    revealTurnSessions([view]);
    if (!followingReview) backToList();
  }

  /** 通知跳转同时校正客户端、状态、搜索和目标组；只展开包含目标的组。 */
  function revealTurnSessions(ids) {
    const wanted = new Set(ids || []);
    const all = (frame && frame.sessions) || [];
    const targets = all.filter(s => wanted.has(s.id) && chatgptLifecycleUi?.inMain(s) !== false);
    if (!targets.length) return;
    const target = targets.find((s) => lingerMobileSessionMatchesEngine(s, clientEngine)) || targets[0];
    const engine = lingerMobileEngineOptions().find((opt) => lingerMobileSessionMatchesEngine(target, opt.value))?.value || 'cursor';
    const statuses = (frame.waitSnapshot && frame.waitSnapshot.sessionRuntimeStatuses) || {};
    // 打开哪条就进入它的真实状态列表；在线空闲没有单独列表，归入全部。
    const kind = lingerMobileListStatusKind(statuses[target.id], target);
    statusFilter = kind === 'online' || kind === 'idle' ? 'all' : lingerMobileParseStatusFilter(kind);
    searchQuery = '';
    $('search').value = '';
    const sessions = lingerMobileFilterSessions(lingerMobileSessionsForEngine(all, engine), statuses, '', statusFilter, unreadIds());
    // 点通知也是明确选择；同一客户端也挡住 preferBusy 自动改选。
    setClientEngine(engine, { animateList: false });
    if (!sessionListUi?.matches(target, sessionType())) setSessionType('all', false);
    const groups = buildSidebarGroups(sessions, statuses, false, { forceExpand: true });
    const expand = new Set(groups.filter((g) => g.sessions.some((s) => wanted.has(s.id))).map((g) => g.key));
    collapsedGroups = collapsedGroups.filter((key) => !expand.has(key));
    try {
      localStorage.setItem(LINGER_STATUS_FILTER_STORAGE_KEY, statusFilter);
      localStorage.setItem(LINGER_GROUP_COLLAPSED_STORAGE_KEY, JSON.stringify(collapsedGroups));
    } catch (e) { /* 隐私模式 */ }
    renderList({revealSessionId:target.id, preserveScroll:true});
  }

  function renderStatusFilter(counts) {
    const el = statusStrip;
    $('list-screen').dataset.statusFilter = statusFilter;
    const focused = el.contains(document.activeElement);
    const options = lingerMobileStatusFilterOptionsFor(clientEngine);
    options.forEach((opt) => {
      const on = statusFilter === opt.value;
      let btn = el.querySelector('[data-status="' + opt.value + '"]');
      if (!btn) {
        btn = document.createElement('button');
        const content = document.createElement('span');
        content.className = 'status-chip-content';
        content.setAttribute('data-motion-anchor', '');
        const label = document.createElement('span');
        label.className = 'status-chip-label';
        label.textContent = opt.shortLabel ?? opt.label;
        const count = document.createElement('span');
        count.className = 'status-chip-count';
        content.append(label, count);
        btn.append(content);
        btn.dataset.status = opt.value;
        el.append(btn);
      }
      statusStripResize?.observe(btn);
      const empty = opt.value === 'unread' && !(counts && counts.unread > 0);
      btn.type = 'button';
      btn.className = 'status-chip' + (on ? ' on' : '')
        + (opt.value === 'unread' ? ' status-chip--unread' : '') + (empty ? ' is-empty' : '');
      btn.setAttribute('role', 'radio');
      btn.setAttribute('aria-checked', on ? 'true' : 'false');
      btn.disabled = empty;
      if (empty) btn.setAttribute('aria-hidden', 'true');
      else btn.removeAttribute('aria-hidden');
      const n = counts && counts[opt.value] != null ? counts[opt.value] : 0;
      const count = btn.querySelector('.status-chip-count');
      count.textContent = n > 99 ? '99+' : String(n);
      window.lingerInteractions?.number(count);
      const label = opt.accessibleLabel ?? opt.label;
      btn.setAttribute('aria-label', (opt.value === 'unread' ? '当前客户端未读' : label) + ' ' + n);
      btn.title = label + ' ' + n;
      btn.tabIndex = on && !empty ? 0 : -1;
      btn.onclick = () => setStatusFilter(opt.value);
      btn.onkeydown = event => {
        if (!['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(event.key)) return;
        event.preventDefault();
        const buttons = [...el.querySelectorAll('[role=radio]:not(:disabled)')];
        const i = buttons.indexOf(btn);
        const next = event.key === 'Home' ? 0 : event.key === 'End' ? buttons.length - 1
          : (i + (event.key === 'ArrowRight' ? 1 : -1) + buttons.length) % buttons.length;
        if (next !== i) setStatusFilter(buttons[next].dataset.status);
      };
    });
    const selected = el.querySelector('[aria-checked="true"]');
    window.lingerInteractions?.strip(el);
    if (focused && selected) selected.focus({ preventScroll: true });
    if (!el.clientWidth || !selected) return;
    const key = statusFilter + ':' + el.clientWidth;
    if (el.dataset.revealedFilter === key) return;
    el.dataset.revealedFilter = key;
    revealSelectedStatusFilter();
  }

  function toggleSelectAll() {
    const visible = visibleSessionIds();
    if (visible.length && visible.every((id) => selectedIds.has(id))) {
      for (const id of visible) selectedIds.delete(id);
    } else {
      for (const id of visible) selectedIds.add(id);
    }
    resetDeleteButton();
    resetSelectStopButton();
    renderList();
  }

  function renderSelectBars() {
    $('list-topbar').hidden = selecting;
    $('select-bar').hidden = !selecting;
    $('select-actions').hidden = !selecting;
    $('list-screen').classList.toggle('is-selecting', selecting);
    renderStopAllMenu();
    if (!selecting) return;
    const n = selectedIds.size;
    $('select-count').textContent = '已选 ' + n;
    const visible = visibleSessionIds();
    $('select-all').textContent = visible.length && visible.every((id) => selectedIds.has(id)) ? '取消全选' : '全选';
    const btn = $('select-delete');
    btn.disabled = deletePending || n === 0;
    if (!btn.classList.contains('confirm')) btn.textContent = n ? '删除 (' + n + ')' : '删除';
    paintSelectStopButton();
  }

  function resetDeleteButton() {
    clearTimeout(deleteArmedTimer);
    deleteArmedTimer = null;
    const btn = $('select-delete');
    btn.classList.remove('confirm');
    btn.textContent = selectedIds.size ? '删除 (' + selectedIds.size + ')' : '删除';
    btn.disabled = deletePending || selectedIds.size === 0;
  }

  /** 批量删除两步确认（与「停止」同一套）：一次删掉一批，误触代价比单删大得多。 */
  function onBatchDeleteTap() {
    if (!selectedIds.size || deletePending) return;
    const btn = $('select-delete');
    if (!btn.classList.contains('confirm')) {
      resetSelectStopButton();
      btn.classList.add('confirm');
      btn.textContent = '确认删除 ' + selectedIds.size + ' 个？';
      clearTimeout(deleteArmedTimer);
      deleteArmedTimer = setTimeout(resetDeleteButton, 4000);
      return;
    }
    deleteSessions([...selectedIds]);
  }

  /** Grok Bot 空闲在线用 waitingUser，只把真实回复中算进停止清单。 */
  function lingerMobileStatusIsStoppableBusy(id, st) {
    if (!st) return false;
    if (/^grokbot-/i.test(String(id || ''))) return st.status === 'replying';
    return st.status === 'waitingUser' || st.status === 'replying';
  }

  function busyIdsAmong(ids) {
    if (!ids.length) return [];
    const stoppable = new Set(allBusyIds());
    return ids.filter(id => stoppable.has(id));
  }

  function allBusyIds() {
    const statuses = (frame && frame.waitSnapshot && frame.waitSnapshot.sessionRuntimeStatuses) || {};
    const allowed = new Set(engineSessions((frame && frame.sessions) || []).map((s) => s.id));
    if (Array.isArray(frame?.stoppableSessionIds)) return frame.stoppableSessionIds.filter(id => allowed.has(id));
    return Object.keys(statuses).filter((id) =>
      allowed.has(id) && lingerMobileStatusIsStoppableBusy(id, statuses[id]));
  }

  function antigravityStopTarget(id) {
    return frame?.waitSnapshot?.antigravityStopTargets?.[id];
  }

  function stopBatchRequest(ids) {
    return { sessionIds: ids, antigravityStopTargets: Object.fromEntries(
      ids.map(id => [id, antigravityStopTarget(id)]).filter(([, target]) => typeof target === 'string')) };
  }

  function stopOutcomeMessage(result) {
    if (result?.stopOutcome === 'ended') return '原回合已结束';
    if (result?.stopOutcome === 'localWaitCleared') return '已清理本地等待';
    return '已让 agent 停下';
  }

  function toastStopBatch(res) {
    const stopped = (res && Array.isArray(res.stopped)) ? res.stopped : [];
    const failed = (res && Array.isArray(res.failed)) ? res.failed : [];
    if (!res || !res.ok) {
      showToast('停止失败：' + ((res && res.error) || '未知原因'));
      return;
    }
    const label = stopped.some(entry => entry.result?.stopOutcome) ? '已处理 ' : '已中断 ';
    if (failed.length) {
      const pending = failed.filter(entry => entry.pending).length;
      const detail = [pending && pending + ' 个待核对', failed.length > pending && (failed.length - pending) + ' 个失败'].filter(Boolean).join('，');
      showToast(label + stopped.length + ' 个，' + detail + '：' + (failed[0].error || ''));
    } else if (stopped.length) {
      showSuccess(stopped.length === 1 && stopped[0].result?.stopOutcome ? stopOutcomeMessage(stopped[0].result) : label + stopped.length + ' 个');
    }
  }

  function paintSelectStopButton() {
    const btn = $('select-stop');
    if (!btn) return;
    const count = busyIdsAmong([...selectedIds]).length;
    btn.disabled = stopSelectPending || count === 0;
    if (btn.disabled) btn.classList.remove('confirm');
    if (stopSelectPending) btn.textContent = '停止中…';
    else if (btn.classList.contains('confirm')) btn.textContent = '确认停止 ' + count + ' 个？';
    else btn.textContent = count ? '停止 (' + count + ')' : '停止';
  }

  function resetSelectStopButton() {
    clearTimeout(stopSelectArmedTimer);
    stopSelectArmedTimer = null;
    selectStopRequest = null;
    $('select-stop')?.classList.remove('confirm');
    paintSelectStopButton();
  }

  async function onSelectStopTap() {
    if (stopSelectPending) return;
    const ids = busyIdsAmong([...selectedIds]);
    if (!ids.length) { resetSelectStopButton(); return; }
    const btn = $('select-stop');
    if (!btn.classList.contains('confirm')) {
      resetDeleteButton();
      selectStopRequest = stopBatchRequest(ids);
      btn.classList.add('confirm');
      paintSelectStopButton();
      clearTimeout(stopSelectArmedTimer);
      stopSelectArmedTimer = setTimeout(resetSelectStopButton, 4000);
      return;
    }
    const request = selectStopRequest;
    if (!request) return;
    request.sessionIds = request.sessionIds.filter(id => ids.includes(id));
    if (!request.sessionIds.length) { resetSelectStopButton(); return; }
    stopSelectPending = true;
    resetSelectStopButton();
    try {
      const res = await api('/api/stop', request);
      toastStopBatch(res);
    } catch (e) {
      if (!String(e).includes('auth')) showToast('停止失败：连不上桌面端');
    } finally {
      stopSelectPending = false;
      resetSelectStopButton();
    }
  }

  function renderStopAllMenu() {
    const el = $('list-stop-all');
    if (!el) return;
    const ids = allBusyIds();
    const n = ids.length;
    const label = lingerMobileEngineOptions().find(opt => opt.value === clientEngine)?.label || '当前客户端';
    $('stop-all-count').textContent = String(n);
    const changedEngine = el.dataset.engine !== clientEngine;
    el.dataset.engine = clientEngine;
    $('stop-all-btn').title = '长按停止 ' + label + ' 的 ' + n + ' 个可停止会话；包含等待回复，键盘按回车两次确认';
    $('stop-all-description').textContent = $('stop-all-btn').title;
    el.hidden = selecting || n < 2;
    if (el.hidden || changedEngine) {
      cancelStopAllHold?.();
      resetStopAllButton();
    }
    const tools = $('list-tools');
    tools.hidden = el.hidden && $('groups-toggle').hidden && $('select-btn').hidden
      && $('automation-history-button').hidden && $('session-archive-button').hidden;
    if (tools.hidden) tools.open = false;
    else if (el.hidden && el.contains(document.activeElement)) $('list-tools-trigger').focus({ preventScroll: true });
  }

  function resetStopAllButton() {
    clearTimeout(stopAllArmedTimer);
    stopAllArmedTimer = null;
    allStopRequest = null;
    const btn = $('stop-all-btn');
    if (!btn) return;
    btn.classList.remove('confirm');
    $('stop-all-label').textContent = stopAllPending ? '停止中…' : '停止全部';
    $('stop-all-count').hidden = stopAllPending;
    btn.disabled = stopAllPending;
    btn.setAttribute('aria-busy', String(stopAllPending));
  }

  async function onStopAllTap(captured) {
    if (stopAllPending || selecting || !$('list-tools').open) return;
    const busy = allBusyIds();
    if (busy.length < 2) {
      resetStopAllButton();
      return;
    }
    const btn = $('stop-all-btn');
    if (!btn.classList.contains('confirm')) {
      allStopRequest = stopBatchRequest(busy);
      btn.classList.add('confirm');
      $('stop-all-label').textContent = '确认停止 ' + busy.length + ' 个？';
      $('stop-all-count').hidden = true;
      clearTimeout(stopAllArmedTimer);
      stopAllArmedTimer = setTimeout(resetStopAllButton, 4000);
      return;
    }
    const request = Array.isArray(captured?.sessionIds) ? captured : allStopRequest;
    const ids = request?.sessionIds.filter(id => busy.includes(id)) || [];
    if (!ids.length) {
      resetStopAllButton();
      return;
    }
    const stopEngine = clientEngine;
    stopAllPending = true;
    resetStopAllButton();
    try {
      const res = await api('/api/stop', { ...request, sessionIds: ids });
      toastStopBatch(res);
      if (res?.ok && !res.failed?.length && clientEngine === stopEngine && $('list-tools').open && !$('list-screen').hidden) {
        $('list-tools').open = false;
        $('list-tools-trigger').focus();
      }
    } catch (e) {
      if (!String(e).includes('auth')) showToast('停止失败：连不上桌面端');
    } finally {
      stopAllPending = false;
      resetStopAllButton();
      renderStopAllMenu();
    }
  }

  /** 自绘确认框；showModal 负责焦点圈定与背景禁用，内容和外观由页面绘制。 */
  function confirmGroupDelete(name, count, groupKey) {
    const dialog = $('group-delete-dialog');
    if (dialog.open) return Promise.resolve(false);
    dialog.dataset.client = client;
    const returnEngine = clientEngine, returnFocus = document.activeElement;
    setRowSwipeOpen(null);
    $('group-delete-title').textContent = count ? '删除分组？' : '删除空分组？';
    $('group-delete-name').textContent = name;
    $('group-delete-description').textContent = count
      ? '将删除此分组下的 ' + count + ' 个会话。删除后可通过会话 ID 恢复。'
      : '该分组没有会话，删除后将从当前客户端列表中移除。';
    $('group-delete-confirm').textContent = count ? '删除 ' + count + ' 个会话' : '删除分组';
    dialog.returnValue = 'cancel';
    return new Promise((resolve) => {
      dialog.addEventListener('close', () => {
        const confirmed = dialog.returnValue === 'delete';
        if (!confirmed && !dialog.open && !view && !$('list-screen').hidden) {
          const visible = element => element?.isConnected && !element.disabled
            && !element.closest('[hidden],[inert]') && element.getClientRects().length
            && getComputedStyle(element).visibility === 'visible';
          const active = document.activeElement;
          const focusMoved = active !== returnFocus && active !== document.body && active !== document.documentElement
            && !dialog.contains(active) && visible(active);
          const otherModal = [...document.querySelectorAll('dialog[open],.sheet:not([hidden]),[role="dialog"][aria-modal="true"]')]
            .some(visible);
          // Native close can return to the now-hidden swipe action. Resolve the
          // current group node after SSE, without taking focus from another view.
          if (!focusMoved && !otherModal) {
            const toggle = clientEngine === returnEngine && groupKey
              ? $('session-list').querySelector('.group-head[data-group-key="' + CSS.escape(groupKey) + '"] .group-toggle') : null;
            [toggle, $('list-tools-trigger'), $('search')].find(visible)?.focus({ preventScroll: true });
          }
        }
        resolve(confirmed);
      }, { once: true });
      dialog.showModal();
    });
  }

  $('group-delete-cancel').addEventListener('click', () => $('group-delete-dialog').close('cancel'));
  $('group-delete-confirm').addEventListener('click', () => $('group-delete-dialog').close('delete'));
  $('group-delete-dialog').addEventListener('keydown', (ev) => {
    if (ev.key !== 'Tab') return;
    const first = $('group-delete-cancel');
    const last = $('group-delete-confirm');
    if ((!ev.shiftKey && document.activeElement === last) || (ev.shiftKey && document.activeElement === first)) {
      ev.preventDefault();
      (ev.shiftKey ? last : first).focus();
    }
  });

  /** 删除当前组的会话（含折叠成员）；没有会话的项目组只移除空壳。 */
  async function deleteProjectGroup(group) {
    if (!group || deletePending || selecting || group.botAgent) return;
    const name = String(group.name || '该分组').trim() || '该分组';
    const all = typeSessions((frame && frame.sessions) || []);
    const statuses = (frame && frame.waitSnapshot && frame.waitSnapshot.sessionRuntimeStatuses) || {};
    const visible = lingerMobileFilterSessions(all, statuses, searchQuery, statusFilter, unreadIds());
    const ids = lingerMobileGroupMemberIds(visible, statuses, group.key);
    if (!ids.length) {
      if (!group.path || group.key === LINGER_UNGROUPED_KEY) return;
      if (!await confirmGroupDelete(name, 0, group.key)) return;
      dismissedGroups.add(clientEngine + '|' + lingerMobileNormalizeGroupKey(group.path));
      try {
        localStorage.setItem(LINGER_GROUP_DISMISSED_STORAGE_KEY, JSON.stringify([...dismissedGroups]));
      } catch (e) { /* 隐私模式写不了时仍保留内存态 */ }
      renderList();
      showSuccess('已删除空分组「' + name + '」');
      return;
    }
    const ok = await confirmGroupDelete(name, ids.length, group.key);
    if (!ok) return;
    await deleteSessions(ids);
  }

  async function deleteGrokBotGroup(group) {
    if (!group || deletePending) return;
    if (clientEngine !== 'grok-bot' || !group.botAgent) return;
    const name = String(group.name || group.agentName || '\u4f1a\u8bdd').trim() || '\u4f1a\u8bdd';
    const agentId = String(group.agentId || '').trim();
    const unbound = !agentId && (group.key === 'agent:__unbound__' || group.agentId === '');
    const count = group.count || (Array.isArray(group.sessions) ? group.sessions.length : 0);
    if (!agentId && !unbound) return;
    if (!count) return;
    const ok = await confirmGroupDelete(name, count, group.key);
    if (!ok) return;
    deletePending = true;
    try {
      const payload = unbound ? { unbound: true } : { agentId: agentId };
      if (Array.isArray(frame?.sessionWorkflowRuns)) {
        await submitListRemoval('/api/grok-bot/delete-group', payload, count);
        return;
      }
      const res = await api('/api/grok-bot/delete-group', payload);
      if (res && res.ok === false) {
        showToast('\u5220\u9664\u4f1a\u8bdd\u5931\u8d25\uff1a' + (res.error || '\u672a\u77e5\u539f\u56e0'));
        return;
      }
      // Optimistic: drop this group's sessions from the local frame.
      if (frame && Array.isArray(frame.sessions)) {
        frame.sessions = frame.sessions.filter((s) => {
          const sid = lingerMobileSessionBotAgentId(s);
          if (unbound) return !!sid;
          return sid !== agentId;
        });
      }
      selectedIds.clear();
      persistSeenTurns();
      rowSwipeOpenId = null;
      renderBadge();
      if (selecting) exitSelectMode();
      else renderList();
      const deleted = (res && res.deleted != null) ? res.deleted : count;
      showSuccess('\u5df2\u5220\u9664\u4f1a\u8bdd\u300c' + name + '\u300d\uff08' + deleted + ' \u4e2a\u4f1a\u8bdd\uff09\uff0c\u684c\u9762\u56de\u6536\u7ad9\u53ef\u6062\u590d');
    } catch (e) {
      if (!String(e).includes('auth')) showToast('\u5220\u9664\u4f1a\u8bdd\u5931\u8d25\uff1a\u8fde\u4e0d\u4e0a\u684c\u9762');
    } finally {
      deletePending = false;
      resetDeleteButton();
    }
  }

  /** 单删与批量同一个口。`label` 有值 = 单删，toast 报标题；否则报个数。 */
  async function deleteSessions(ids, label) {
    if (!ids.length || deletePending) return;
    deletePending = true;
    resetDeleteButton();
    try {
      if (Array.isArray(frame?.sessionWorkflowRuns)) {
        await submitListRemoval('/api/sessions/delete', { sessionIds: ids }, ids.length, label);
        return;
      }
      // Grok Bot flat list: bound Bot rows soft-delete by agentId (same as former group delete).
      if (clientEngine === 'grok-bot' && frame && Array.isArray(frame.sessions)) {
        const byId = new Map(frame.sessions.map((s) => [s.id, s]));
        const agentIds = [];
        const unboundIds = [];
        const seen = new Set();
        for (const id of ids) {
          const s = byId.get(id);
          const agentId = s ? lingerMobileSessionBotAgentId(s) : '';
          if (agentId) {
            if (!seen.has(agentId)) { seen.add(agentId); agentIds.push(agentId); }
          } else {
            unboundIds.push(id);
          }
        }
        let deleted = 0;
        for (const agentId of agentIds) {
          const res = await api('/api/grok-bot/delete-group', { agentId });
          if (res && res.ok === false) {
            showToast('删除会话失败：' + (res.error || '未知原因'));
            return;
          }
          deleted += (res && res.deleted) || 0;
          if (frame && Array.isArray(frame.sessions)) {
            frame.sessions = frame.sessions.filter((s) => lingerMobileSessionBotAgentId(s) !== agentId);
          }
        }
        if (unboundIds.length) {
          const res = await api('/api/sessions/delete', { sessionIds: unboundIds });
          if (!res.ok) {
            showToast('删除失败：' + (res.error || '未知原因'));
            return;
          }
          deleted += res.deleted || unboundIds.length;
          if (frame && Array.isArray(frame.sessions)) {
            const drop = new Set(unboundIds);
            frame.sessions = frame.sessions.filter((s) => !drop.has(s.id));
          }
        }
        selectedIds.clear();
        deletePending = false;
        if (selecting) exitSelectMode();
        else renderList();
        showSuccess(label
          ? '已删除「' + label + '」，桌面回收站可恢复'
          : '已删除 ' + (deleted || ids.length) + ' 个会话，桌面回收站可恢复');
        return;
      }
      const payload = { sessionIds: ids };
      const res = await api('/api/sessions/delete', payload);
      if (Array.isArray(res.deletedIds) || res.blocked?.length) {
        await submitListRemoval('/api/sessions/delete', payload, ids.length, label, res);
        return;
      }
      if (!res.ok) {
        showToast('删除失败：' + (res.error || '未知原因'));
        return;
      }
      // 乐观移除：服务端推帧要几十毫秒，先把本地列表里这几条抹掉，免得闪一下。
      if (frame && Array.isArray(frame.sessions)) {
        frame.sessions = frame.sessions.filter((s) => !ids.includes(s.id));
      }
      for (const id of ids) {
        selectedIds.delete(id);
      }
      // 台账里那几条随之无主，剪掉（未读是现算的，删掉的会话不在状态表里，本来就不会亮）。
      persistSeenTurns();
      if (ids.includes(rowSwipeOpenId)) rowSwipeOpenId = null;
      renderBadge();
      deletePending = false;
      if (selecting) exitSelectMode();
      else renderList();
      showSuccess(label
        ? '已删除「' + label + '」，桌面回收站可恢复'
        : '已删除 ' + res.deleted + ' 个会话，桌面回收站可恢复');
    } catch (e) {
      if (!String(e).includes('auth')) showToast('删除失败：' + (e.serverResponse ? e.message : '连不上桌面端'));
    } finally {
      deletePending = false;
      resetDeleteButton();
    }
  }

  function openRemovalBlock(block) {
    if (block.kind === 'workflow' || block.kind === 'review') openWorkflowRun(block.executionId);
    else if (block.kind === 'schedule') sessionListUi.openSchedule(block, dialog => showListSheet(dialog, $('list-tools-trigger')));
    else openLinkedSession(block.sessionId, block.kind === 'automation');
  }

  async function openWorkflowRun(id, fromConversation = false) {
    const request = ++workflowOpenRequest;
    const current = () => request === workflowOpenRequest && !context.life.signal.aborted
      && !context.stopped && !context.frozen && !view
      && (fromConversation ? workflowView === id : !workflowView);
    try {
      const workflows = await lingerMobileLoadWorkflows();
      if (current()) await workflows.openRun(id, { fromConversation });
    } catch {
      if (current()) showToast('加载工作流失败，请重试', 'error');
    }
  }

  async function submitListRemoval(path, payload, count, label, response) {
    let result = response ?? await api(path, payload);
    if (result.blocked?.length) {
      const protectedIds = new Set(result.blocked.map(block => block.sessionId));
      if (!await sessionListUi.reviewDeletion(result.blocked, Math.max(0, count - protectedIds.size), openRemovalBlock)) return;
      const sessionIds = payload.sessionIds?.filter(id => !protectedIds.has(id));
      result = await api(path, { ...payload, ...(sessionIds ? { sessionIds } : {}), skipProtected: true });
    }
    if (result.ok === false) throw Error(result.error || '删除失败');
    const deleted = new Set(result.deletedIds || []);
    if (!deleted.size) {
      showToast(result.blocked?.length ? '会话仍被占用，请先处理关联任务' : '没有可移入回收站的会话，请刷新列表后重试');
      return;
    }
    if (frame && Array.isArray(frame.sessions)) frame.sessions = frame.sessions.filter(s => !deleted.has(s.id));
    deleted.forEach(id => selectedIds.delete(id));
    if (deleted.has(rowSwipeOpenId)) rowSwipeOpenId = null;
    persistSeenTurns();
    renderBadge();
    if (selecting && !selectedIds.size) exitSelectMode();
    else renderList({ preserveScroll: true });
    if (result.cleanupWarning) showToast(result.cleanupWarning);
    else if (count > deleted.size) showSuccess(`已移入回收站 ${deleted.size} 个，${count - deleted.size} 个未移动`);
    else showSuccess(label ? '已将「' + label + '」移入回收站' : '已将 ' + deleted.size + ' 个会话移入回收站');
  }

  function sessionItem(s, status, unreadSet, popSet, filter) {
    const repair = sessionListUi?.repairStatus(s, lingerMobileSessionStatusKind(status, s));
    const state = repair?.kind || status?.status || '';
    const grokbot = lingerMobileSessionIsGrokBot(s);
    const idleOnline = !repair && lingerMobileStatusIsGrokBotIdleOnline(status, s.id);
    const waiting = state === 'waitingUser' && !idleOnline;
    const replying = state === 'replying';
    // 未读 = 在等你回复 ∧ 你还没进去看过这一轮（`lingerMobileUnreadSessions`）。
    // 顶栏那个 chip 只说「有 N 条」，说不出是哪几条；这里把它摊到行上。
    // 集合由 renderList 整张算一次传进来：每行各算一遍是 O(n²)。
    const unread = !!unreadSet && unreadSet.has(s.id);
    const item = document.createElement('div');
    item.className = 'session-item' + (waiting ? ' is-waiting' : '') + (replying ? ' is-replying' : '')
      + (!waiting && !replying && !grokbot ? ' is-offline' : '')
      + (unread ? ' is-unread' : '')
      + (selecting && selectedIds.has(s.id) ? ' selected' : '');
    item.dataset.sessionId = s.id;
    const title = s.title || s.id;
    const stateLabel = repair?.label || (idleOnline ? '在线' : status?.label || (waiting ? '等待回复' : replying ? '回复中' : '离线'));
    const repeatsFilterLabel = state === filter
      && lingerMobileStatusFilterOptions.some(option => option.value === state && option.label === stateLabel);
    item.tabIndex = 0;
    item.setAttribute('role', 'button');
    item.setAttribute('aria-label', [title, unread ? '未读' : '', stateLabel, s.sessionAutonomyTodo].filter(Boolean).join('，'));
    if (selecting) item.setAttribute('aria-pressed', String(selectedIds.has(s.id)));
    if (selecting) {
      const check = document.createElement('span');
      check.className = 'session-check';
      item.appendChild(check);
    }
    const main = document.createElement('div');
    main.className = 'session-main';
    const row = document.createElement('div');
    row.className = 'session-row';
    if (s.pinned) {
      const pin = document.createElement('span');
      pin.className = 'pin-flag';
      pin.textContent = '★';
      row.appendChild(pin);
    }
    const titleEl = document.createElement('div');
    titleEl.className = 'session-title';
    titleEl.textContent = title;
    const timeEl = document.createElement('div');
    timeEl.className = 'session-time';
    timeEl.textContent = fmtTime(s.lastTs);
    // Unread belongs to the title; runtime state belongs to the secondary line.
    // Only newly unread turns animate, so unchanged SSE frames never replay it.
    if (unread) {
      const dot = document.createElement('span');
      dot.className = 'unread-dot' + (popSet && popSet.has(s.id) ? ' pop' : '');
      dot.setAttribute('aria-label', '未读');
      row.appendChild(dot);
    }
    row.append(titleEl, timeEl);
    const preview = document.createElement('div');
    preview.className = 'session-preview';
    if (s.sessionAutonomyTodo) {
      const todo = document.createElement('span');
      todo.className = 'lsa-todo';
      todo.textContent = s.sessionAutonomyTodo;
      preview.append(todo);
    }
    if (waiting || idleOnline) {
      const flag = document.createElement('span');
      flag.className = 'wait-flag';
      flag.textContent = String(stateLabel);
      flag.hidden = repeatsFilterLabel;
      preview.appendChild(flag);
    }
    // Auto-reply/queue counts are per-session facts, even in a filtered view.
    const busyBits = busyRowMarks(s.id);
    if (busyBits) {
      const badge = document.createElement('span');
      badge.className = 'busy-count';
      badge.textContent = busyBits;
      preview.appendChild(badge);
    }
    if (replying) {
      const flag = document.createElement('span');
      flag.className = 'busy-flag';
      const dot = document.createElement('span');
      dot.className = 'status-dot replying';
      const since = repair ? '' : fmtSince(status.since);
      const label = [repeatsFilterLabel ? '' : stateLabel, since].filter(Boolean).join(' · ');
      flag.append(dot, label);
      preview.appendChild(flag);
    }
    const queued = frame && frame.outboxCounts && frame.outboxCounts[s.id];
    if (queued) {
      const q = document.createElement('span');
      q.className = 'queue-flag';
      q.textContent = '排队 ' + queued;
      preview.appendChild(q);
    }
    const txt = document.createElement('span');
    txt.className = 'txt';
    txt.textContent = lingerMobilePreviewText(s.lastPreview) || '（还没有消息）';
    preview.appendChild(txt);
    main.append(row, preview);
    item.appendChild(main);
    item.addEventListener('click', () => onSessionTap(s.id, title));
    item.addEventListener('keydown', event => {
      if (event.key !== 'Enter' && event.key !== ' ') return;
      event.preventDefault();
      onSessionTap(s.id, title);
    });
    return item;
  }

  let composeLaunching = false;
  let groupAddBusyKey = '';
  const GROUP_ADD_BUSY_MS = 120;

  function paintComposeLaunch(button) {
    button.disabled = true;
    button.classList.add('is-busy');
    button.setAttribute('aria-busy', 'true');
    button.replaceChildren();
    const spin = document.createElement('span');
    spin.className = 'group-add-spin';
    spin.setAttribute('aria-hidden', 'true');
    button.appendChild(spin);
  }

  function clearComposeLaunch() {
    composeLaunching = false;
    groupAddBusyKey = '';
    document.querySelectorAll('.group-add, #compose-btn').forEach((button) => {
      button.disabled = false;
      button.classList.remove('is-busy');
      button.removeAttribute('aria-busy');
      if (!button.textContent) button.textContent = '＋';
    });
  }

  function launchCompose(button, groupKey, assign) {
    if (composeLaunching || composeBusy) return;
    composeLaunching = true;
    groupAddBusyKey = groupKey || '';
    paintComposeLaunch(button);
    const started = Date.now();
    const finish = () => {
      const remain = GROUP_ADD_BUSY_MS - (Date.now() - started);
      if (remain > 0) setTimeout(clearComposeLaunch, remain);
      else clearComposeLaunch();
    };
    try {
      assign();
    } catch (err) {
      finish();
      throw err;
    }
    Promise.resolve(openComposeSheet(button, groupKey)).then(finish, finish);
  }

  function groupHead(group, swatch, memberIds, filter) {
    const head = document.createElement('div');
    head.className = 'group-head'
      + (group.collapsed ? ' collapsed' : '')
      + (group.waiting ? ' waiting' : '')
      + (group.key === LINGER_UNGROUPED_KEY ? ' untagged' : '')
      + (group.botAgent ? ' bot-agent' : '');
    head.dataset.groupKey = group.key;
    head.title = group.botAgent
      ? (group.agentId
        ? ('Bot Agent · ' + group.name + ' · 点 + 在此 Agent 下新建会话')
        : (group.name || '未绑定 Agent'))
      : (group.path || '这些会话还没记下所属项目');
    const ids = Array.isArray(memberIds) ? memberIds : [];
    let pick = null;
    if (selecting && group.head && ids.length) {
      const allOn = ids.every((id) => selectedIds.has(id));
      const someOn = !allOn && ids.some((id) => selectedIds.has(id));
      pick = document.createElement('button');
      pick.type = 'button';
      pick.className = 'group-check' + (allOn ? ' is-on' : someOn ? ' is-some' : '');
      pick.setAttribute('aria-pressed', allOn ? 'true' : someOn ? 'mixed' : 'false');
      const pickName = group.name || '未归类';
      pick.setAttribute('aria-label', (allOn ? '取消选择「' : '选择「') + pickName + '」下的全部会话');
      pick.addEventListener('click', (ev) => {
        ev.stopPropagation();
        ev.preventDefault();
        const next = lingerMobileToggleGroupMembers(ids, selectedIds);
        selectedIds.clear();
        for (const id of next) selectedIds.add(id);
        resetDeleteButton();
        resetSelectStopButton();
        renderList();
      });
    }
    // 色标：项目名之外再给一层可扫视的区分，误点进别的项目的会话就是这条要防的。
    const swatchEl = document.createElement('span');
    swatchEl.className = 'group-swatch swatch-' + (swatch === undefined ? 'none' : swatch);
    swatchEl.setAttribute('aria-hidden', 'true');
    const name = document.createElement('span');
    name.className = 'group-name';
    name.textContent = group.name;
    const entryCount = group.entryCount ?? group.count;
    const count = document.createElement('span');
    count.className = 'group-count';
    count.textContent = String(entryCount);
    // Keep selection and creation outside the disclosure button. Native button
    // activation gives every group Enter/Space and an exposed expanded state.
    const toggle = document.createElement('button');
    toggle.type = 'button';
    toggle.className = 'group-toggle';
    toggle.setAttribute('aria-expanded', String(!group.collapsed));
    toggle.setAttribute('aria-label', (group.collapsed ? '展开「' : '折叠「')
      + (group.name || '未归类') + '」分组，' + entryCount + ' 项');
    const identity = document.createElement('span');
    identity.className = 'group-identity';
    identity.insertAdjacentHTML('afterbegin',
      '<svg class="group-chevron" viewBox="0 0 16 16" width="12" height="12" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true" focusable="false">'
      + '<path d="m4 6 4 4 4-4" stroke-linecap="round" stroke-linejoin="round"/></svg>');
    identity.append(swatchEl, name, count);
    toggle.append(identity);
    toggle.addEventListener('click', (ev) => {
      ev.stopPropagation();
      toggleGroup(group.key);
    });
    if (pick) head.append(pick);
    head.append(toggle);
    if (group.waiting) {
      const wait = document.createElement('span');
      wait.className = 'group-wait';
      wait.textContent = group.waiting + ' 等待中';
      wait.hidden = filter === 'waitingUser';
      toggle.appendChild(wait);
      if (!wait.hidden) toggle.setAttribute('aria-label', toggle.getAttribute('aria-label') + '，' + wait.textContent);
    } else if (group.replying) {
      const busy = document.createElement('span');
      busy.className = 'group-busy';
      busy.textContent = group.replying + ' 回复中';
      busy.hidden = filter === 'replying';
      toggle.appendChild(busy);
      if (!busy.hidden) toggle.setAttribute('aria-label', toggle.getAttribute('aria-label') + '，' + busy.textContent);
    }
    if (group.botAgent && group.agentId && !selecting) {
      const add = document.createElement('button');
      add.type = 'button';
      add.className = 'group-add';
      add.setAttribute('aria-label', groupAddBusyKey === group.key ? '正在创建会话' : '在此 Agent 下新建会话');
      if (composeLaunching && groupAddBusyKey === group.key) paintComposeLaunch(add);
      else add.textContent = '＋';
      if (composeLaunching && groupAddBusyKey !== group.key) add.disabled = true;
      add.addEventListener('click', (ev) => {
        ev.stopPropagation();
        launchCompose(add, group.key, () => {
          pendingComposeAgentId = group.agentId;
        });
      });
      head.appendChild(add);
    }
    if (clientEngine !== 'grok-bot' && group.path && !selecting) {
      const add = document.createElement('button');
      add.type = 'button';
      add.className = 'group-add';
      add.setAttribute('aria-label', groupAddBusyKey === group.key ? '正在创建会话' : '在「' + group.name + '」新建会话');
      if (composeLaunching && groupAddBusyKey === group.key) paintComposeLaunch(add);
      else add.textContent = '＋';
      if (composeLaunching && groupAddBusyKey !== group.key) add.disabled = true;
      add.addEventListener('click', (ev) => {
        ev.stopPropagation();
        launchCompose(add, group.key, () => {
          if (['grok', 'chatgpt', 'claude', 'kiro', 'kiro-ide', 'antigravity'].includes(lingerMobileEngineForCreation(clientEngine))) pendingComposeGrokCwd = group.path;
          else pendingComposeCursorWorkspace = group.path;
        });
      });
      head.appendChild(add);
    }
    // 组头删除：Bot 仍按 Agent 软删；项目分组删这一组里当前列出的会话。
    const showBotDel = group.botAgent && group.head && group.count > 0 && !selecting
        && (group.agentId || group.key === 'agent:__unbound__');
    const showProjectDel = !showBotDel && !selecting && group.head && !group.botAgent
        && (group.count > 0 || (group.path && group.key !== LINGER_UNGROUPED_KEY));
    // 组头仍是列表的直接子节点，保留吸顶和相邻组间距；只平移内部内容。
    const content = document.createElement('div');
    content.className = 'group-head-content';
    content.append(...head.childNodes);
    head.appendChild(content);
    if (showBotDel || showProjectDel) {
      const del = document.createElement('button');
      del.type = 'button';
      del.className = 'group-del';
      const label = showBotDel
        ? ('删除会话「' + (group.name || '') + '」')
        : ('删除分组「' + (group.name || '') + '」');
      del.title = label;
      del.setAttribute('aria-label', label);
      del.textContent = '删除';
      del.addEventListener('click', (ev) => {
        ev.stopPropagation();
        if (showBotDel) deleteGrokBotGroup(group);
        else deleteProjectGroup(group);
      });
      head.appendChild(del);
      const swipeId = 'group:' + clientEngine + '|' + group.key;
      head.classList.toggle('open', rowSwipeOpenId === swipeId);
      head.tabIndex = -1;
      head.setAttribute('aria-label', group.name + '，' + entryCount + ' 项，左滑删除');
      head.addEventListener('keydown', (ev) => {
        if (ev.target !== head && ev.target !== toggle && ev.target !== del) return;
        if (ev.key === 'ArrowLeft' || ev.key === 'Delete') {
          if (ev.target === del) return;
          ev.preventDefault();
          setRowSwipeOpen(swipeId);
          del.focus();
        } else if (ev.key === 'Escape') {
          ev.preventDefault();
          setRowSwipeOpen(null);
          toggle.focus({ preventScroll: true });
        } else if (ev.target === head && (ev.key === 'Enter' || ev.key === ' ')) {
          ev.preventDefault();
          toggle.click();
        }
      });
      attachRowSwipe(head, swipeId, 80);
    }
    head.addEventListener('click', () => toggleGroup(group.key));
    return head;
  }

  function workflowListNode(row, query) {
    const button = document.createElement('button');
    button.type = 'button';
    button.className = 'sl-run';
    button.dataset.workflowRun = row.workflowRun.id;
    button.dataset.status = row.workflowPhase.statusTone;
    button.toggleAttribute('data-unread', row.workflowUnread);
    const append = (className, text) => {
      if (!text) return;
      const span = document.createElement('span');
      span.className = className;
      span.textContent = text;
      button.append(span);
    };
    append('sl-run-title', row.title);
    append('sl-run-detail', row.workflowPhase.text);
    const step = sessionListUi.workflowSearchMatch(row.workflowRun, query)?.step;
    append('sl-run-match', step && '匹配步骤 ' + step);
    append('sl-run-date', row.workflowDate);
    button.onclick = () => openWorkflowConversation(row.workflowRun.id);
    return button;
  }

  function buildSessionListNodes({ groups, sessions, statuses, searching, filter, unreadSet, popSet, query }) {
    const swatches = lingerMobileAssignSwatches(groups.map(group => group.key));
    const stoppable = new Set(allBusyIds());
    // 选择模式才算成员 id。折叠组的 sessions 是空的，forceExpand 才能勾到藏起来的那些。
    let memberMap = null;
    if (selecting && !searching && clientEngine !== 'grok-bot') {
      const expanded = lingerMobileBuildGroups(sessions, statuses, [], false, { forceExpand: true });
      memberMap = new Map(expanded.map(group => [group.key, group.sessions.map(session => session.id)]));
    }
    const inbox = decisionInboxData();
    const decisionMembers = new Map(buildSidebarGroups(sessions, statuses, searching, { forceExpand: true })
      .map(group => [group.key, new Set(group.sessions.map(session => session.id))]));
    const openInboxes = new Map([...$('session-list').querySelectorAll('.linger-project-decisions')]
      .map(box => [box.dataset.decisionGroupKey, box.open]));
    const nodes = [];
    for (const group of groups) {
      const members = decisionMembers.get(group.key);
      if (members) {
        const entries = inbox.entries.filter(entry => members.has(entry.session.id));
        const upgrades = inbox.upgrades.filter(session => members.has(session.id));
        if (entries.length || upgrades.length) {
          const box = createDecisionInbox(entries, upgrades);
          box.classList.add('linger-project-decisions');
          box.dataset.decisionGroupKey = group.key;
          box.open = openInboxes.get(group.key) || false;
          nodes.push(box);
        }
      }
      if (group.head) nodes.push(groupHead(group, swatches.get(group.key), memberMap?.get(group.key), filter));
      for (const [index, session] of group.sessions.entries()) {
        if (session.workflowRun) {
          nodes.push(workflowListNode(session, query));
          continue;
        }
        const row = sessionRow(session, statuses[session.id], unreadSet, popSet, filter, stoppable.has(session.id));
        row.dataset.groupKey = group.key;
        row.dataset.groupRowIndex = index;
        row.dataset.groupRowCount = group.sessions.length;
        nodes.push(row);
      }
    }
    return nodes;
  }

  /** Auto-select an active engine only on the initial, unfiltered list.
   * Explicit status selection must remain reachable even with zero sessions. */
  function preferBusyEngineFromFrame() {
    if (!frame || workflowView) return false;
    if (Date.now() - engineUserSelectedAt < 45000) return false;
    if (sessionType() !== 'all' || statusFilter !== 'all' || statusFilterUserSelected) return false;
    const statuses = (frame.waitSnapshot && frame.waitSnapshot.sessionRuntimeStatuses) || {};
    const sessions = [...ordinaryChats(frame.sessions || []), ...workflowRows(new Set())];
    const counts = lingerMobileEngineBusyCounts(sessions, statuses);
    if ((counts[clientEngine] || 0) > 0) return false;
    const allowed = lingerMobileEngineOptions().map((opt) => opt.value);
    for (const eng of ['grok-bot', 'grok', 'antigravity', 'chatgpt', 'claude', 'kiro', 'cursor']) {
      if (allowed.indexOf(eng) < 0) continue;
      if ((counts[eng] || 0) > 0) {
        // Avoid setClientEngine recursion into renderList; assign + persist.
        // Do NOT bump engineUserSelectedAt — this is not a user gesture.
        clientEngine = eng;
        try { localStorage.setItem(LINGER_MOBILE_ENGINE_KEY, eng); } catch (e) { /* private */ }
        return true;
      }
    }
    return false;
  }

  // Connection copy can settle briefly; real data and completed actions never
  // wait for a cosmetic spinner to finish.
  const CONNECTION_NOTICE_MIN_MS = 160;

  function listSkeletonNode() {
    const wrap = document.createElement('div');
    wrap.className = 'skel-list';
    wrap.setAttribute('role', 'status');
    const note = document.createElement('span');
    note.className = 'sr-only';
    note.textContent = '正在加载会话';
    wrap.appendChild(note);
    const motion = document.createElement('div');
    motion.className = 'motion-loader';
    motion.setAttribute('aria-hidden', 'true');
    const motionSpin = document.createElement('span');
    motionSpin.className = 'spinner';
    const motionLabel = document.createElement('span');
    motionLabel.textContent = '\u6b63\u5728\u52a0\u8f7d';
    motion.append(motionSpin, motionLabel);
    wrap.appendChild(motion);
    ['72%', '54%', '80%', '46%', '66%', '58%'].forEach((width) => {
      const row = document.createElement('div');
      row.className = 'skel-row';
      row.setAttribute('aria-hidden', 'true');
      const title = document.createElement('span');
      title.className = 'skel-bar skel';
      title.style.width = width;
      const preview = document.createElement('span');
      preview.className = 'skel-bar sm skel';
      row.append(title, preview);
      wrap.appendChild(row);
    });
    return wrap;
  }

  function ensureListSkeleton(listEl) {
    if (!listEl) return;
    listEl.setAttribute('aria-busy', 'true');
    if (!listEl.querySelector('.skel-list')) listEl.replaceChildren(listSkeletonNode());
  }

  let listNavigationContext = '';
  let listNavigationVersion = 0;
  // SSE and the initial state read can arrive between locating a row and
  // tapping it. Keep equivalent session controls connected, including their
  // focus and swipe handlers. Group actions capture the current membership
  // and must be refreshed even when their labels happen to be identical.
  function updateSessionRows(list, nodes) {
    const byId = new Map(nodes.filter(node => node.classList.contains('swipe-wrap'))
      .map(row => [row.dataset.sessionId, row]));
    const retained = new Map();
    for (const current of [...list.children]) {
      const replacement = byId.get(current.dataset.sessionId);
      if (replacement?.isEqualNode(current)) retained.set(replacement, current);
      else current.remove();
    }
    let cursor = list.firstElementChild;
    for (const fresh of nodes) {
      const node = retained.get(fresh) || fresh;
      if (cursor === node) cursor = cursor.nextElementSibling;
      else list.insertBefore(node, cursor);
    }
  }

  function renderList(opts) {
    if (statusListMotion) {
      const context = statusListMotionContext();
      if (statusListMotion.context !== context && pendingStatusListTap !== context) clearStatusListMotion();
    }
    if (opts?.groupMotion || opts?.groupRevealKey || opts?.revealLatest || opts?.revealSessionId) {
      pendingListGroupMotion = { ...opts, groupMotionContext: { clientEngine, searchQuery, statusFilter } };
    }
    // 手指还按在行或组头 + 上：这一帧先欠着，点击/滑动结束再补画。不能只等 moved——起手 8px 内
    // 一帧 replaceChildren 就会把 wrap 换掉，pointer capture 和跟手都断。
    if (rowSwipeDrag || rowSwipeSettle || statusSwipe || listButtonPress) {
      listRenderDeferred = true;
      return;
    }
    if (pendingListGroupMotion) {
      opts = pendingListGroupMotion;
      pendingListGroupMotion = null;
    }
    const listEl = $('session-list');
    if (!frame) {
      ensureListSkeleton(listEl);
      const empty = $('list-empty');
      if (empty) empty.hidden = true;
      return;
    }
    const engineSwitched = preferBusyEngineFromFrame();
    if (engineSwitched) renderBridgeChip();
    const rawAll = (frame && frame.sessions) || [];
    const statuses = (frame && frame.waitSnapshot && frame.waitSnapshot.sessionRuntimeStatuses) || {};
    const motionContext = opts?.groupMotionContext;
    if (motionContext && (motionContext.clientEngine !== clientEngine || motionContext.searchQuery !== searchQuery
      || motionContext.statusFilter !== statusFilter)) opts = { preserveScroll: true };
    const searching = searchQuery.trim() !== '';
    const unreadSet = new Set(unreadIds());
    const all = listSessions(rawAll, unreadSet);
    const filterCounts = lingerMobileStatusFilterCounts(all, statuses, unreadSet);
    const typeTrigger = $('session-type-trigger');
    const type = sessionType();
    if (typeTrigger) {
      typeTrigger.hidden = !sessionListUi || !Array.isArray(frame.sessionWorkflowRuns);
      typeTrigger.toggleAttribute('data-active', type !== 'all');
      typeTrigger.setAttribute('aria-label', '会话类型：' + (sessionListUi?.labels[type] || '全部类型'));
    }
    const lifecycleArchive = hasLifecycleArchive();
    const trash = hasTrash();
    $('session-archive-button').hidden = selecting || (!lifecycleArchive && !trash);
    $('session-archive-menu-label').textContent = lifecycleArchive
      ? (trash ? '归档与回收站' : '已归档和不可用') : '回收站';
    $('automation-history-button').hidden = selecting || !sessionListUi || !trash;
    renderLifecycleArchive();
    // 未读是临时入口；其余状态即使归零也保留用户选择。
    if (statusFilter === 'unread' && !filterCounts.unread) {
      statusFilter = 'all';
      statusFilterUserSelected = true;
      clearStatusListMotion();
      try { localStorage.setItem(LINGER_STATUS_FILTER_STORAGE_KEY, 'all'); } catch (e) { /* private */ }
    }
    // A row gesture can defer the DOM update. Start the tap transition once
    // the old list is about to be replaced by the actual destination.
    let statusDirection = 0;
    if (pendingStatusListTap) {
      const previous = $('list-screen').dataset.statusFilter;
      if (previous && pendingStatusListTap === statusListMotionContext()) {
        const options = lingerMobileStatusFilterOptionsFor(clientEngine);
        const indexOf = value => options.findIndex(option => option.value === value);
        statusDirection = Math.sign(indexOf(statusFilter) - indexOf(previous));
      }
      pendingStatusListTap = '';
    }
    const outgoing = statusDirection ? captureStatusList(statusDirection) : null;
    if (statusDirection) window.lingerInteractions?.mobileGroupFinish?.(listEl);
    const sessions = lingerMobileFilterSessions(all, statuses, searchQuery, statusFilter, unreadSet);
    renderStatusFilter(filterCounts);
    renderEngineFilter();

    // 滑开的那行 / 勾着的会话若已不在库里（桌面那边删了），状态跟着丢。
    if (selecting) {
      for (const id of [...selectedIds]) {
        if (!rawAll.some((s) => s.id === id)) selectedIds.delete(id);
      }
    }
    $('select-btn').hidden = selecting || !typeSessions(rawAll).length;

    const groups = sidebarGroupsFor(sessions, statuses, searching, rawAll);
    const empty = $('list-empty');
    empty.hidden = sessionListHasContent(sessions, groups);
    if (!empty.hidden) paintEmptySessionList(empty, searching, statusFilter, all.length > 0);
    const navigationContext = JSON.stringify([clientEngine, statusFilter, type]);
    const revealLatest = !opts?.revealSessionId && (!!opts?.revealLatest || (listNavigationContext !== '' && listNavigationContext !== navigationContext));
    listNavigationContext = navigationContext;
    const canToggleGroups = !searching && groups.filter(group => group.head).length > 1;
    $('groups-toggle').hidden = !canToggleGroups;
    if (canToggleGroups) {
      const expand = lingerMobileAllHeadedGroupsCollapsed(groups);
      $('groups-toggle-label').textContent = expand ? '全部展开分组' : '全部折叠分组';
      $('groups-toggle-plus').toggleAttribute('hidden', !expand);
    }
    // 这一帧刚变成未读的才弹（见 poppedUnread 的注释）。
    const popSet = new Set([...unreadSet].filter((id) => !poppedUnread.has(id)));
    const nodes = buildSessionListNodes({ groups, sessions, statuses, searching, filter: statusFilter, unreadSet, popSet,
      query: searchQuery });
    if (rowSwipeOpenId && !nodes.some((node) => node.dataset.swipeId === rowSwipeOpenId)) rowSwipeOpenId = null;
    // 骨架屏的位置和尺寸不能作为真实列表的滚动锚点。
    const listKeep = listEl.hasAttribute('aria-busy') ? 0 : listEl.scrollTop;
    // 展开分组时保留原位置，再由 revealGroup 露出组头和最新会话。
    // 不能沿用实时刷新时的贴底规则，否则折叠列表原本靠底会直接跳到组内最早会话。
    const moving = window.lingerInteractions?.mobileGroupActive?.(listEl);
    const listNearBottom = listKeep > 0 && !revealLatest && !opts?.preserveScroll && !moving
      && listEl.scrollHeight - listKeep - listEl.clientHeight < 48;
    const motionNodes = opts?.groupMotion
      ? window.lingerInteractions.mobileGroupPrepare(opts.groupMotion, nodes)
      : window.lingerInteractions?.mobileGroupReconcile?.(listEl, nodes) || nodes;
    const focusedControl = listEl.contains(document.activeElement) ? document.activeElement : null;
    const focusedRow = focusedControl?.closest('.swipe-wrap');
    const focusedSession = (focusedRow || focusedControl?.closest('.session-item'))?.dataset.sessionId;
    const focusedRowAction = focusedRow && ['swipe-stop', 'swipe-delete', 'sl-phone-badge']
      .find(name => focusedControl.classList.contains(name));
    const focusedGroup = focusedControl?.closest('.group-head')?.dataset.groupKey;
    const focusedRun = focusedControl?.closest('[data-workflow-run]')?.dataset.workflowRun;
    const focusedGroupControl = focusedGroup && ['group-toggle', 'group-check', 'group-add', 'group-del']
      .find(name => focusedControl.classList.contains(name));
    if (moving || opts?.groupMotion || statusDirection || !listEl.childElementCount) {
      listEl.replaceChildren(...motionNodes);
    } else {
      updateSessionRows(listEl, motionNodes);
    }
    if (focusedSession && !$('list-screen').hidden) {
      const id = CSS.escape(focusedSession);
      const row = listEl.querySelector('.swipe-wrap[data-session-id="' + id + '"]:not([data-group-leaving="true"])');
      const action = focusedRowAction && row?.querySelector('button.' + focusedRowAction + ':enabled');
      (action || listEl.querySelector('.session-item[data-session-id="' + id + '"]'))?.focus({ preventScroll: true });
    } else if (focusedRun && !$('list-screen').hidden) {
      listEl.querySelector('[data-workflow-run="' + CSS.escape(focusedRun) + '"]')?.focus({ preventScroll: true });
    } else if (focusedGroupControl && !$('list-screen').hidden) {
      listEl.querySelector('.group-head[data-group-key="' + CSS.escape(focusedGroup) + '"] .'
        + focusedGroupControl)?.focus({ preventScroll: true });
    }
    listEl.removeAttribute('aria-busy');
    const listTop = listNearBottom ? listEl.scrollHeight : listKeep;
    if (listEl.scrollTop !== listTop) listEl.scrollTop = listTop;
    poppedUnread = unreadSet;
    renderSelectBars();
    if (statusListMotion?.body && statusListMotion.body !== statusListBody()) clearStatusListMotion();
    playStatusList(outgoing, statusDirection);
    // Play only after the actual DOM commit. A touch/add-button lock may have
    // deferred that commit to a later task; starting on the old DOM loses it.
    if (opts?.groupMotion && window.lingerInteractions?.mobileGroupPlay) {
      window.lingerInteractions.mobileGroupPlay(opts.groupMotion, {
        reveal: opts.groupRevealKey ? () => revealGroup(opts.groupRevealKey) : null,
        finished: () => renderList({ preserveScroll: true }),
      });
    } else if (opts?.groupRevealKey) revealGroup(opts.groupRevealKey);
    if (opts?.revealSessionId) queueSessionListReveal(opts.revealSessionId);
    else if (revealLatest) {
      const version = ++listNavigationVersion;
      const cancel = () => { if (version === listNavigationVersion) listNavigationVersion++; };
      listEl.addEventListener('wheel', cancel, { once: true, passive: true });
      listEl.addEventListener('touchstart', cancel, { once: true, passive: true });
      const animations = listEl.getAnimations({ subtree: true }).filter(animation => animation.id.startsWith('linger-group-'));
      Promise.allSettled(animations.map(animation => animation.finished)).then(() => {
        listEl.removeEventListener('wheel', cancel);
        listEl.removeEventListener('touchstart', cancel);
        if (version === listNavigationVersion && listNavigationContext === navigationContext) revealLatestListSession(sessions, groups);
      });
    }
  }

  /** 正在看的会话此刻的运行态（waitingUser / replying / ''），来自帧里的全局状态表。 */
  function runtimeStatusOf(sessionId) {
    const table = frame && frame.waitSnapshot && frame.waitSnapshot.sessionRuntimeStatuses;
    return (table && sessionId && table[sessionId]) || null;
  }

  // ---- 聊天视图 -----------------------------------------------------------
  // 气泡 HTML 按消息缓存：每一帧都整屏重画（replaceChildren），而 markdown-it 过一条带 1MB base64
  // 图的消息要一两百毫秒——不缓存的话，一个有几张图的会话每来一帧手机就卡一下。
  // 消息一旦落盘不再改，按 id 记、body 变了才重算；容量封顶，切会话久了也不会越积越多。
  const bubbleHtmlCache = new Map();
  const BUBBLE_HTML_CACHE_MAX = 300;
  function bubbleHtml(m) {
    const isUser = m.role === 'user';
    const key = (isUser ? 'u:' : 'a:') + (m.id || '');
    const hit = m.id ? bubbleHtmlCache.get(key) : null;
    if (hit && hit.body === m.body && hit.imagePreviewCount === m.imagePreviewCount) return hit.html;
    // 与桌面同一分派：用户消息按原文 + chip，助手消息走 markdown。
    const html = isUser ? lingerMobileRenderUserBody(m.body, m.imagePreviewCount) : lingerMobileRenderMarkdown(m.body);
    if (m.id) {
      if (bubbleHtmlCache.size >= BUBBLE_HTML_CACHE_MAX) {
        bubbleHtmlCache.delete(bubbleHtmlCache.keys().next().value);
      }
      bubbleHtmlCache.set(key, { body: m.body, imagePreviewCount: m.imagePreviewCount, html });
    }
    return html;
  }

  function sessionForView() {
    const provider = lifecycleSession();
    if (provider?.chatgptLifecycle?.state === 'deleted') return { ...provider, messages: [] };
    if (lingerMobileHasTranscript(frame, view)) return frame.activeSession;
    if (!view) return null;
    let meta = frame?.sessions?.find(s => s.id === view);
    const tail = meta?.lastMessage;
    // The list can acknowledge the first send before it delivers the image
    // bytes. Use its message ID and keep the attachment already on the phone.
    if (meta?.messageCount === 1 && tail?.role === 'user' && tail.body) {
      const preview = lingerMobileNormalizeBody(tail.body).trim();
      const first = preview && pendingSends.find(item => item.sessionId === view && item.firstPreview?.startsWith(preview));
      if (first) meta = { ...meta, lastMessage: { ...tail, body: first.text, imagePreviewCount: 0 } };
    }
    const partial = frame?.activeSession?.id === view ? frame.activeSession : null;
    const session = lingerMobileSessionWithLatest(sessionPreviews.get(view) || sessionCache.get(view) || partial || createdChat, meta);
    // List-only updates may omit their tail. Keep already visible content while
    // loading the full transcript, without counting a preview as complete data.
    if (session) {
      sessionPreviews.delete(view); sessionPreviews.set(view, session);
      while (sessionPreviews.size > SESSION_CACHE_MAX) sessionPreviews.delete(sessionPreviews.keys().next().value);
    }
    return session;
  }
  window.lingerAutonomousContext = () => ({ sessionId: view || '', workspace: sessionForView()?.workspace || '', title:sessionForView()?.title||$('chat-title')?.textContent||'' });
  window.lingerAutonomousRequest = request => api('/api/dev-teams', { action: 'autonomous', request }, { background: request.action === 'getAutonomousGoals' });
  window.lingerSessionAutonomyRequest = request => api('/api/session-autonomy',request,{ background: request.action === 'status' });
  let automaticExecutionSession = '';
  window.lingerSessionAutonomyPhoneBinding = {scope:context.scope,signal:context.life.signal,storage:context.localStorage,
    onExecutionChange(sessionId, active) {
      const next = active && sessionId === view ? sessionId : '';
      if (next === automaticExecutionSession) return;
      automaticExecutionSession = next;
      if (view) renderWaitBar();
    },
    repairChatgptConnection, request:window.lingerSessionAutonomyRequest,context:window.lingerAutonomousContext,loadHistory:id=>id===view?requestViewFrame(id):undefined};
  window.lingerSessionAutonomy?.bindPhone(window.lingerSessionAutonomyPhoneBinding);
  // A chat can have a sheet and a nested picker. The DOM closes immediately
  // on an explicit dismissal, while history.go() settles on a later popstate.
  const chatPanels = [];
  let returningFromPanel = false;
  let afterPanelClose = null;
  function syncPanelHistory() {
    if (returningFromPanel || !view || history.state?.view !== view || context.life.signal.aborted) return;
    const depth = history.state.chatPanelDepth || 0;
    if (depth > chatPanels.length) {
      returningFromPanel = true;
      history.go(chatPanels.length - depth);
      return;
    }
    for (let i = depth; i < chatPanels.length; i++) {
      history.pushState({ ...history.state, chatPanelDepth: i + 1 }, '', location.href);
    }
  }
  function showChatPanel(id, dismiss) {
    if (chatPanels.some(panel => panel.id === id)) return;
    chatPanels.push({ id, dismiss });
    syncPanelHistory();
  }
  function hideChatPanel(id) {
    const index = chatPanels.findIndex(panel => panel.id === id);
    if (index < 0) return;
    chatPanels.splice(index);
    syncPanelHistory();
  }
  function closePanelsForNavigation(next) {
    if (!chatPanels.length && !returningFromPanel) return false;
    while (chatPanels.length) chatPanels.pop().dismiss();
    syncPanelHistory();
    if (returningFromPanel) afterPanelClose = next;
    else next();
    return true;
  }
  function handlePanelHistory(state) {
    const sameChat = view && state?.view === view;
    if (returningFromPanel) {
      returningFromPanel = false;
      if (sameChat) {
        // The user may have reopened a picker or closed its parent meanwhile.
        syncPanelHistory();
        if (!returningFromPanel) {
          const next = afterPanelClose;
          afterPanelClose = null;
          next?.();
        }
        return true;
      }
      afterPanelClose = null;
    }
    if (!chatPanels.length) return false;
    const depth = sameChat ? state.chatPanelDepth || 0 : 0;
    while (chatPanels.length > depth) chatPanels.pop().dismiss();
    return sameChat;
  }
  window.lingerSessionHandoffRequest = request => api('/api/session-handoff', request, { background: request.op === 'status' });
  window.lingerSessionHandoffPhoneBinding = {
    scope: context.scope,
    signal: context.life.signal,
    request: window.lingerSessionHandoffRequest,
    context: window.lingerAutonomousContext,
    showChatPanel,
    hideChatPanel,
    openTarget: (id, engine, title) => {
      const normalizedEngine = engine === 'kiro-ide' ? 'kiro' : engine;
      if (normalizedEngine) setClientEngine(normalizedEngine, { animateList: false });
      const exists = !!frame?.sessions?.some(s => s?.id === id);
      if (exists) openSession(id);
      else openSession(id, title || '', { id, title: title || '', engine: normalizedEngine || engine || '' });
    },
    toast: (msg, opts) => showToast(msg, opts),
    refreshState: () => (view ? requestViewFrame(view) : undefined),
  };
  window.lingerSessionHandoff?.bindPhone(window.lingerSessionHandoffPhoneBinding);
  context.paintAutomaticReply=paintBusySheet;
  context.automationMode=()=>{const row=frame?.sessions?.find(s=>s.id===view),mode=row?.sessionAutonomyMode;if(mode==='unattended')return 'goal';const auto=sessionBusy(view);return auto?.enabled&&(!auto.untilMs||auto.untilMs>Date.now())&&(!mode||mode==='auto_reply')?'reply':'off';};
  context.readAutomationReply=()=>({...sessionBusyView(),used:busyUsedCount(view),mode:context.automationMode(),status:busyWindowText(sessionBusy(view),Date.now()).status});
  context.applyAutomationReply=config=>chooseBusy(config.minutes,config);
  window.lingerInitChatActions?.(context);

  function rememberSession(session) {
    if (!session || !session.id) return;
    sessionPreviews.delete(session.id);
    sessionCache.delete(session.id);
    sessionCache.set(session.id, {
      id: session.id,
      title: session.title,
      workspace: session.workspace,
      projectWorkspace: session.projectWorkspace,
      workspaceSource: session.workspaceSource,
      gitBranch: session.gitBranch || '',
      historyRevision: session.historyRevision,
      messages: session.messages || [],
    });
    while (sessionCache.size > SESSION_CACHE_MAX) {
      sessionCache.delete(sessionCache.keys().next().value);
    }
  }

  let chatMotionUntil = 0;
  let chatMotionTimer = null;
  // The relay can wait 30s for desktop. Once headers arrive, bound inactivity
  // instead of total transfer time: pictured histories often take more than 8s.
  const CHAT_LOAD_REQUEST_MS = 35000;
  const CHAT_LOAD_IDLE_MS = 15000;
  const CHAT_LOAD_TOTAL_MS = 120000;
  function setChatLoading(on, cover, meta) {
    const el = $('chat-loading');
    const box = $('messages');
    if (box) box.setAttribute('aria-busy', on ? 'true' : 'false');
    if (!el) return;
    // An idle session already has a list excerpt. Keep it outside the transcript
    // so it cannot acknowledge a send, enter the cache, or be mistaken for a full reply.
    const preview = $('chat-loading-preview');
    if (preview) {
      const summary = on && cover && meta?.messageCount > 0 && meta.chatgptLifecycle?.state !== 'deleted'
        && (meta.lastRole === 'user' || meta.lastRole === 'assistant') ? lingerMobilePreviewText(meta.lastPreview) : '';
      preview.hidden = !summary;
      if (summary) preview.className = 'msg msg-' + meta.lastRole;
      if (preview.lastElementChild.textContent !== summary) preview.lastElementChild.textContent = summary;
      el.querySelector('.chat-load-skel').hidden = !!summary;
    }
    el.classList.toggle('is-cover', !!(on && cover));
    el.hidden = !on;
    // Session open uses only the in-thread feedback.
    // The fixed ring is for connect/send, and must not stack on top.
    if (flightWhy.open) flightOff('open');
  }
  function armChatMotion() {
    chatMotionUntil = 0;
    clearTimeout(chatMotionTimer);
    setChatLoading(true);
  }
  function cancelChatMotion() {
    chatMotionUntil = 0;
    clearTimeout(chatMotionTimer);
    chatMotionTimer = null;
    setChatLoading(false);
  }
  function noteChatMotionDone() {
    // Transcript is in hand, or the view came back empty / failed.
    // Hide immediately. A minimum hold left the loader up after messages painted.
    chatMotionUntil = 0;
    clearTimeout(chatMotionTimer);
    chatMotionTimer = null;
    setChatLoading(false);
  }

  function cancelChatPaint(keepSessionId) {
    chatPaint?.cancel?.();
    // The list hides the transcript but keeps its DOM. Reopening the same
    // session can keep the mounted rows. A pending callback owns the old object.
    chatPaint = chatPaint && chatPaint.sessionId === keepSessionId ? { ...chatPaint, cancel: null } : null;
  }

  // 切模式未完成（或刚成功、等心跳对齐）时，进会话的 includeFrame / 旧 SSE
  // 会带着拍下来的旧 live 整表替换，把乐观档拨回去，看起来像「点不动」。
  const pendingModes = Object.create(null);
  const PENDING_MODE_MS = 5000;

  function sendArmFor(sessionId) {
    if (!sendArm || sendArm.sessionId !== sessionId) return null;
    if (Date.now() - sendArm.at > 20000) {
      sendArm = null;
      return null;
    }
    return sendArm;
  }

  /** 这一帧是 agent 带着新的等待回来了，不是发送前还挂着的那一条。 */
  function optimisticWaitCameBack(sessionId, nextFrame) {
    const snap = nextFrame && nextFrame.waitSnapshot;
    const incoming = snap && snap.sessionRuntimeStatuses && snap.sessionRuntimeStatuses[sessionId];
    if (!(incoming && incoming.status === 'waitingUser')) return false;
    const arm = sendArmFor(sessionId);
    if (!arm) return true;
    const front = snap.activeSessionId === sessionId ? snap.front : lingerMobileListedFront(snap, sessionId);
    const forUs = !!(front && (!front.sessionId || front.sessionId === sessionId));
    const frontId = forUs ? String(front.requestId || '') : '';
    if (frontId && frontId === arm.frontId && !arm.sawClear) return false;
    return true;
  }

  function currentExecutionArchive() {
    const snapshot = mirrorArchiveSnapshot;
    const stale = snapshot?.sourceGeneration && mirrorMeta.sourceGeneration && snapshot.sourceGeneration !== mirrorMeta.sourceGeneration;
    return snapshot?.completeness?.canonical && !stale ? snapshot : null;
  }

  function mirrorPresentationSteps() {
    const snapshot = currentExecutionArchive();
    // The archive covers every question. Partition by the transcript before
    // presenting rows; native turn ids can span multiple Linger replies.
    const live = mirrorOrder.map(id => mirrorBodies.get(id)).filter(Boolean);
    return snapshot && !live.some(step => step.kind === 'user') ? snapshot.steps : live;
  }

  /** 有等待时立刻进入回复中。失败或其实进了队列时再撤掉。
   *  Grok 还没挂上等待时也先亮同一条回复中，连上之后不用换一套 loading。 */
  function armOutgoingReply(sessionId, previousUserKey) {
    const front = waitOf(sessionId) && waitOf(sessionId).front;
    const table = frame && frame.waitSnapshot && frame.waitSnapshot.sessionRuntimeStatuses;
    const prev = table && table[sessionId] && typeof table[sessionId] === 'object'
      ? Object.assign({}, table[sessionId])
      : null;
    const token = 'arm-' + Date.now().toString(36) + Math.random().toString(36).slice(2, 6);
    sendArm = {
      sessionId,
      at: Date.now(),
      token,
      frontId: front && front.requestId ? String(front.requestId) : '',
      previousUserKey,
      prevStatus: prev,
      sawClear: !front,
    };
    markSessionReplying(sessionId);
    return token;
  }

  function disarmOutgoingReply(sessionId, restore, token) {
    const arm = sendArm && sendArm.sessionId === sessionId && (!token || sendArm.token === token)
      ? sendArm : null;
    if (arm) sendArm = null;
    if (restore && arm && frame && frame.waitSnapshot) {
      const table = frame.waitSnapshot.sessionRuntimeStatuses
        || (frame.waitSnapshot.sessionRuntimeStatuses = {});
      if (arm.prevStatus) table[sessionId] = arm.prevStatus;
      else delete table[sessionId];
    }
    if (view === sessionId) {
      renderList();
      renderWaitBar();
    }
  }

  function maybeRefetchTranscript() {
    if (!view || !frame || context.stopped || openFrameWait || viewRequest || transcriptErrorFor === view) return;
    const sessionId = view;
    const meta = frame.sessions && frame.sessions.find((s) => s && s.id === view);
    const count = meta && typeof meta.messageCount === 'number' ? meta.messageCount : -1;
    if (count < 0) return;
    // A list tail is only a preview: it strips image data and may omit body
    // content. Count the real transcript, not sessionForView's synthetic tail.
    const active = lingerMobileHasTranscript(frame, view) ? frame.activeSession : sessionCache.get(view);
    const have = active && Array.isArray(active.messages) ? active.messages.length : 0;
    if (count <= have) {
      clearTimeout(transcriptGapTimer);
      transcriptGapTimer = null;
      transcriptGapFor = '';
      transcriptGapTries = 0;
      transcriptGapRounds = 0;
      return;
    }
    if (transcriptGapTimer) return;
    if (transcriptGapTries >= 4) {
      // A valid but older snapshot can lag the list for several round trips.
      // Pause the burst, then recover in this same view instead of requiring
      // the user to leave and re-enter just to reset the retry allowance.
      const delay = Math.min(15000, 1500 * 2 ** Math.min(transcriptGapRounds++, 4));
      transcriptGapTimer = setTimeout(() => {
        transcriptGapTimer = null;
        if (view !== sessionId || context.stopped) return;
        transcriptGapTries = 0;
        maybeRefetchTranscript();
      }, delay);
      return;
    }
    if (transcriptGapFor === view) return;
    transcriptGapFor = view;
    transcriptGapTries += 1;
    requestViewFrame(sessionId).finally(() => {
      if (view !== sessionId || transcriptGapFor !== sessionId) return;
      transcriptGapFor = '';
      maybeRefetchTranscript();
    });
  }

  function applyStateFrame(next) {
    if (!next) return;
    // 慢半拍的旧快照（打开会话的 HTTP 与 SSE 抢先后）会把刚写上的回复抹掉。
    // 丢掉它；人已经在看、而列表条数还对不上时，下面再补拉一次。
    if (!lingerMobilePreferStateFrame(frame, next)) {
      if (rememberOutboxFrame(next, true)) renderOutbox();
      // A multi-megabyte image transcript can arrive behind a tiny, newer list
      // frame. Its status is stale, but missing history and image bytes are not.
      const cached = sessionCache.get(view);
      const expected = frame.sessions?.find(session => session.id === view)?.messageCount;
      if (view && lingerMobileHasTranscript(next, view) &&
          (!lingerMobileSessionIsGrokBot(next.activeSession) || expected !== undefined) &&
          (typeof expected !== 'number' || expected >= next.activeSession.messages.length) &&
          (!cached || next.activeSession.messages.length > cached.messages.length)) {
        rememberSession(next.activeSession);
        transcriptErrorFor = '';
        $('chat-load-error').hidden = true;
        if (viewRequest) viewRequest.received = true;
        restoreDetailExecution(next);
        renderChat();
      }
      if (!openFrameWait) maybeRefetchTranscript();
      return;
    }
    lastStateSnapshotAt = Date.now();
    if (Array.isArray(next.sessionClients)) lingerMobileHostClients = next.sessionClients;
    for (const row of next.sessions || []) {
      if (row.chatgptLifecycle?.state !== 'deleted') continue;
      retireMirror(row.id);
      const hadHistory = sessionCache.delete(row.id) || sessionPreviews.has(row.id);
      sessionPreviews.delete(row.id);
      if (hadHistory) {
        bubbleHtmlCache.clear();
        context.scheduleSave();
      }
    }
    // 有的出帧口不带 composerLive（空表会整键省略）。缺了就沿用上一帧，避免刚切的模式被拨回 Agent。
    if (next.composerLive == null && frame && frame.composerLive) {
      next.composerLive = frame.composerLive;
    }
    if (next.busyAuto == null && frame && frame.busyAuto) {
      next.busyAuto = frame.busyAuto;
    }
    const firstFrame = !frame;
    let closedBotView = false;
    if (Array.isArray(next.sessions) && frame?.sessions?.some(lingerMobileSessionIsGrokBot)) {
      const available = new Set(next.sessions.map(row => row.id));
      for (const row of frame.sessions) {
        if (!lingerMobileSessionIsGrokBot(row) || available.has(row.id)) continue;
        sessionCache.delete(row.id);
        closedBotView ||= row.id === view;
      }
    }
    // Preserve fresh optimistic 回复中 across full-frame replace (SSE/view race).
    const optimisticKeep = {};
    const prevTable = frame && frame.waitSnapshot && frame.waitSnapshot.sessionRuntimeStatuses;
    if (prevTable && typeof prevTable === 'object') {
      const now = Date.now();
      for (const [oid, ost] of Object.entries(prevTable)) {
        const at = ost && Number(ost._optimisticReplyingAt);
        if (ost && ost.status === 'replying' && at && (now - at) < 15000) {
          // 真回来了（新的等待）不能被乐观回复中盖住，否则推荐选项出不来。
          // 发送前那一帧仍挂着同一条等待，不当成回来。
          if (!optimisticWaitCameBack(oid, next)) optimisticKeep[oid] = ost;
        }
      }
    }
    if (view && lingerMobileHasTranscript(next, view)) {
      transcriptErrorFor = '';
      $('chat-load-error').hidden = true;
      if (viewRequest) viewRequest.received = true;
    }
    const previousQueueCount = frame?.outboxCounts?.[view] || 0;
    const receivedOutbox = rememberOutboxFrame(next);
    frame = next;
    if (composeEngine === 'chatgpt' && composeOrigin && !composeBusy) {
      refreshComposeCatalogIfAccountChanged();
    }
    if (closedBotView) {
      $('messages').replaceChildren();
      $('chat-title').textContent = '';
      backToList();
      showToast('当前无法查看这条会话');
    }
    if (!receivedOutbox && next.outboxCounts?.[view] > 0 && next.outboxCounts[view] !== previousQueueCount) {
      refreshCountedOutbox();
    }
    restoreDetailExecution(next);
    if (firstFrame && !pendingOpen && !view) {
      const remembered = lingerMobileLastClientSession(frame.sessions || [], clientEngine, clientSessionHistory);
      if (remembered) revealTurnSessions([remembered.id]);
    }
    if (view) rememberClientSession((frame.sessions || []).find(session => session.id === view));
    renderDecisionInbox();
    noteQuickCommandsRev(next);
    if (Object.keys(optimisticKeep).length) {
      if (!frame.waitSnapshot || typeof frame.waitSnapshot !== 'object') frame.waitSnapshot = {};
      const table = frame.waitSnapshot.sessionRuntimeStatuses
        || (frame.waitSnapshot.sessionRuntimeStatuses = {});
      for (const [oid, ost] of Object.entries(optimisticKeep)) {
        if (!(table[oid] && table[oid].status === 'replying')) {
          table[oid] = ost;
        }
      }
    }
    restorePendingComposerModes();
    const turned = detectTurns((frame.waitSnapshot && frame.waitSnapshot.sessionRuntimeStatuses) || {});
    syncReplyingListReturn(turned);
    render();
    const previousWorkflow = firstFrame && history.state?.workflowChat;
    if (previousWorkflow && frame.sessionWorkflowRuns?.some(run => run.id === previousWorkflow)) {
      showWorkflowConversation(previousWorkflow);
    }
    openPendingSession();
    // 首帧或切到 Grok Bot 后补拉 Agent/CDP 状态（列表分组依赖它）。
    if (firstFrame && clientEngine === 'grok-bot') refreshGrokBotAgents();
    // A frame means the list has data. A live conn must not keep the cover.
    paintFlight();
    if (!openFrameWait) maybeRefetchTranscript();
  }

  function restorePendingComposerModes() {
    const now = Date.now();
    Object.keys(pendingModes).forEach((sid) => {
      const pending = pendingModes[sid];
      if (!pending || now - pending.at > PENDING_MODE_MS) {
        delete pendingModes[sid];
        return;
      }
      if (lingerMobileComposerLiveOf(frame, sid).unifiedMode === pending.next) {
        delete pendingModes[sid];
        return;
      }
      writeLocalComposerLive(sid, { unifiedMode: pending.next });
    });
  }

  /** Patch one session to 回复中 in the local frame so chips/list update before SSE. */
  function markSessionReplying(sessionId, label) {
    const id = String(sessionId || '');
    if (!id || !frame) return;
    if (!frame.waitSnapshot || typeof frame.waitSnapshot !== 'object') {
      frame.waitSnapshot = {};
    }
    const table = frame.waitSnapshot.sessionRuntimeStatuses
      || (frame.waitSnapshot.sessionRuntimeStatuses = {});
    const prev = table[id] && typeof table[id] === 'object' ? table[id] : {};
    const now = Date.now();
    table[id] = Object.assign({}, prev, {
      status: 'replying',
      label: label || '回复中',
      idleOnline: false,
      since: now,
      _optimisticReplyingAt: now,
    });
    renderList();
    if (view === id) {
      renderWaitBar();
    }
  }

  /** Absorb runtime statuses from a frame even when the view request was superseded. */
  function mergeRuntimeStatusesFromFrame(nextFrame) {
    if (!nextFrame || !frame) return false;
    const previousTs = lingerMobileStateFrameTs(frame), nextTs = lingerMobileStateFrameTs(nextFrame);
    if (previousTs && nextTs && nextTs < previousTs) return false;
    const incoming = nextFrame.waitSnapshot && nextFrame.waitSnapshot.sessionRuntimeStatuses;
    if (!incoming || typeof incoming !== 'object') return false;
    if (!frame.waitSnapshot || typeof frame.waitSnapshot !== 'object') {
      frame.waitSnapshot = {};
    }
    const table = frame.waitSnapshot.sessionRuntimeStatuses
      || (frame.waitSnapshot.sessionRuntimeStatuses = {});
    let changed = false;
    const OPTIMISTIC_MS = 15000;
    for (const [id, st] of Object.entries(incoming)) {
      const before = table[id];
      const optAt = before && Number(before._optimisticReplyingAt);
      // Superseded /api/view must not wipe a fresh optimistic 回复中 stamp.
      if (
        before
        && before.status === 'replying'
        && optAt
        && (Date.now() - optAt) < OPTIMISTIC_MS
        && !(st && st.status === 'replying')
        && !optimisticWaitCameBack(id, nextFrame)
      ) {
        continue;
      }
      table[id] = st;
      if (!before || before.status !== (st && st.status)
        || before.idleOnline !== (st && st.idleOnline)
        || before.label !== (st && st.label)) {
        changed = true;
      }
    }
    if (Array.isArray(nextFrame.sessions) && nextFrame.sessions.length) {
      frame.sessions = nextFrame.sessions;
      changed = true;
    }
    if (changed) {
      if (nextTs) frame.ts = nextTs;
      lastStateSnapshotAt = Date.now();
    }
    return changed;
  }

  function requestViewFrame(id, { keepError = false } = {}) {
    const gen = ++viewGen;
    if (viewRequest) viewRequest.controller.abort();
    const request = { sessionId: id, controller: new AbortController() };
    viewRequest = request;
    if (!keepError) {
      transcriptErrorFor = '';
      $('chat-load-error').hidden = true;
    }
    const current = () => gen === viewGen && view === id;
    const transcriptFrame = (snapshot, known) => {
      const active = snapshot?.activeSession;
      if (active?.id === id && active.historyUnchanged === true && !Array.isArray(active.messages)) {
        const cached = sessionCache.get(id);
        // A newer SSE transcript may have replaced this revision during the read.
        if (!known || !current() || active.historyRevision !== known || cached?.historyRevision !== known) {
          throw new Error('Cached transcript revision changed');
        }
        active.messages = cached.messages;
        delete active.historyUnchanged;
      }
      return lingerMobileHasTranscript(snapshot, id) ? snapshot : null;
    };
    const read = async (path, body) => {
      const controller = request.controller;
      let timer = setTimeout(() => controller.abort(), CHAT_LOAD_REQUEST_MS);
      const limit = setTimeout(() => controller.abort(), CHAT_LOAD_TOTAL_MS);
      const progress = () => {
        clearTimeout(timer);
        if (!controller.signal.aborted) timer = setTimeout(() => controller.abort(), CHAT_LOAD_IDLE_MS);
      };
      try {
        return await api(path, body, { signal: controller.signal, background: true, onDownloadProgress: progress });
      } finally { clearTimeout(timer); clearTimeout(limit); }
    };
    return (async () => {
      let next, completeFirstPage = false;
      try {
        const composerId = composerFor(id);
        const known = sessionCache.get(id)?.historyRevision;
        const preferRecent = openFrameWait && !createdChat && !sessionCache.has(id) && !lingerMobileHasTranscript(frame, id);
        // Live turns already have a list tail and open with their execution snapshot.
        const status = lingerMobileSessionStatusKind(runtimeStatusOf(id), { id });
        const historyFirst = status === 'offline' || status === 'online';
        const res = await read('/api/view', { sessionId: id, includeFrame: true, includeMirror: !!composerId, composerId,
          ...(known ? { knownHistoryRevision: known } : {}),
          ...(preferRecent ? { preferRecent: true, historyFirst } : {}) });
        if (res?.ok !== false) next = transcriptFrame(res?.frame, known);
        if (!next && !current()) return;
        const recent = res?.recentSession;
        if (!next && preferRecent && res?.ok && recent?.id === id) {
          const meta = frame?.sessions?.find(session => session.id === id);
          // A list update or complete SSE frame can overtake this read.
          if (!request.received && !sessionCache.has(id) && !pendingSends.some(item => item.sessionId === id)
              && meta && meta.chatgptLifecycle?.state !== 'deleted' && meta.messageCount === recent.messageCount
              && Array.isArray(recent.messages) && (!meta.lastMessage?.id || meta.lastMessage.id === recent.messages.at(-1)?.id)
              && (meta.lastTs == null || meta.lastTs === recent.messages.at(-1)?.ts)) {
            if (recent.historyRevision && recent.messages.length === recent.messageCount) {
              completeFirstPage = true;
              rememberSession({ ...meta, ...recent });
              request.received = true;
              renderChat();
            } else if (recent.messages.length && recent.messages.length < recent.messageCount) {
              sessionPreviews.set(id, { ...meta, messages: recent.messages });
              renderChat();
            }
          }
        }
      } catch {
        if (!current()) return;
        if (request.received) { renderChat(); return; }
      }
      if (!next) {
        // Finish a recent page, or recover an unsupported/stalled POST. The
        // authenticated GET also restores execution when SSE is unavailable.
        request.controller = new AbortController();
        const composerId = composerFor(id);
        if (!completeFirstPage && request.received && (!composerId || frame?.execution?.composerId === composerId)) return;
        // A complete first page only needs controls and execution from this frame.
        const known = request.received && sessionCache.get(id)?.historyRevision;
        const snapshot = await read('/api/state?view=' + encodeURIComponent(id)
          + (composerId ? '&includeMirror=true&composerId=' + encodeURIComponent(composerId) : '')
          + (known ? '&knownHistoryRevision=' + encodeURIComponent(known) : ''));
        next = transcriptFrame(snapshot, known);
        if (!next) throw new Error('Missing session transcript');
      }
      // User may already have backed out (viewGen bumped / view cleared). Still
      // merge runtime statuses so 「回复中」 chips see the post-send replying row.
      if (!current()) {
        if (mergeRuntimeStatusesFromFrame(next)) renderList();
        return;
      }
      // HTTP and SSE share the same stale-snapshot/cache guard. A newer list
      // can follow a complete SSE transcript before this old HTTP read arrives;
      // caching that response directly would erase the already loaded history.
      request.received = true;
      applyStateFrame(next);
      if (transcriptErrorFor === id) {
        transcriptErrorFor = '';
        $('chat-load-error').hidden = true;
        renderChat();
      }
    })().catch(() => {
      if (!current()) return;
      if (request.received) { renderChat(); return; }
      transcriptErrorFor = id;
      $('chat-load-error').hidden = false;
      noteChatMotionDone();
      renderChat();
    }).finally(() => {
      if (viewRequest === request) {
        viewRequest = null;
        if (current()) maybeRefetchTranscript();
      }
    });
  }

  function bindMessageImage(img, eager) {
    const status = img.previousElementSibling;
    const media = status.parentElement;
    const settle = (event) => {
      img.removeEventListener('load', settle);
      img.removeEventListener('error', settle);
      if (event?.type !== 'error' && img.naturalWidth) {
        status.remove();
        // Removing the placeholder gives the image its full intrinsic height.
        // Restore the visible message before that height reaches the screen.
        if (media.isConnected && !context.stopped) restoreChatPosition();
        return;
      }
      status.classList.add('is-error');
      img.remove();
      if (!img.getAttribute('src') || !/^https?:\/\//i.test(img.src)) return;
      const retry = document.createElement('button');
      retry.type = 'button';
      retry.className = 'message-image-retry';
      retry.textContent = '重新加载';
      retry.setAttribute('aria-label', '重新加载图片');
      retry.addEventListener('click', (event) => {
        event.preventDefault();
        if (retry.matches(':focus-visible')) {
          media.tabIndex = -1;
          media.focus({ preventScroll: true });
        }
        retry.remove();
        status.classList.remove('is-error');
        const next = img.cloneNode();
        status.after(next);
        bindMessageImage(next, true);
      }, { once: true });
      status.append(retry);
      if (document.activeElement === media) retry.focus({ preventScroll: true });
    };
    if (eager) img.loading = 'eager';
    if (img.complete) settle();
    else {
      img.addEventListener('load', settle);
      img.addEventListener('error', settle);
    }
  }

  function messageNode(m, eagerImages = false) {
    const wrap = document.createElement('div');
    const isUser = m.role === 'user';
    wrap.className = 'msg ' + (isUser ? 'msg-user' : 'msg-assistant');
    const waitingForImages = isUser && m.imagePreviewCount > 0;
    if (waitingForImages) wrap.classList.add('msg-image-preview');
    const emptyMessage = isUser && !lingerMobileNormalizeBody(m.body).trim();
    if (emptyMessage) wrap.classList.add('msg-empty');
    if (m.id) wrap.dataset.msgId = m.id;
    const bubble = document.createElement('div');
    bubble.className = 'bubble';
    if (m.autonomyControl === true && isUser) {
      wrap.classList.add('msg-autonomy');
      const details = document.createElement('details');
      const summary = document.createElement('summary');
      const lines = String(m.body).split('\n');
      summary.textContent = lines.shift();
      const task = document.createElement('p');
      task.textContent = lines.join('\n');
      const preview = document.createElement('span');
      preview.className = 'autonomy-task-preview';
      preview.textContent = task.textContent.trim().split(/\s+/).join(' ');
      summary.append(preview);
      details.append(summary, task);
      wrap.append(details);
      return wrap;
    }
    bubble.innerHTML = bubbleHtml(m);
    for (const img of bubble.querySelectorAll('.message-image > img')) bindMessageImage(img, eagerImages);
    const time = document.createElement('div');
    time.className = 'msg-time';
    time.textContent = fmtTime(m.ts);
    if (!isUser) {
      if (m.role === 'system') {
        wrap.setAttribute('role', 'note');
        time.textContent = '系统 · ' + time.textContent;
      }
      wrap.append(bubble, time);
      return wrap;
    }
    const actions = document.createElement('div');
    actions.className = 'msg-meta';
    const copy = document.createElement('button');
    copy.type = 'button';
    copy.className = 'msg-action msg-copy';
    copy.textContent = '复制';
    copy.disabled = waitingForImages || emptyMessage;
    const resend = document.createElement('button');
    resend.type = 'button';
    resend.className = 'msg-action msg-resend';
    actions.append(time, copy, resend);
    if (m.busyAuto) {
      const mark = document.createElement('span');
      mark.className = 'busy-mark';
      mark.textContent = '代回';
      actions.append(mark);
    }
    wrap.append(bubble, actions);
    const delivery = m.requestId ? replyDeliveries.get(m.requestId) :
      [...replyDeliveries.values()].find(row => row.sessionId === view && row.echoId === m.id);
    paintReplyNode(wrap, delivery || { stage: m.pending ? 'sending' : 'accepted', requestId: m.requestId });
    fillResendButton(resend, !!(resendBusyId && m.id === resendBusyId));
    return wrap;
  }

  function messageKey(m, index) {
    if (m && m.id) return String(m.id);
    return 'i' + index + ':' + String(m && m.role || '') + ':' + String(m && m.ts || '');
  }

  function latestUserKey(messages) {
    const index = messages?.findLastIndex(message => message.role === 'user') ?? -1;
    return index < 0 ? '' : messageKey(messages[index], index);
  }

  const renderedMessages = new WeakMap();
  function sameMessage(node, message) {
    const previous = renderedMessages.get(node);
    return previous && previous.body === message.body && previous.role === message.role &&
      previous.ts === message.ts && !!previous.autonomyControl === !!message.autonomyControl && !!previous.busyAuto === !!message.busyAuto &&
      (previous.imagePreviewCount || 0) === (message.imagePreviewCount || 0);
  }

  function tagMessage(node, key, message) {
    node.dataset.msgKey = key;
    const { body, role, ts, busyAuto, imagePreviewCount } = message;
    renderedMessages.set(node, { body, role, ts, busyAuto, imagePreviewCount });
    return node;
  }

  function chatMessageRow(message, index, session) {
    const row = tagMessage(messageNode(message), messageKey(message, index), message);
    return paintMessageWorkflow(row, message, session);
  }

  function paintMessageWorkflow(row, message, session) {
    const first = row.firstElementChild;
    const previous = first?.classList.contains('sl-message-workflow') ? first : null;
    const label = sessionListUi?.messageWorkflowLabel(message, session, frame?.sessionWorkflowRuns);
    if (!label) {
      previous?.remove();
      return row;
    }
    const mark = previous || document.createElement('span');
    if (!previous) {
      mark.className = 'sl-message-workflow';
      row.prepend(mark);
    }
    if (mark.textContent !== label) {
      mark.textContent = label;
      mark.title = label;
    }
    return row;
  }

  function workflowChatSession() {
    return frame?.sessions?.find(session => session.id === view) ||
      (frame?.activeSession?.id === view ? frame.activeSession : null);
  }

  function pendingBodyMatches(body, text) {
    const got = lingerMobileNormalizeBody(body).trim();
    const expected = lingerMobileNormalizeBody(text).trim();
    if (got === expected) return true;
    // Attachment labels and base64 wrapping can change during persistence.
    // Compare all image bytes and the full caption, never the caption alone.
    const image = /!\[[^\]]*\]\(data:(image\/[^;,\s]+);base64,([A-Za-z0-9+/=\s]+)\)/g;
    const canonical = value => value.replace(image, (_, mime, data) =>
      '![image](data:' + mime.toLowerCase() + ';base64,' + data.replace(/\s/g, '') + ')');
    if (expected.includes('](data:image/')) return canonical(got) === canonical(expected);
    if (!expected || !got.startsWith(expected)) return false;
    const rest = got.slice(expected.length);
    return rest.trim() === '' || /^[\s\n]/.test(rest);
  }

  function dropConfirmedPending(sessionId, messages) {
    const list = messages || [];
    pendingSends = pendingSends.filter((p) => {
      if (p.sessionId !== sessionId) return true;
      const delivery = p.requestId && replyDeliveries.get(p.requestId);
      if (delivery) return !linkDeliveryEcho(delivery, list);
      const known = new Set(p.knownIds || []);
      return !list.some((m) => m && m.role === 'user' && m.id && !known.has(String(m.id)) && pendingBodyMatches(m.body, p.text));
    });
  }

  function pendingNodes(box) {
    return [...box.children].filter((el) => el.classList && el.classList.contains('msg-pending'));
  }

  /** 权威帧里出现了这条用户消息：就地换成真 id，飞行中的那个节点接着用，不再弹出第二条。 */
  function adoptConfirmedPending(box, messages) {
    const list = messages || [];
    const used = new Set();
    for (const node of pendingNodes(box)) {
      if (node.dataset.sessionId !== view) continue;
      const text = node.dataset.pendingText || '';
      const delivery = replyDeliveries.get(node.dataset.replyId);
      const known = new Set((node.dataset.knownIds || '').split('\u0001').filter(Boolean));
      let hit = null;
      let index = -1;
      for (let i = 0; i < list.length; i++) {
        const m = list[i];
        if (!m || m.role !== 'user' || !m.id || known.has(String(m.id)) || used.has(m.id)) continue;
        if (delivery ? m.id !== delivery.echoId : !pendingBodyMatches(m.body, text)) continue;
        hit = m;
        index = i;
        break;
      }
      if (!hit) continue;
      used.add(hit.id);
      const localId = node.dataset.localId;
      node.classList.remove('msg-pending');
      node.dataset.msgId = hit.id;
      delete node.dataset.pendingText;
      delete node.dataset.knownIds;
      delete node.dataset.knownMessageIds;
      delete node.dataset.localId;
      delete node.dataset.sessionId;
      tagMessage(node, messageKey(hit, index), hit);
      paintReplyNode(node, delivery || {stage:'accepted'});
      fillResendButton(node.querySelector('.msg-resend'), hit.id === resendBusyId);
      pendingSends = pendingSends.filter((p) => p.id !== localId);
    }
  }

  function liftPending(box) {
    const held = [];
    for (const node of pendingNodes(box)) {
      if (node.dataset.sessionId !== view) {
        node.remove();
        continue;
      }
      held.push(node);
      node.remove();
    }
    return held;
  }

  function restorePending(box, held) {
    if (!held.length) return;
    for (const node of held) {
      if (!node.isConnected) placePendingNode(box, node);
    }
  }

  function placePendingNode(box, node) {
    const known = new Set((node.dataset.knownMessageIds || '').split('\u0001').filter(Boolean));
    const next = [...box.children].find(child => child.classList.contains('msg') &&
      !child.classList.contains('msg-pending') && !known.has(child.dataset.msgKey));
    // Preserve the submit position when an assistant frame beats its user echo.
    // Appending the optimistic bubble here puts the answer above the question.
    box.insertBefore(node, next || null);
  }

  /** 同一会话的后续帧只改有变化的气泡。整表 replaceChildren 会把滚动打回顶，页面就一帧一晃。 */
  function syncMessages(box, allMessages, start) {
    const restoreTurnSelection = lingerMobileSaveSelection(box);
    const turnFocusBeforeSync = box.contains(document.activeElement) ? document.activeElement : null;
    const session = workflowChatSession();
    adoptConfirmedPending(box, allMessages);
    const held = liftPending(box);
    try {
      // Ignore process panels in the transcript diff. Detaching even the same
      // panel resets its native scroll position when a state frame arrives.
      const kids = Array.from(box.children).filter(node => !node.classList.contains('turn-live'));
      let index = start;
      while (index < allMessages.length) {
        const message = allMessages[index], row = kids[index - start];
        if (!row || row.dataset.msgKey !== messageKey(message, index)) break;
        if (!sameMessage(row, message)) row.replaceWith(chatMessageRow(message, index, session));
        else paintMessageWorkflow(row, message, session);
        index++;
      }
      const prefix = index - start;
      if (prefix === kids.length) {
        if (index < allMessages.length) {
          const fragment = document.createDocumentFragment();
          for (; index < allMessages.length; index++) {
            const message = allMessages[index];
            fragment.append(chatMessageRow(message, index, session));
          }
          box.append(fragment);
        }
        return;
      }
      // Recent pages and cached re-entry can share the tail of the mounted
      // transcript. Keep its image elements, text selection and decoded HTML.
      const old = kids.slice(prefix);
      const byKey = new Map(old.map(row => [row.dataset.msgKey, row]));
      const desired = [];
      for (; index < allMessages.length; index++) {
        const message = allMessages[index], key = messageKey(message, index);
        const row = byKey.get(key);
        byKey.delete(key);
        desired.push(row && sameMessage(row, message)
          ? paintMessageWorkflow(row, message, session) : chatMessageRow(message, index, session));
      }
      const keep = new Set(desired);
      for (const row of old) if (!keep.has(row)) row.remove();
      let at = old.find(row => row.parentNode === box) || null;
      for (const row of desired) {
        if (at !== row) box.insertBefore(row, at);
        else {
          at = row.nextElementSibling;
          while (at?.classList.contains('turn-live')) at = at.nextElementSibling;
        }
      }
    } finally {
      restorePending(box, held);
      placeTurnLive();
      placePastTurnExecutions();
      if (turnFocusBeforeSync?.isConnected && !turnFocusBeforeSync.closest('[hidden]')) turnFocusBeforeSync.focus({ preventScroll: true });
      restoreTurnSelection();
    }
  }

  function viewIsReplying() {
    const st = runtimeStatusOf(view);
    return !!(st && st.status === 'replying');
  }

  function resetChatScrollSlack(box) {
    chatScrollSlack = 0;
    chatScrollLeading = 0;
    box.style.removeProperty('--chat-scroll-slack');
    box.style.removeProperty('--chat-scroll-leading');
  }

  function anchorLatestMessage(box) {
    if (!box || box.clientHeight < 1) return false;
    if (chatReadingAnchor?.atStart) chatReadingAnchor = null;
    resetChatScrollSlack(box);
    const top = lingerMobileLatestMessageScrollTop(box);
    if (Math.abs(box.scrollTop - top) > 1) box.scrollTop = top;
    rememberChatPosition();
    return true;
  }

  function beginChatSnap(id) {
    chatJumps?.reset();
    anchorEpoch += 1;
    chatSnapSessionId = id;
    snapReleaseFor = '';
    snapReleaseToken += 1;
  }

  async function jumpChatHistory(edge, moveToEdge) {
    const box = $('messages'), sessionId = view;
    releaseOpenSnap();
    if (chatReadingAnchor?.atStart) chatReadingAnchor = null;
    resetChatScrollSlack(box);
    rememberChatPosition();
    if (!await moveToEdge() || sessionId !== view) return;
    if (edge === 'top') {
      // Older batches can still be painting after the user selects the start.
      chatReadingAnchor = { sessionId, atStart: true };
    } else anchorLatestMessage(box);
    renderTurnJump();
  }

  function rememberChatPosition() {
    const box = $('messages');
    if (!view || !box || box.clientHeight < 1 || $('chat-screen').hidden) return;
    if (chatReadingAnchor?.atStart && chatReadingAnchor.sessionId === view && box.scrollTop <= 1) return;
    const edge = box.getBoundingClientRect().top;
    const row = Array.from(box.children).find(row => {
      const rect = row.getBoundingClientRect();
      return row.matches('.msg, .turn-live') && rect.bottom > edge && rect.top < edge + box.clientHeight;
    });
    // 保留屏幕坐标，回合展开、状态条和迟到媒体都沿用这一阅读锚点。
    chatReadingAnchor = { sessionId: view, key: row?.dataset.msgKey, offset: row ? row.getBoundingClientRect().top : 0, top: box.scrollTop };
  }

  function restoreChatPosition() {
    const box = $('messages'), anchor = chatReadingAnchor;
    if (!anchor || anchor.sessionId !== view || chatSnapSessionId === view || chatJumps?.moving || !box || box.clientHeight < 1 || $('chat-screen').hidden) return;
    if (anchor.atStart) {
      if (box.scrollTop) box.scrollTop = 0;
      return;
    }
    const row = anchor.key && Array.from(box.children).find(row => row.dataset.msgKey === anchor.key);
    let target = row ? box.scrollTop + row.getBoundingClientRect().top - anchor.offset : anchor.top;
    const leading = target < 0 ? chatScrollLeading + Math.ceil(-target) : Math.max(0, chatScrollLeading - Math.floor(target));
    if (leading !== chatScrollLeading) {
      target += leading - chatScrollLeading;
      chatScrollLeading = leading;
      box.style.setProperty('--chat-scroll-leading', leading + 'px');
    }
    target = Math.max(0, target);
    // 镜像/状态条收起使视口长高时，浏览器会先夹小 scrollTop。保留必要的尾部空间，
    // 才能把原消息放回原位置；新消息长出后自动消耗，下一次明确定位时清空。
    const slack = Math.max(0, Math.ceil(target + box.clientHeight - (box.scrollHeight - chatScrollSlack)));
    if (slack !== chatScrollSlack) {
      chatScrollSlack = slack;
      box.style.setProperty('--chat-scroll-slack', slack + 'px');
    }
    if (Math.abs(box.scrollTop - target) > .5) box.scrollTop = target;
    rememberChatPosition();
  }

  function observeChatPosition() {
    if (!chatResizeObserver) return;
    chatResizeObserver.disconnect();
    const box = $('messages');
    chatResizeObserver.observe(box);
    for (const row of box.children) chatResizeObserver.observe(row);
  }

  function newCompletedChatReply(messages, authoritative) {
    if (!authoritative) return false;
    let last = null;
    for (let i = messages.length - 1; i >= 0; i--) {
      if (messages[i]?.role === 'user') break;
      if (messages[i]?.role === 'assistant') { last = messages[i]; break; }
    }
    // 新问题尚未收到正文时，上一回合的补齐与待完成标记都不能触发跳底。
    if (!last) {
      chatReplySeen = '';
      chatReplyPending = '';
      return false;
    }
    // 正文精确比较；时间、followups、状态和镜像变化都不是新回复。
    const signature = JSON.stringify([last.id || '', String(last.body ?? '')]);
    if (chatReplySeen === null || openFrameWait) {
      chatReplySeen = signature;
      chatReplyPending = '';
      return false;
    }
    if (signature !== chatReplySeen) chatReplyPending = signature;
    chatReplySeen = signature;
    if (!chatReplyPending || viewIsReplying()) return false;
    chatReplyPending = '';
    return true;
  }

  const snapImageEpochs = new WeakMap();

  function bindSnapImages(id, box) {
    for (const img of box.querySelectorAll('img')) {
      if (img.complete) continue;
      if (!snapImageEpochs.has(img)) {
        img.addEventListener('load', () => {
          const epoch = snapImageEpochs.get(img);
          snapImageEpochs.delete(img);
          // Images can finish after the initial snap has released. The
          // reading gesture, not that snap, invalidates this positioning.
          if (context.stopped || anchorEpoch !== epoch || view !== id || !box.contains(img)) return;
          anchorLatestMessage(box);
        }, { once: true });
      }
      snapImageEpochs.set(img, anchorEpoch);
    }
  }

  function releaseChatSnap(id, box) {
    if (snapReleaseFor === id) return;
    snapReleaseFor = id;
    const token = ++snapReleaseToken;
    const redo = () => {
      if (token !== snapReleaseToken || chatSnapSessionId !== id || view !== id) return false;
      anchorLatestMessage(box);
      return true;
    };
    requestAnimationFrame(() => {
      requestAnimationFrame(() => {
        if (!redo()) return;
        chatSnapSessionId = '';
        if (snapReleaseFor === id) snapReleaseFor = '';
      });
    });
  }

  function settleChatSnap(box) {
    anchorLatestMessage(box);
    bindSnapImages(view, box);
    if (!openFrameWait) releaseChatSnap(view, box);
  }

  function finishChatChrome() {
    if (context.stopped || !context.root.isConnected) return;
    renderWaitBar();
  }

  function scheduleOlderMessages(box, paint) {
    if (!paint.start || paint.cancel) return;
    const prepend = deadline => {
      paint.cancel = null;
      if (paint !== chatPaint || view !== paint.sessionId || context.stopped || !paint.start) return;
      // Read the current frame at execution time. An edit, trim or append may
      // have arrived while this batch was waiting for the main thread.
      const fragment = document.createDocumentFragment();
      const end = paint.start, until = performance.now() + 6;
      const session = workflowChatSession();
      do {
        const index = --paint.start, message = paint.messages[index];
        const row = chatMessageRow(message, index, session);
        fragment.prepend(row);
        chatResizeObserver?.observe(row);
      } while (paint.start && end - paint.start < CHAT_HISTORY_BATCH && performance.now() < until
        && (!deadline || deadline.didTimeout || deadline.timeRemaining() > 1));
      box.prepend(fragment);
      placePastTurnExecutions();
      if (chatSnapSessionId === view) {
        anchorLatestMessage(box);
        bindSnapImages(view, box);
      } else restoreChatPosition();
      scheduleOlderMessages(box, paint);
    };
    const enqueue = () => {
      if (window.requestIdleCallback) {
        const job = window.requestIdleCallback(prepend, { timeout: 4 });
        paint.cancel = () => window.cancelIdleCallback?.(job);
      } else {
        const job = setTimeout(prepend, 0);
        paint.cancel = () => clearTimeout(job);
      }
    };
    if (paint.messages.length - paint.start <= CHAT_FIRST_PAINT) {
      // Give the tail a render opportunity before starting older Markdown.
      const frame = requestAnimationFrame(enqueue);
      paint.cancel = () => cancelAnimationFrame(frame);
    } else enqueue();
  }

  function syncChatHistory(box, messages) {
    const paint = chatPaint ||= { sessionId: view, messages: [], start: 0, cancel: null };
    if (messages !== paint.messages) {
      const previous = paint.messages;
      const shown = previous.length - paint.start;
      let start = Math.max(0, messages.length - Math.max(CHAT_FIRST_PAINT, shown));
      // Keep the mounted leading row across normal live appends and trims.
      // A jump from a list preview to full history still starts at the tail.
      const first = previous[paint.start];
      if (start && first && messages.length - previous.length <= CHAT_FIRST_PAINT) {
        const index = messages[paint.start]?.id === first.id ? paint.start
          : first.id ? messages.findIndex(message => message.id === first.id) : -1;
        if (index >= 0) start = Math.min(start, index);
      }
      paint.messages = messages;
      paint.start = start;
    }
    syncMessages(box, messages, paint.start);
    scheduleOlderMessages(box, paint);
  }

  function renderChat() {
    if (context.stopped || !context.root.isConnected) return;
    if (!view) return;
    const box = $('messages');
    box.classList.toggle('has-transcript-error', transcriptErrorFor === view);

    // 权威帧必须属于当前视角：切会话瞬间 frame 里还是上一个会话的全量。
    // 对不上时用本机缓存顶着，避免先空白再弹出。
    const session = sessionForView();
    const meta = frame && frame.sessions && frame.sessions.find((s) => s.id === view);
    renderChatSub((session && (session.title || session.id)) || (meta && (meta.title || meta.id)) || view);

    const fromNetwork = lingerMobileHasTranscript(frame, view);
    const cached = sessionCache.get(view);
    const cachedCount = cached && Array.isArray(cached.messages) ? cached.messages.length : 0;
    const messageCount = meta && typeof meta.messageCount === 'number' ? meta.messageCount : -1;
    // A complete cached transcript is readable while the host checks its content revision.
    const cacheReady = cached && (messageCount < 0 || cachedCount === messageCount) &&
      (!meta?.lastMessage?.id || cached.messages.at(-1)?.id === meta.lastMessage.id);
    const opening = openFrameWait && viewRequest?.sessionId === view && !viewRequest.received && !cacheReady;
    const awaiting = !createdChat && transcriptErrorFor !== view && (opening || lingerMobileChatAwaitingTranscript({
      sessionId: view,
      activeSession: frame && frame.activeSession,
      messageCount: messageCount,
      cachedCount: cachedCount,
    }));
    if (fromNetwork && session) {
      rememberSession(session);
      if (createdChat && (!createdChat.firstMessageSent || session.messages.some(message => message.role === 'user'))) {
        createdChat = null;
      }
    }
    if (awaiting && cachedCount === 0 && !session?.messages?.length &&
        !pendingSends.some(item => item.sessionId === view && !item.queued)) {
      if (box.childElementCount) box.replaceChildren();
      setChatLoading(true, true, meta);
      finishChatChrome();
      return;
    }
    const messages = session?.messages || [];
    if (newCompletedChatReply(messages, fromNetwork)) beginChatSnap(view);
    const snap = chatSnapSessionId === view;
    if (awaiting) setChatLoading(true, false);
    else noteChatMotionDone();

    dropConfirmedPending(view, messages);
    syncChatHistory(box, messages);
    ensurePendingMounted(box);
    finishChatChrome();
    if (snap && (messages.length || box.querySelector('.msg-user, .msg-assistant'))) settleChatSnap(box);
    else restoreChatPosition();
    rememberChatPosition();
    observeChatPosition();
  }

  /** 标题下那行：项目名，有当前分支就跟在后面。Grok Bot 仍是 Agent 名。 */
  function renderChatSub(sessionTitle) {
    renderReplyDeliveries();
    renderWorkflowChatRepair();
    const sub = $('chat-sub');
    const meta = frame && frame.sessions && frame.sessions.find((s) => s && s.id === view);
    const workflow = sessionListUi?.sessionWorkflow(workflowChatSession(), frame?.sessionWorkflowRuns);
    const title = $('chat-title');
    const label = workflow ? [workflow.title, workflow.stepName].filter(Boolean).join(' › ') : sessionTitle;
    const heading = title.closest('.chat-heading');
    if (title.textContent !== label || heading.hasAttribute('data-workflow') !== !!workflow) {
      heading.toggleAttribute('data-workflow', !!workflow);
      if (workflow?.stepName) {
        const task = document.createElement('span');
        task.textContent = workflow.title;
        const step = document.createElement('span');
        step.className = 'sl-chat-step';
        step.textContent = ' › ' + workflow.stepName;
        title.replaceChildren(task, step);
      } else title.textContent = label;
    }
    if (workflow) title.title = [label, sessionTitle].filter(Boolean).join('\n');
    else title.removeAttribute('title');
    window.lingerSessionAutonomy?.setContext(window.lingerAutonomousContext());
    window.lingerSessionHandoff?.setActiveSession(view || '');
    const line = lingerMobileChatSubtitle(lingerMobileSubtitleSession(sessionForView(), meta));
    const session = Object.assign({}, meta || {}, sessionForView() || {});
    const boundAccount = lingerMobileSessionIsChatgpt(session) ? String(session.chatgptBoundAccountLabel || '').trim() : '';
    sub.textContent = [line.text, boundAccount, session.clientForm].filter(Boolean).join(' · ');
    sub.hidden = !sub.textContent;
    const activeAccount = session.chatgptActiveAccount || frame?.chatgptActiveAccount || null;
    const boundId = session.chatgptClientAccountBinding?.id || '';
    const accountDetail = boundAccount
      ? (activeAccount?.id && boundId && activeAccount.id !== boundId
        ? '绑定账号：' + boundAccount + '（当前默认：' + (activeAccount.label || '') + '）'
        : '绑定账号：' + boundAccount)
      : '';
    sub.title = [line.title, accountDetail, session.clientForm].filter(Boolean).join(' · ');
    const badge = $('chat-transport');
    if (badge) {
      badge.hidden = !lingerMobileSessionIsChatgpt(session);
      badge.textContent = lingerMobileChatgptTransport(session) === 'silent' ? '静默后台' : '桌面兼容';
      badge.title = boundAccount
        ? '此会话固定使用 ' + boundAccount + ' 与当前运行通道；更换账号或通道请新建会话'
        : '此会话的运行通道已固定；更换通道请新建会话';
    }
  }

  function renderWorkflowChatRepair() {
    const host = $('workflow-chat-repair');
    if (!host) return;
    const runs = frame?.sessionWorkflowRuns;
    if (window.lingerWorkflows?.renderChatRepair) {
      window.lingerWorkflows.renderChatRepair(host, view, runs);
    } else if (view && runs?.some(run => sessionListUi?.isRepairChat(run.repairChat, view))) {
      if (host.dataset.loading === view) return;
      const sessionId = view;
      host.dataset.loading = sessionId;
      lingerMobileLoadWorkflows().then(workflows => {
        if (!context.stopped && view === sessionId) workflows.renderChatRepair(host, view, frame?.sessionWorkflowRuns);
      }).catch(() => {}).finally(() => {
        if (host.dataset.loading === sessionId) delete host.dataset.loading;
      });
    } else {
      host.hidden = true;
      host.replaceChildren();
    }
  }

  function assistantTailSig(session) {
    const messages = session && session.messages;
    if (!messages) return '';
    for (let i = messages.length - 1; i >= 0; i--) {
      const message = messages[i];
      if (!message) continue;
      if (message.role === 'user') {
        return 'user:' + String(message.id || '') + ':' + String(message.body || '');
      }
      if (message.role === 'assistant' && !String(message.body || '').trim().startsWith('⏳')) {
        return 'assistant:' + String(message.id || '') + ':' + String(message.body || '');
      }
    }
    return '';
  }

  function followupTexts(frontForChips) {
    const enabled = !(frame && frame.followupEnabled === false);
    return lingerMobileFollowupsForView(sessionForView(), frontForChips, enabled);
  }

  function followupHiddenFor(sessionId) {
    return !!(sessionId && followupHides.has(sessionId));
  }

  function followupHiddenHere() {
    return followupHiddenFor(view);
  }

  function clearFollowupHide(sessionId) {
    if (sessionId) followupHides.delete(sessionId);
  }

  let followupFillMode = false;

  function paintFollowupAction() {
    $('followups').toggleAttribute('data-fill-mode', followupFillMode);
    $('followup-edit').setAttribute('aria-pressed', String(followupFillMode));
    const sendUnavailable = !followupFillMode && sendBlockedInView();
    for (const chip of $('followup-options').children) {
      const action = followupFillMode ? '填入草稿' : '发送';
      chip.setAttribute('aria-label', action + '「' + chip.textContent + '」');
      chip.setAttribute('aria-disabled', String(sendUnavailable));
      chip.title = followupFillMode ? '填入草稿' : sendUnavailable ? '长按填入草稿' : '点击发送，长按填入草稿';
    }
  }

  function fillFollowup(chip, text) {
    const input = $('input');
    // Run in the tap/hold event so iOS can show the keyboard immediately.
    input.value = input.value ? input.value + '\n' + text : text;
    input.focus({ preventScroll: true });
    input.setSelectionRange(input.value.length, input.value.length);
    input.dispatchEvent(new Event('input', { bubbles: true }));
    if (!lingerMobileMotionReduced()) {
      chip.animate?.([{ transform: 'scale(.96)' }, { transform: 'scale(1.035)', offset: .55 },
        { transform: 'scale(1)' }], { duration: 320, easing: 'cubic-bezier(.2,.8,.2,1)' });
      input.closest('.composer-box')?.animate?.([
        { boxShadow: 'inset 0 0 0 2px var(--accent)' },
        { boxShadow: 'inset 0 0 0 2px transparent' }
      ], { duration: 520, easing: 'ease-out' });
    }
    showSuccess('已填入输入框');
  }

  function attachFollowupHold(chip, text, sessionId) {
    const HOLD_MS = 500;
    const MOVE_PX = 10;
    let press = null;
    let suppressClick = false;
    const usable = () => view === sessionId && !sendingInView() && !followupHiddenHere()
      && chip.isConnected && !$('followups').hidden && !$('chat-screen').hidden;
    const clear = () => {
      const prev = press;
      if (prev) clearTimeout(prev.timer);
      press = null;
      chip.classList.remove('is-pressing', 'is-held');
      return prev;
    };
    const moved = (point, start) => !point || Math.hypot(point.clientX - start.x, point.clientY - start.y) > MOVE_PX;
    chip.addEventListener('touchstart', (ev) => {
      clear();
      suppressClick = ev.touches.length !== 1;
      if (suppressClick || !usable()) return;
      const point = ev.touches[0];
      const start = { id: point.identifier, x: point.clientX, y: point.clientY, at: performance.now(), held: false, timer: 0 };
      press = start;
      chip.classList.add('is-pressing');
      start.timer = setTimeout(() => {
        if (!usable()) { clear(); return; }
        start.held = true;
        chip.classList.add('is-held');
      }, HOLD_MS);
    }, { passive: true });
    chip.addEventListener('touchmove', (ev) => {
      if (!press) return;
      const point = Array.from(ev.touches).find((touch) => touch.identifier === press.id);
      if (ev.touches.length !== 1 || moved(point, press)) {
        suppressClick = true;
        clear();
      }
    }, { passive: true });
    chip.addEventListener('touchend', (ev) => {
      if (!press) return;
      const point = Array.from(ev.changedTouches).find((touch) => touch.identifier === press.id);
      if (!point) return;
      const start = clear();
      if (ev.touches.length || moved(point, start) || !usable()) {
        suppressClick = true;
        return;
      }
      if (!start.held && performance.now() - start.at < HOLD_MS) return;
      ev.preventDefault();
      suppressClick = true;
      fillFollowup(chip, text);
    }, { passive: false });
    chip.addEventListener('touchcancel', () => { suppressClick = true; clear(); });
    chip.addEventListener('contextmenu', (ev) => ev.preventDefault());
    chip.addEventListener('click', (ev) => {
      // 长按 / 滑动之后的兼容 click 不能发送；键盘激活和下一次短按仍然可用。
      if (suppressClick && ev.detail !== 0) {
        ev.preventDefault();
        ev.stopPropagation();
        return;
      }
      if (!usable()) return;
      if (followupFillMode) fillFollowup(chip, text);
      else sendFollowup(text, chip.getBoundingClientRect());
    });
  }

  function paintFollowups(texts) {
    const bar = $('followups'), chips = $('followup-options');
    if (followupHiddenHere() || !texts || !texts.length) {
      bar.hidden = true;
      followupFillMode = false;
      paintFollowupAction();
      chips.replaceChildren();
      return;
    }
    bar.hidden = false;
    // SSE 会反复画同一轮推荐。保留原按钮，手指按住期间不能被 replaceChildren 拆掉。
    if (chips.dataset.sessionId === view && chips.children.length === texts.length
        && texts.every((text, index) => chips.children[index].textContent === text)) return;
    if (chips.dataset.sessionId !== view) followupFillMode = false;
    chips.dataset.sessionId = view;
    const sessionId = view;
    chips.replaceChildren(...texts.map((text) => {
      const chip = document.createElement('button');
      chip.type = 'button';
      chip.className = 'followup';
      const label = document.createElement('span');
      label.className = 'followup-label';
      label.textContent = text;
      const action = document.createElement('span');
      action.className = 'followup-mark';
      action.setAttribute('aria-hidden', 'true');
      chip.append(label, action);
      attachFollowupHold(chip, text, sessionId);
      return chip;
    }));
    paintFollowupAction();
  }

  function followupHideParts(sessionId) {
    if (!followupHiddenFor(sessionId)) return { sig: null, frontId: null };
    const raw = followupHides.get(sessionId);
    if (raw && typeof raw === 'object') {
      return {
        sig: raw.sig == null ? null : String(raw.sig),
        frontId: raw.frontId == null ? '' : String(raw.frontId),
      };
    }
    return { sig: raw == null ? null : String(raw), frontId: null };
  }

  /** 发送当下记下尾巴和队首。后到的帧不能改这份，否则新答复会把自己的签名藏死。 */
  function rememberFollowupHide(sessionId) {
    if (!sessionId || followupHides.has(sessionId)) return;
    const snap = waitOf(sessionId);
    const front = snap && snap.front;
    followupHides.set(sessionId, {
      sig: assistantTailSig(sessionForView()),
      frontId: front && front.requestId ? String(front.requestId) : '',
    });
  }

  function renderWaitBar() {
    const statusNow = runtimeStatusOf(view);
    const snapNow = waitOf(view);
    const frontNow = snapNow && snapNow.front;
    const hidden = followupHideParts(view);
    const hideNow = lingerMobileFollowupHideRelease({
      sending: followupHiddenFor(view),
      replying: !!(statusNow && statusNow.status === 'replying'),
      armLive: !!sendArmFor(view),
      pendingSend: pendingSends.some((item) => item && item.sessionId === view),
      sig: assistantTailSig(sessionForView()),
      hideSig: hidden.sig,
      hideFrontId: hidden.frontId,
      frontId: frontNow && frontNow.requestId ? String(frontNow.requestId) : '',
      hideSession: followupHiddenFor(view) ? view : null,
      view: view,
    });
    if (hideNow.release) {
      if (hideNow.clearArm && sendArm && sendArm.sessionId === view) sendArm = null;
      clearFollowupHide(view);
    }
    let snap = waitOf(view);
    let front = (snap && snap.front) || null;
    // 状态表已经是等待回复，摘要却还没到（旧帧、或这一拍 sessionFronts 空着）。
    // 先亮等待条。全量帧回来后以它的 front 为准，没有等待再回到「没有等待」。
    if (!front && listKnowsWait(view)) {
      front = { followups: [] };
      snap = { front: front, pendingWaits: [front] };
    }
    const bar = $('wait-bar');
    const input = $('input');
    syncSendEnabled();

    clearInterval(countdownTimer);
    countdownTimer = null;

    const arm = sendArmFor(view);
    if (arm) {
      const frontId = front && String(front.requestId || '');
      if (frontId && frontId !== arm.frontId) {
        sendArm = null;
        clearFollowupHide(view);
      } else {
        if (!frontId) arm.sawClear = true;
        // 只补这一条自己的签名。别的会话已经藏着的推荐留在表里。
        rememberFollowupHide(view);
        bar.hidden = true;
        paintFollowups([]);
        const session = sessionForView();
        const grokBot = lingerMobileSessionIsGrokBot(session);
        input.placeholder = grokBot ? 'Grok Bot 正在回复…' : 'agent 正在回复，发送后排队等它回来';
        renderTurnLive();
        renderOutbox();
        return;
      }
    }

    if (!front) {
      if (followupHiddenFor(view) && followupHides.get(view) == null) clearFollowupHide(view);
      bar.hidden = true;
      // 没有等待也能发：进队列，agent 下次回来时自动发出（发送队列）。
      // Grok Bot：手机 → 电脑 Linger → 本机 CDP（不是手机直连 9333）。
      const status = runtimeStatusOf(view);
      const replying = status?.status === 'replying' && !(turnStopFeedback?.stopped && turnStopMatches(turnStopFeedback));
      const session = sessionForView();
      const grokBot = lingerMobileSessionIsGrokBot(session);
      const cdpUp = grokBot ? lingerMobileGrokBotCdpUp(frame, grokBotStatus) : undefined;
      const running = grokBot ? (grokBotStatus && grokBotStatus.running) : undefined;
      if (grokBot) {
        if (replying) {
          input.placeholder = 'Grok Bot 正在回复…';
        } else if (cdpUp === true) {
          input.placeholder = '发送到 Grok Bot（经电脑端 CDP）…';
        } else if (running === false) {
          input.placeholder = '电脑端 Grok Bot 未运行，发送会尝试启动';
        } else if (cdpUp === false && grokBotStatus && grokBotStatus.cdpEnsuring === true) {
          input.placeholder = '正在连接…（电脑正在冷启动 Bot+CDP）';
        } else if (cdpUp === false) {
          input.placeholder = 'CDP 未开，发送时会冷启动 Grok Bot';
        } else {
          input.placeholder = '发送到 Grok Bot（经电脑端 CDP）…';
        }
      } else if (view && view === automaticExecutionSession) {
        input.placeholder = '任务正在进行，发送将暂停自动执行';
      } else if (replying) {
        input.placeholder = 'agent 正在回复，发送后排队等它回来';
      } else {
        // 上一轮已经结束：这一句会开新一轮，不再假装会进待发队列。
        input.placeholder = '没有等待，发送后开始下一轮';
      }
      paintFollowups(followupTexts(null));
      renderTurnLive();
      renderOutbox();
      return;
    }

    resetStopButton();
    renderTurnLive();
    bar.hidden = false;
    input.placeholder = '回复 agent…';
    renderOutbox();

    const pending = (snap.pendingWaits || []).length;
    const countEl = $('wait-count');
    countEl.hidden = pending <= 1;
    if (pending > 1) countEl.textContent = '排队 ' + (pending - 1);

    const timerEl = $('wait-timer');
    if (front.expiresAt) {
      const tick = () => {
        const left = front.expiresAt - Date.now();
        if (left <= 0) { timerEl.textContent = '即将超时'; return; }
        const m = Math.floor(left / 60000);
        const s = Math.floor((left % 60000) / 1000);
        timerEl.textContent = m + ':' + String(s).padStart(2, '0');
      };
      timerEl.hidden = false;
      tick();
      countdownTimer = setInterval(tick, 1000);
    } else {
      timerEl.hidden = true;
    }

    paintFollowups(followupTexts(front));
    if (followupHiddenHere()) bar.hidden = true;
    if (paintBusyArm()) ensureBusyArmMotion();
  }

  // 回到前台时只重启一次标题里的小 loading；镜像更新不重置动画。
  let turnStatusNeedsKick = false;

  // ---- 停止生成（两步确认：误触成本高） --------------------------------------
  let stopArmedTimer = null;
  let stopArmedSession = null;
  let stopArmedNativeTarget;
  let stopPending = false;
  let stopPendingSession = null;
  let turnStopArmed = null;
  let turnStopTarget = null;
  let turnStopFeedback = null;

  function turnStopMatches(target, userKey) {
    return !!target && target.sessionId === view && target.generation === viewGen
      && target.userKey === (userKey ?? latestUserKey(sessionForView()?.messages || []));
  }

  function stopButtons() {
    return [turnStopButton, $('wait-stop-btn')].filter(Boolean);
  }

  function paintStopButton(btn, text) {
    const label = btn.querySelector('.stop-action-label') || btn;
    if (label.textContent !== text) label.textContent = text;
    const pending = stopPending && stopPendingSession === view;
    btn.setAttribute('aria-busy', String(pending));
    btn.setAttribute('aria-label', pending ? '正在停止当前会话'
      : btn.classList.contains('confirm') ? '确认停止当前会话' : '停止当前会话');
    btn.title = btn.getAttribute('aria-label');
  }

  function resetStopButton() {
    clearTimeout(stopArmedTimer);
    stopArmedTimer = null;
    stopArmedSession = null;
    stopArmedNativeTarget = undefined;
    turnStopArmed = null;
    for (const btn of stopButtons()) {
      btn.classList.remove('confirm');
      paintStopButton(btn, stopPending && stopPendingSession === view ? '停止中…' : '停止');
      btn.disabled = stopPending;
    }
  }

  async function onStopTap(ev) {
    if (!view || stopPending) return;
    const btn = ev && ev.currentTarget ? ev.currentTarget : turnStopButton;
    const fromExecution = btn === turnStopButton;
    if (fromExecution && (btn.disabled || btn.hidden)) return;
    if (!btn.classList.contains('confirm') || stopArmedSession !== view || fromExecution && !turnStopMatches(turnStopArmed)) {
      resetStopButton();
      stopArmedSession = view;
      stopArmedNativeTarget = antigravityStopTarget(view);
      if (fromExecution) {
        turnStopFeedback = null;
        turnStopArmed = { sessionId: view, generation: viewGen, userKey: latestUserKey(sessionForView()?.messages || []) };
      }
      btn.classList.add('confirm');
      paintStopButton(btn, '确认停止？');
      clearTimeout(stopArmedTimer);
      stopArmedTimer = setTimeout(resetStopButton, 4000);
      paintTurnLiveStatus();
      return;
    }
    stopPending = true;
    const sessionId = view;
    stopPendingSession = sessionId;
    const generation = viewGen;
    const target = turnStopArmed;
    const nativeTarget = stopArmedNativeTarget;
    turnStopTarget = fromExecution ? target : null;
    resetStopButton();
    paintStopButton(btn, '停止中…');
    paintTurnLiveStatus();
    let error = '';
    try {
      const res = await api('/api/stop', { sessionId, antigravityStopTarget: nativeTarget });
      if (res.ok) {
        if (res.stopOutcome) {
          if (!res.keepSessionOpen && view === sessionId && viewGen === generation &&
              (!fromExecution || turnStopMatches(target))) backToList();
          showSuccess(stopOutcomeMessage(res));
        } else if (fromExecution) {
          if (turnStopMatches(target)) turnStopFeedback = { ...target, stopped: true };
        } else {
          if (view === sessionId && viewGen === generation) backToList();
          showSuccess('已让 agent 停下');
        }
      } else error = res.error || '未知原因';
    } catch (e) {
      if (!String(e).includes('auth')) error = e?.serverResponse ? e.message : '连不上桌面端';
    } finally {
      const sameTurn = fromExecution && turnStopMatches(target);
      if (error && sameTurn) turnStopFeedback = { ...target, error };
      if (error && !fromExecution) showToast('停止失败：' + error);
      stopPending = false;
      stopPendingSession = null;
      turnStopTarget = null;
      resetStopButton();
      if (sameTurn && turnStopFeedback?.stopped) renderWaitBar();
      else paintTurnLiveStatus();
    }
  }

  // ---- 发送队列（排队中列表：修改、对接、撤回） ----------------------------
  let outboxEdit = null;
  const outboxSnapshots = new Map();
  let preparingOutboxItem = null;

  function outboxUnknown(item) { return !!item && (item.deliveryUnknown === true || item.status === 'unknown'); }
  function outboxSending(item) { return item?.status === 'sending' || item?.status === 'preparing'; }
  function outboxRequestId(item) { return item && (item.requestId || item.deliveryId || item.id); }

  function rememberedOutboxItems(sessionId) {
    return outboxSnapshots.get(sessionId)?.items || [];
  }

  function rememberOutboxItems(sessionId, items, ts = outboxSnapshots.get(sessionId)?.ts || 0) {
    outboxSnapshots.set(sessionId, { items, ts });
  }

  function rememberOutboxFrame(next, stale = false) {
    const counts = next.outboxCounts;
    const ts = Number(next.outboxTs || next.ts) || 0;
    if (counts && !stale) {
      for (const [id, cached] of outboxSnapshots) {
        if (id !== view && !counts[id] && cached.ts <= ts) outboxSnapshots.delete(id);
      }
    }
    if (!view) return false;
    const scoped = (next.outboxSessionId || next.viewSessionId) === view && Array.isArray(next.outbox);
    if (!scoped && (stale || !counts || counts[view])) return false;
    const cached = outboxSnapshots.get(view);
    if (ts && cached?.ts > ts) return false;
    // A slow detail response can still fill in bodies omitted by a newer list.
    // It cannot replace a newer queue or contradict the current count.
    if (stale && (cached?.ts >= ts || Number(frame?.outboxCounts?.[view] || 0) !== next.outbox.length)) return false;
    rememberOutboxItems(view, scoped ? next.outbox : [], ts);
    return true;
  }

  function refreshCountedOutbox() {
    if (view && frame?.outboxCounts?.[view] > 0 && stateProbeInFlight?.outboxView !== view) probeState(true);
  }

  function rememberQueuedReply(sessionId, item, receipt) {
    const cached = outboxSnapshots.get(sessionId);
    const ts = Number(receipt.outboxTs) || 0;
    const emptyAt = frame?.outboxCounts && !frame.outboxCounts[sessionId] ? Number(frame.outboxTs || frame.ts) : 0;
    if (ts && (cached?.ts > ts || emptyAt > ts)) return;
    const items = rememberedOutboxItems(sessionId);
    const known = items.some(row => row.id === item.id || outboxRequestId(row) === item.requestId);
    const rows = items.slice();
    if (!known) {
      const position = Number(receipt.position) || rows.length + 1;
      // A count-only frame may still be missing the predecessors of this ACK.
      if (position > rows.length + 1) item.position = position;
      rows.splice(position - 1, 0, item);
    }
    rememberOutboxItems(sessionId, rows, ts || cached?.ts || 0);
  }

  function outboxItems() {
    const items = rememberedOutboxItems(view);
    const local = pendingSends.filter(item => item.sessionId === view && item.queued &&
      !items.some(row => outboxRequestId(row) === item.requestId));
    const rows = items.concat(local.map(item => ({id:item.id, requestId:item.requestId,
      text:item.queueText, imageCount:item.imageCount, ts:item.ts, status:'sending'})));
    if (preparingOutboxItem && preparingOutboxItem.sessionId === view) rows.push(preparingOutboxItem);
    return rows;
  }


  function outboxWaiting() {
    return !lifecycleBlocked() && !rememberedOutboxItems(view)[0]?.lifecycleHeld && !!waitOf(view)?.front && !(rememberedOutboxItems(view)[0]?.position > 1);
  }

  async function startOutboxEdit(item) {
    item = outboxItems().find(row => row.id === item.id);
    if (!item || outboxUnknown(item) || outboxSending(item)) return;
    const sessionId = view;
    const editing = { id: item.id, sessionId, draft: item.text || '' };
    outboxEdit = editing;
    const box = $('outbox');
    if (box) delete box.dataset.sig;
    renderOutbox();
    try {
      const res = await api('/api/outbox/hold', { sessionId, id: item.id });
      if (outboxEdit !== editing) return;
      if (!res.holding) {
        outboxEdit = null;
        if (box) delete box.dataset.sig;
        renderOutbox();
        showToast('这条已经发出去了');
      }
    } catch (e) {
      if (outboxEdit !== editing) return;
      outboxEdit = null;
      if (box) delete box.dataset.sig;
      renderOutbox();
      if (view === sessionId) requestViewFrame(sessionId);
      if (!String(e).includes('auth')) showToast(e.serverResponse ? e.message : '暂时改不了：连不上桌面端');
    }
  }

  async function cancelOutboxEdit() {
    const editing = outboxEdit;
    outboxEdit = null;
    const box = $('outbox');
    if (box) delete box.dataset.sig;
    renderOutbox();
    if (!editing) return;
    try {
      await api('/api/outbox/release', { sessionId: editing.sessionId || view, id: editing.id });
    } catch (e) { /* 松开失败也先回到原文 */ }
  }

  async function saveOutboxEdit(dock) {
    const editing = outboxEdit;
    if (!editing) return;
    const sessionId = editing.sessionId || view;
    if (sessionId !== view) return;
    const text = editing.draft.trim();
    const rowNow = outboxItems().find((it) => it.id === editing.id);
    if (!rowNow || outboxUnknown(rowNow) || outboxSending(rowNow)) { outboxEdit = null; renderOutbox(); showToast('投递状态已变化，暂不能修改'); return; }
    if (!text && !(rowNow.imageCount > 0)) return;
    try {
      const res = await api('/api/outbox/update', {
        sessionId, id: editing.id, text, flush: !!dock,
      });
      if (!res.updated) {
        showToast('这条已经发出去了');
      }
      if (outboxEdit === editing) outboxEdit = null;
      if (view === sessionId) await requestViewFrame(sessionId);
      const box = $('outbox');
      if (box) delete box.dataset.sig;
      renderOutbox();
    } catch (e) {
      if (view === sessionId) requestViewFrame(sessionId);
      if (!String(e).includes('auth')) showToast(e.serverResponse ? e.message : '保存失败：连不上桌面端');
    }
  }

  async function dockOutboxHead() {
    const sessionId = view;
    const head = outboxItems()[0];
    if (!head || outboxUnknown(head) || outboxSending(head)) return;
    try {
      const res = await api('/api/outbox/flush', { sessionId });
      if (!res.delivered) showToast('当前没有可对接的等待');
      else {
        const before = rememberedOutboxItems(sessionId);
        const remaining = before.filter(item => !(item.id === head.id && outboxRequestId(item) === outboxRequestId(head)));
        if (remaining.length !== before.length) {
          rememberOutboxItems(sessionId, remaining);
          if (frame?.outboxCounts?.[sessionId]) frame.outboxCounts[sessionId]--;
        }
        if (view === sessionId) renderOutbox();
      }
      if (view === sessionId) await requestViewFrame(sessionId);
    } catch (e) {
      if (view === sessionId) requestViewFrame(sessionId);
      if (!String(e).includes('auth')) showToast(e.serverResponse ? e.message : '对接失败：连不上桌面端');
    }
  }

  function renderOutbox() {
    const box = $('outbox');
    const items = outboxItems();
    for (const item of items.filter(outboxUnknown)) {
      const requestId = outboxRequestId(item);
      if (requestId && !replyDeliveries.has(requestId)) {
        replyDeliveries.set(requestId, { requestId, sessionId: view, stage: 'sending', createdAt: item.ts, text: item.text, caption: outboxCaption(item) });
      }
    }
    renderReplyDeliveries();
    if (outboxEdit && (outboxEdit.sessionId !== view || !items.some((it) => it.id === outboxEdit.id && !outboxUnknown(it) && !outboxSending(it)))) outboxEdit = null;
    const preparing = preparingOutboxItem?.sessionId === view ? 1 : 0;
    const count = Math.max(items.length, ...items.map(item => item.position || 0), (Number(frame?.outboxCounts?.[view]) || 0) + preparing);
    if (!view || count === 0) {
      box.hidden = true;
      box.replaceChildren();
      delete box.dataset.sig;
      return;
    }
    const waiting = outboxWaiting();
    const editingId = outboxEdit ? outboxEdit.id : '';
    const sig = items.map((it) => it.id + ':' + it.text + ':' + (it.imageCount || 0) + ':' + it.status + ':' + !!it.lifecycleHeld + ':' + (it.position || '') + ':' + outboxUnknown(it) + ':' + outboxRequestId(it) + (it.id === editingId ? '*' : '')).join('\n')
      + (waiting ? '|w' : '|') + view + '|' + count + '|' + chatgptLifecycleUi?.status(lifecycleSession());
    if (box.dataset.sig === sig && box.childElementCount) return;
    box.dataset.sig = sig;
    box.hidden = false;
    const head = box.querySelector('.outbox-head') || document.createElement('div');
    head.className = 'outbox-head';
    head.textContent = outboxUnknown(items[0]) ? '等待桌面确认' : items[0]?.lifecycleHeld || lifecycleBlocked() ? '待发内容已暂停' : '排队中 ' + count + ' 条 · ' +
      (count > items.length ? '正在读取消息…' : waiting ? '可改完再对接到当前等待' : 'agent 回来时按顺序自动发出');
    const editingRow = outboxEdit && Array.from(box.children).find(row => row._lingerOutboxEdit === outboxEdit);
    const rows = items.map((item, index) => {
      const row = (item.id === editingId && editingRow) || outboxRow(item, index, waiting);
      if (item.id === editingId && outboxEdit) {
        row.querySelector('.outbox-seq').textContent = String(item.position || index + 1);
        const area = row.querySelector('textarea');
        area.required = !(item.imageCount > 0);
        const save = row.querySelector('.outbox-save');
        save.textContent = waiting && index === 0 ? '保存并对接' : '保存';
        save.disabled = area.required && !area.value.trim();
      }
      return row;
    });
    const children = [head, ...rows], keep = new Set(children);
    // Keep the live textarea attached: detaching then refocusing closes phone
    // keyboards and loses IME composition, selection ranges and editor scroll.
    for (const node of Array.from(box.children)) if (!keep.has(node)) node.remove();
    let cursor = box.firstChild;
    for (const node of children) {
      if (node === cursor) cursor = cursor.nextSibling;
      else box.insertBefore(node, cursor);
    }
  }

  function outboxRow(item, index, waiting) {
    const sessionId = view;
    const unknown = outboxUnknown(item);
    const inFlight = outboxSending(item);
    const row = document.createElement('div');
    row.className = 'outbox-item';
    row.dataset.outboxId = item.id;
    const seq = document.createElement('span');
    seq.className = 'outbox-seq';
    seq.textContent = String(item.position || index + 1);
    if (outboxEdit && outboxEdit.id === item.id) {
      row._lingerOutboxEdit = outboxEdit;
      row.classList.add('is-editing');
      const edit = document.createElement('div');
      edit.className = 'outbox-edit';
      const area = document.createElement('textarea');
      area.value = outboxEdit.draft;
      const actions = document.createElement('div');
      actions.className = 'outbox-actions';
      const cancel = document.createElement('button');
      cancel.type = 'button';
      cancel.className = 'outbox-remove';
      cancel.textContent = '取消';
      cancel.addEventListener('click', cancelOutboxEdit);
      const save = document.createElement('button');
      save.type = 'button';
      save.className = 'outbox-save';
      area.addEventListener('input', () => {
        if (outboxEdit && outboxEdit.id === item.id) outboxEdit.draft = area.value;
        save.disabled = area.required && !area.value.trim();
      });
      save.addEventListener('click', () => saveOutboxEdit(outboxWaiting() && outboxItems()[0]?.id === item.id));
      actions.append(cancel, save);
      edit.append(area, actions);
      row.append(seq, edit);
      return row;
    }
    const text = document.createElement('span');
    text.className = 'outbox-text';
    const prefix = item.status === 'preparing' ? '[保存中] ' : inFlight ? '[投递中] ' : '';
    text.textContent = prefix + outboxCaption(item);
    const edit = document.createElement('button');
    edit.type = 'button';
    edit.className = 'outbox-remove';
    edit.textContent = '修改';
    edit.disabled = inFlight;
    edit.addEventListener('click', () => startOutboxEdit(item));
    const remove = document.createElement('button');
    remove.type = 'button';
    remove.className = 'outbox-remove';
    remove.textContent = unknown ? '移除记录' : '撤回';
    remove.disabled = inFlight;
    remove.addEventListener('click', async () => {
      remove.disabled = true;
      try {
        const res = await api('/api/outbox/remove', { sessionId, id: item.id });
        if (!res.removed) showToast('这条已经发出去了');
        else if (outboxEdit && outboxEdit.id === item.id) outboxEdit = null;
      } catch (e) {
        remove.disabled = false;
        if (!String(e).includes('auth')) showToast('撤回失败：连不上桌面端');
      }
    });
    row.append(seq, text);
    if (!unknown) row.append(edit);
    row.append(remove);
    if (item.lifecycleHeld && !unknown && !inFlight) {
      const session = lifecycleSession();
      const deleted = session?.chatgptLifecycle?.state === 'deleted';
      if (deleted || !lifecycleBlocked() && index === 0) {
        const action = document.createElement('button');
        action.type = 'button';
        action.className = 'outbox-save';
        action.textContent = deleted ? '带此草稿新建' : '手动发送';
        action.addEventListener('click', async () => {
          action.disabled = true;
          try {
            const result = await api('/api/outbox/lifecycle', {
              sessionId, id: item.id, deliveryId: outboxRequestId(item), action: deleted ? 'draft' : 'resume',
            });
            if (result.ok !== true) throw Error(result.error);
            if (view === sessionId && deleted) await openLifecycleDraft(session, result);
            if (view === sessionId && !deleted) await requestViewFrame(sessionId);
          } catch (error) { showToast(error.message || '待发内容暂时无法处理'); }
          finally { action.disabled = false; }
        });
        row.append(action);
      }
    }
    if (waiting && !item.lifecycleHeld && index === 0 && !unknown && !inFlight) {
      const dock = document.createElement('button');
      dock.type = 'button';
      dock.className = 'outbox-save';
      dock.textContent = '对接';
      dock.addEventListener('click', dockOutboxHead);
      row.append(dock);
    }
    return row;
  }

  // ---- 发送 ---------------------------------------------------------------
  function fillResendButton(btn, mine) {
    btn.classList.toggle('is-busy', mine);
    btn.disabled = sendBlockedInView() || !!resendBusyId || !!btn.closest('.msg-pending, .msg-image-preview, .msg-empty');
    btn.setAttribute('aria-busy', mine ? 'true' : 'false');
    btn.setAttribute('aria-label', mine ? '正在重发' : '重发');
    if (mine) {
      if (!btn.querySelector('.spinner')) {
        const spin = document.createElement('span');
        spin.className = 'spinner';
        spin.setAttribute('aria-hidden', 'true');
        btn.replaceChildren(spin);
      }
      return;
    }
    if (btn.querySelector('.spinner') || btn.textContent !== '重发') {
      btn.replaceChildren(document.createTextNode('重发'));
    }
  }

  function paintResendBusy() {
    document.querySelectorAll('.msg-resend').forEach((btn) => {
      const wrap = btn.closest('.msg-user');
      const id = wrap && wrap.dataset.msgId;
      fillResendButton(btn, !!(resendBusyId && id === resendBusyId));
    });
  }

  function sendingInView() {
    return sending || firstRepliesInFlight.has(view);
  }

  function modelSavingInView() {
    return chatgptModelSaves.has(view) || (sessionModelBusy && sessionModelSavingId === view);
  }

  function sendBlockedInView() {
    return !view || lifecycleBlocked() || sendingInView() || modelSavingInView() || $('input').disabled;
  }

  function setSending(on) {
    sending = !!on;
    syncSendEnabled();
  }

  function messageInView(id) {
    const session = sessionForView();
    return ((session && session.messages) || []).find((m) => m.id === id) || null;
  }

  async function copyText(text) {
    if (navigator.clipboard && window.isSecureContext) {
      try {
        await navigator.clipboard.writeText(text);
        return true;
      } catch { /* 局域网 HTTP 或不授权：走下面的 execCommand */ }
    }
    const ta = document.createElement('textarea');
    ta.value = text;
    ta.setAttribute('readonly', '');
    ta.style.position = 'fixed';
    ta.style.left = '-9999px';
    ta.style.top = '0';
    document.body.appendChild(ta);
    ta.focus();
    ta.select();
    let ok = false;
    try { ok = document.execCommand('copy'); } catch { ok = false; }
    ta.remove();
    return ok;
  }

  function copyHtmlViaSelection(html) {
    const host = document.createElement('div');
    host.setAttribute('contenteditable', 'true');
    host.setAttribute('aria-hidden', 'true');
    host.style.cssText = 'position:fixed;left:0;top:0;width:1px;height:1px;opacity:0;overflow:hidden;pointer-events:none;';
    host.innerHTML = html;
    document.body.appendChild(host);
    const sel = window.getSelection();
    const prev = sel && sel.rangeCount ? sel.getRangeAt(0).cloneRange() : null;
    const range = document.createRange();
    range.selectNodeContents(host);
    sel.removeAllRanges();
    sel.addRange(range);
    let ok = false;
    try { ok = document.execCommand('copy'); } catch { ok = false; }
    sel.removeAllRanges();
    if (prev && sel) sel.addRange(prev);
    host.remove();
    return ok;
  }

  async function copyRich(payload) {
    const html = '<meta charset="utf-8"><div>' + payload.html + '</div>';
    if (payload.images.length && navigator.clipboard && window.ClipboardItem && window.isSecureContext) {
      try {
        await navigator.clipboard.write([new ClipboardItem({
          'text/plain': new Blob([payload.plain], { type: 'text/plain' }),
          'text/html': new Blob([html], { type: 'text/html' })
        })]);
        return true;
      } catch { /* 走选区复制 */ }
    }
    if (payload.images.length && copyHtmlViaSelection(html)) return true;
    if (payload.plain) return copyText(payload.plain);
    return false;
  }

  async function copyUserMessage(id, target) {
    if (target?.getAttribute('aria-busy') === 'true') return;
    const m = messageInView(id);
    if (m?.imagePreviewCount > 0) return;
    const pending = m ? null : pendingSends.find(item => item.sessionId === view && item.id === id && !item.queued);
    const body = m?.role === 'user' ? m.body : pending?.text;
    if (body == null) return;
    const payload = lingerMobileMessageCopyPayload(body);
    if (!payload.plain && !payload.images.length) return;
    const reset = window.lingerInteractions?.feedback(target, 'pending');
    let ok = false;
    try { ok = await copyRich(payload); } catch { /* Clipboard rejection becomes inspectable feedback. */ } finally { reset?.(); }
    if (ok) window.lingerInteractions?.feedback(target, 'success', { message: '消息已复制' });
    else showToast('复制失败，请长按选择', { tone: 'error', target });
  }

  async function resendUserMessage(id) {
    if (sendBlockedInView() || (resendBusyId && resendBusyId !== id)) return;
    const m = messageInView(id);
    if (!m || m.role !== 'user' || m.imagePreviewCount > 0) return;
    const images = [];
    const text = lingerMobileNormalizeBody(m.body).replace(
      /^[\t ]*!\[([^\]\n]*)\]\(data:(image\/[\w.+-]+);base64,([A-Za-z0-9+/=\t ]+)\)[\t ]*$/gm,
      (line, name, mime, data) => {
        const mimeType = mime.toLowerCase();
        if (!ATTACH_TYPES[mimeType]) return line;
        images.push({ name: name || 'image', mimeType, data: data.replace(/[\t ]/g, '') });
        return '';
      },
    ).trim();
    if (!text && !images.length) return;
    resendBusyId = id;
    paintResendBusy();
    try {
      await sendText(text, { clearInput: false, waitFrame: true, images });
    } finally {
      if (resendBusyId === id) resendBusyId = '';
      paintResendBusy();
    }
  }

  function knownUserMessageIds(sessionId, allRoles = false) {
    const ids = [];
    const session = sessionId === view ? sessionForView() : (sessionCache.get(sessionId) || null);
    for (const m of (session && session.messages) || []) {
      if (m && (allRoles || m.role === 'user') && m.id) ids.push(String(m.id));
    }
    const box = $('messages');
    if (box && sessionId === view) {
      for (const el of box.children) {
        if (el.dataset?.msgId && !el.classList.contains('msg-pending') &&
            (allRoles || el.classList.contains('msg-user'))) ids.push(el.dataset.msgId);
      }
    }
    return [...new Set(ids)];
  }

  function appendPendingNode(box, item, fromRect) {
    const node = messageNode({ id: item.id, role: 'user', body: item.text, ts: item.ts, requestId: item.requestId, pending: true }, !!item.firstPreview);
    node.classList.add('msg-pending', 'msg-send');
    node.querySelector('.msg-resend').disabled = true;
    node.dataset.localId = item.id;
    node.dataset.sessionId = item.sessionId;
    node.dataset.pendingText = item.text;
    node.dataset.knownIds = item.knownIds.join('\u0001');
    node.dataset.knownMessageIds = (item.knownMessageIds || item.knownIds).join('\u0001');
    tagMessage(node, item.id, { role: 'user', body: item.text, ts: item.ts });
    placePendingNode(box, node);
    playSendIntoThread(node, fromRect);
    return node;
  }

  function playSendIntoThread(node, fromRect) {
    restoreChatPosition();
    observeChatPosition();
    const reduce = window.matchMedia && matchMedia('(prefers-reduced-motion: reduce)').matches;
    const bubble = node.querySelector('.bubble');
    const to = bubble ? bubble.getBoundingClientRect() : node.getBoundingClientRect();
    const viewport = $('messages').getBoundingClientRect();
    if (reduce || !fromRect || !fromRect.width || !to.width || to.top >= viewport.bottom || to.bottom <= viewport.top) {
      node.classList.add('msg-settled');
      return;
    }
    const dx = (fromRect.right - to.right);
    const dy = fromRect.top - to.top;
    const scale = Math.min(1.12, Math.max(0.92, fromRect.width / to.width));
    node.style.transformOrigin = '100% 0';
    node.style.transform = 'translate(' + dx + 'px,' + dy + 'px) scale(' + scale + ')';
    node.style.opacity = '0.72';
    requestAnimationFrame(() => {
      requestAnimationFrame(() => {
        if (!node.isConnected) return;
        node.style.transition = 'transform .46s cubic-bezier(.16,1,.3,1), opacity .22s ease';
        node.style.transform = 'none';
        node.style.opacity = '1';
      });
    });
    let settled = false;
    const done = (ev) => {
      if (settled) return;
      if (ev && ev.propertyName && ev.propertyName !== 'transform') return;
      settled = true;
      node.style.transition = '';
      node.style.transform = '';
      node.style.opacity = '';
      node.classList.add('msg-settled');
      node.removeEventListener('transitionend', done);
    };
    node.addEventListener('transitionend', done);
    setTimeout(done, 700);
  }

  function ensurePendingMounted(box) {
    if (!view || !box) return;
    for (const item of pendingSends) {
      if (item.sessionId !== view) continue;
      if (item.queued && !item.requestId) continue;
      if (box.querySelector('[data-local-id="' + item.id + '"]')) continue;
      appendPendingNode(box, item, null);
    }
  }

  const ATTACH_TYPES = {
    'image/png': 'png',
    'image/jpeg': 'jpg',
    'image/jpg': 'jpg',
    'image/gif': 'gif',
    'image/webp': 'webp',
    'image/bmp': 'bmp',
    'image/tiff': 'tiff',
    'image/x-tiff': 'tiff',
  };
  const ATTACH_MAX = 8;
  let composerImages = [];
  let composerReview = null;
  // 聊天页只有一个输入框。草稿按 sessionId 分开，切到别的会话（含 Grok Bot ↔ Grok）时换进换出。
  const composerDrafts = new Map(context.initialDrafts);
  let imageJobs = 0, imageBatchGeneration = 0;

  function fitComposerInput(input) {
    if (!input) return;
    $('chat-screen').classList.toggle('has-draft', !!input.value.trim());
    input.style.height = 'auto';
    if (input.value) input.style.height = Math.min(input.scrollHeight, 120) + 'px';
    // A multiline draft can move the anchor before ResizeObserver runs.
    placeSessionModelSheet();
  }

  function busyAutoOf() {
    return (frame && frame.busyAuto) || null;
  }

  function busyPendingIds() {
    const pending = busyAutoOf() && busyAutoOf().pending;
    const ids = new Set();
    if (!Array.isArray(pending)) return ids;
    for (const item of pending) {
      if (item && item.sessionId) ids.add(item.sessionId);
    }
    return ids;
  }

  const busyArmCirc = 2 * Math.PI * 15;
  let busyArmRaf = 0;
  let busyArmDismissed = '';
  let busyArmSkipping = false;
  let busyArmWhole = '';
  let busyApplyGen = 0;
  const busyOperationOwners=new Map();context.automationTransitions=new Map();

  function busyArmItem() {
    const auto = busyAutoOf();
    const list = auto && auto.pending;
    if (!view || !Array.isArray(list)) return null;
    for (const item of list) {
      if (item && item.sessionId === view) return item;
    }
    return null;
  }

  function sessionBusy(sessionId) {
    const auto = busyAutoOf();
    const sessions = auto && auto.sessions;
    if (!sessionId || !sessions || !Object.prototype.hasOwnProperty.call(sessions, sessionId)) return null;
    return sessions[sessionId];
  }

  function sessionBusyView() {
    const entry = sessionBusy(view);
    if (entry) return entry;
    const auto = busyAutoOf() || {};
    return { enabled: false, minutes: 0, note: auto.note || '', delayMs: 2000, maxCount: 3 };
  }

  function busyMaxCount(entry) {
    if (!entry || entry.maxCount == null || entry.maxCount === '') return 3;
    const n = Number(entry.maxCount);
    if (!Number.isFinite(n) || n < 0) return 3;
    if (n === 0) return 0;
    return Math.min(99, Math.floor(n));
  }

  function busyMaxDraft() {
    const input = $('busy-max');
    if (input && String(input.value).trim() !== '') {
      const n = Math.floor(Number(input.value));
      if (!Number.isFinite(n)) return busyMaxCount(sessionBusy(view));
      return n < 1 ? 0 : Math.min(99, n);
    }
    return busyMaxCount(sessionBusy(view));
  }

  function busyCapWords(entry) {
    return busyMaxCount(entry) === 0 ? '不限' : '上限 ' + busyMaxCount(entry);
  }

  function busyUsedCount(sessionId) {
    const auto = busyAutoOf();
    const raw = auto && auto.sent && auto.sent[sessionId] && Number(auto.sent[sessionId].used);
    if (!Number.isFinite(raw) || raw < 0) return 0;
    return Math.floor(raw);
  }

  function busyUsedWords(sessionId) {
    return '已用 ' + busyUsedCount(sessionId) + ' / ' + busyCapWords(sessionBusy(sessionId));
  }

  function busyArmDelayMs() {
    const entry = sessionBusy(view);
    const raw = entry ? entry.delayMs : 2000;
    const n = Number(raw);
    if (!Number.isFinite(n) || n < 0) return 2000;
    return Math.min(60000, n);
  }

  function busyDelaySeconds() {
    return Math.round(busyArmDelayMs() / 1000);
  }

  function remainWords(left) {
    const sec = Math.ceil(Math.max(0, left) / 1000);
    const h = Math.floor(sec / 3600);
    const m = Math.floor((sec % 3600) / 60);
    const s = sec % 60;
    const parts = [];
    if (h) parts.push(h + ' 小时');
    if (m) parts.push(m + ' 分');
    if (s || !parts.length) parts.push(s + ' 秒');
    return parts.join(' ');
  }

  function remainCompact(left) {
    const sec = Math.ceil(Math.max(0, left) / 1000);
    const h = Math.floor(sec / 3600);
    const m = Math.floor((sec % 3600) / 60);
    const s = sec % 60;
    const pad = (n) => (n < 10 ? '0' : '') + n;
    if (h > 0) return h + ':' + pad(m) + ':' + pad(s);
    return m + ':' + pad(s);
  }

  function endClock(until) {
    const d = new Date(until);
    const pad = (n) => (n < 10 ? '0' : '') + n;
    return pad(d.getHours()) + ':' + pad(d.getMinutes()) + ':' + pad(d.getSeconds());
  }

  function busyWindowText(entry, now) {
    if (!entry || entry.enabled !== true) {
      return { on: false, label: '自动回复', tip: '只给当前这场设置', status: '这场未开启' };
    }
    const until = Number(entry.untilMs) || 0;
    if (until <= 0) {
      return { on: true, label: '自动回复', tip: '这场已开启，直到关掉', status: '这场已开启，直到关掉。' };
    }
    const left = until - now;
    if (left <= 0) {
      return { on: true, label: '自动回复', tip: '这场已到时，正在停用', status: '这场已到时，正在停用。' };
    }
    const words = remainWords(left);
    const clock = endClock(until);
    return {
      on: true,
      label: '自动回复 ' + remainCompact(left),
      tip: '还剩 ' + words + '，' + clock + ' 结束',
      status: '这场已开启，还剩 ' + words + '，' + clock + ' 结束。',
    };
  }

  function paintBusyMaxField(n) {
    const input = $('busy-max');
    if (input && document.activeElement !== input) {
      input.value = n === 0 ? '' : String(n);
      input.placeholder = n === 0 ? '不限' : '';
    }
    const none = $('busy-max-none');
    if (none) none.classList.toggle('on', n === 0);
  }

  function writeLocalBusyMax(n) {
    if (!frame || !view) return;
    if (!frame.busyAuto) frame.busyAuto = { sessions: {}, sent: {}, pending: [] };
    if (!frame.busyAuto.sessions) frame.busyAuto.sessions = {};
    if (!frame.busyAuto.sessions[view]) {
      frame.busyAuto.sessions[view] = { enabled: false, minutes: 0, untilMs: 0, note: '', delayMs: 2000 };
    }
    frame.busyAuto.sessions[view].maxCount = n;
  }

  function saveBusyMax(count) {
    if (count == null || String(count).trim() === '') {
      paintBusyMaxField(busyMaxCount(sessionBusy(view)));
      return;
    }
    let n = Math.floor(Number(count));
    if (!Number.isFinite(n)) {
      paintBusyMaxField(busyMaxCount(sessionBusy(view)));
      return;
    }
    if (n < 1) n = 0;
    if (n > 99) n = 99;
    paintBusyMaxField(n);
    if (n === busyMaxCount(sessionBusy(view))) return;
    writeLocalBusyMax(n);
    postBusy({ maxCount: n });
  }

  function saveBusyDelay(seconds) {
    let n = Math.floor(Number(seconds));
    if (!Number.isFinite(n)) n = 2;
    if (n < 0) n = 0;
    if (n > 60) n = 60;
    const input = $('busy-delay');
    if (input) input.value = String(n);
    if (n === busyDelaySeconds()) return;
    postBusy({ delaySeconds: n });
  }

  function stopBusyArmMotion() {
    if (!busyArmRaf) return;
    cancelAnimationFrame(busyArmRaf);
    busyArmRaf = 0;
  }

  function ensureBusyArmMotion() {
    if (busyArmRaf) return;
    busyArmRaf = requestAnimationFrame(() => {
      busyArmRaf = 0;
      if (paintBusyArm()) ensureBusyArmMotion();
    });
  }

  function paintBusyArm() {
    const node = $('busy-arm');
    if (!node) return false;
    let item = busyArmItem();
    if (item && busyArmDismissed && item.requestId === busyArmDismissed) item = null;
    if (busyArmDismissed && (!busyArmItem() || busyArmItem().requestId !== busyArmDismissed)) {
      busyArmDismissed = '';
    }
    if (!item) {
      node.hidden = true;
      stopBusyArmMotion();
      return false;
    }
    const leftMs = Math.max(0, Number(item.fireAt) - Date.now());
    const span = busyArmDelayMs();
    const ratio = span <= 0 ? 0 : Math.max(0, Math.min(1, leftMs / span));
    const leftSec = leftMs / 1000;
    const sending = leftMs <= 0;
    const secs = $('busy-arm-secs');
    const label = $('busy-arm-label');
    const note = $('busy-arm-note');
    const arc = $('busy-arm-arc');
    const fill = $('busy-arm-fill');
    const skip = $('busy-arm-skip');
    if (secs) secs.textContent = sending ? '' : leftSec.toFixed(1);
    if (label) label.textContent = sending ? '正在发送…' : ' 秒后自动回复';
    const noteEntry = sessionBusy(view);
    const noteText = String((noteEntry && noteEntry.note) || '').trim();
    if (note) {
      note.hidden = !noteText;
      note.textContent = noteText;
    }
    if (arc) {
      arc.style.strokeDasharray = busyArmCirc.toFixed(2);
      arc.style.strokeDashoffset = (busyArmCirc * (1 - ratio)).toFixed(2);
    }
    if (fill) fill.style.transform = 'scaleX(' + ratio + ')';
    if (skip) skip.disabled = busyArmSkipping || sending;
    node.hidden = false;
    node.dataset.requestId = item.requestId || '';
    const whole = sending ? '' : String(Math.ceil(leftSec));
    if (secs && whole && whole !== busyArmWhole) {
      busyArmWhole = whole;
      const reduce = window.matchMedia && matchMedia('(prefers-reduced-motion: reduce)').matches;
      if (!reduce) {
        secs.classList.remove('is-tick');
        void secs.offsetWidth;
        secs.classList.add('is-tick');
      }
    }
    if (sending) busyArmWhole = '';
    return true;
  }

  async function skipBusyArm() {
    const item = busyArmItem();
    if (!item || busyArmSkipping) return;
    busyArmSkipping = true;
    busyArmDismissed = item.requestId || '';
    paintBusyArm();
    try {
      const res = await api('/api/busy-auto', {
        sessionId: item.sessionId,
        skipRequestId: item.requestId,
      });
      if (res && res.busyAuto && frame) frame.busyAuto = res.busyAuto;
    } catch (e) {
      busyArmDismissed = '';
      if (!String(e).includes('auth')) showToast('这次没取消掉');
    } finally {
      busyArmSkipping = false;
      if (paintBusyArm()) ensureBusyArmMotion();
    }
  }

  function busyRowMarks(sessionId) {
    const auto = busyAutoOf();
    if (!auto) return '';
    const entry = sessionBusy(sessionId);
    const used = auto.sent && auto.sent[sessionId] && Number(auto.sent[sessionId].used);
    const parts = [];
    if (entry && entry.enabled) {
      const until = Number(entry.untilMs) || 0;
      const left = until - Date.now();
      parts.push(until > 0 && left > 0 ? '自动回复 ' + remainCompact(left) : '自动回复');
    }
    if (busyPendingIds().has(sessionId)) parts.push('会代回');
    if (used > 0) {
      const cap = entry ? busyMaxCount(entry) : 0;
      parts.push(!entry ? '代回 ' + used : cap === 0 ? '代回 ' + used + '/不限' : '代回 ' + used + '/' + cap);
    }
    return parts.join(' ');
  }

  const busyDraftReported = new Map();
  const busyDraftGen = new Map();
  const busyDraftPending = new Map();

  function composerDraftOn(sessionId) {
    const draft = composerDrafts.get(sessionId);
    if (!draft) return false;
    const text = draft.text ? String(draft.text).trim() : '';
    return !!(text || draft.images?.length || draft.review);
  }

  function reportBusyDraft(sessionId) {
    if (!sessionId) return;
    const on = composerDraftOn(sessionId);
    // Only one presence report per session may be in flight. Every input
    // event otherwise repeats it until a slow relay response is acknowledged.
    if (busyDraftReported.get(sessionId) === on || busyDraftPending.has(sessionId)) return;
    const gen = (busyDraftGen.get(sessionId) || 0) + 1;
    busyDraftGen.set(sessionId, gen);
    busyDraftPending.set(sessionId, gen);
    api('/api/busy-auto', { draftSessionId: sessionId, draft: on, draftSeq: gen }, { background: true }).then((res) => {
      if (busyDraftGen.get(sessionId) !== gen) return;
      if (!res || res.ok === false) {
        busyDraftReported.delete(sessionId);
        return;
      }
      const settled = lingerMobileAcceptBusyDraftReport(
        busyDraftGen.get(sessionId), gen, on, composerDraftOn(sessionId));
      if (!settled) return;
      busyDraftReported.set(sessionId, settled.reported);
    }).catch(() => {
      if (busyDraftGen.get(sessionId) !== gen) return;
      busyDraftReported.delete(sessionId);
    }).finally(() => {
      if (busyDraftPending.get(sessionId) !== gen) return;
      busyDraftPending.delete(sessionId);
      // Reconcile edits/clears made during the request, in order. A failure
      // waits for the next edit instead of starting a retry storm.
      if (busyDraftReported.has(sessionId) && busyDraftReported.get(sessionId) !== composerDraftOn(sessionId)) {
        reportBusyDraft(sessionId);
      }
    });
  }

  function paintBusySheet() {
    if(context.chatAutomation?.renderReplySettings?.())return;
    const auto = sessionBusyView();
    const note = $('busy-note');
    if (note && document.activeElement !== note) {
      note.value = auto.note || '';
    }
    const delay = $('busy-delay');
    if (delay && document.activeElement !== delay) {
      delay.value = String(busyDelaySeconds());
    }
    const max = $('busy-max');
    const cap = busyMaxCount(auto);
    if (max && document.activeElement !== max) {
      max.value = cap === 0 ? '' : String(cap);
      max.placeholder = cap === 0 ? '不限' : '';
    }
    const none = $('busy-max-none');
    if (none) none.classList.toggle('on', cap === 0);
    document.querySelectorAll('#busy-sheet [data-minutes]').forEach((el) => {
      const picked = String(Number(auto.minutes) || 0);
      el.classList.toggle('on', context.automationMode?.()!=='goal' && !!auto.enabled && el.getAttribute('data-minutes') === picked);
    });
    const off = $('busy-off');
    if (off) off.hidden = !auto.enabled||context.automationMode?.()==='goal';
    const status = $('busy-status');
    if (status) {
      const executionMode=context.automationMode?.();const base = executionMode==='goal'?'正在按目标执行。选择时长可切换为自动回复。':busyWindowText(view ? sessionBusy(view) : null, Date.now()).status;
      status.textContent = view ? base.replace(/。$/, '') + '。' + busyUsedWords(view) + '。' : base;
    }
  }

  function paintBusyBadges() {
    document.querySelectorAll('.session-item[data-session-id]').forEach((row) => {
      const badge = row.querySelector('.busy-count');
      if (!badge) return;
      const text = busyRowMarks(row.getAttribute('data-session-id'));
      if (text && badge.textContent !== text) badge.textContent = text;
    });
  }

  function renderBusyChrome() {
    context.chatAutomation?.refreshState();
    const face = busyWindowText(view ? sessionBusy(view) : null, Date.now());
    const btn = $('busy-btn');
    if (btn) {
      btn.textContent = face.label;
      btn.classList.toggle('is-on', face.on);
      btn.setAttribute('aria-pressed', face.on ? 'true' : 'false');
      btn.title = face.tip;
      btn.setAttribute('aria-label', face.on ? face.tip : '自动回复');
    }
    const sheet = $('busy-sheet');
    if (sheet && !sheet.hidden) paintBusySheet();
  }

  setInterval(() => {
    const sessions = busyAutoOf() && busyAutoOf().sessions;
    let timed = false;
    let armed = false;
    const now = Date.now();
    if (sessions) {
      Object.keys(sessions).forEach((id) => {
        const entry = sessions[id];
        if (!entry || !entry.enabled) return;
        armed = true;
        if (Number(entry.untilMs) > now) timed = true;
      });
    }
    const sheet = $('busy-sheet');
    if (timed || (sheet && !sheet.hidden)) renderBusyChrome();
    if (armed) paintBusyBadges();
  }, 1000);

  let busySheetClosing = false;
  let busySheetAfterClose = null;
  function openBusySheet() {
    if(context.chatAutomation){paintBusySheet();context.chatAutomation.openReply();return;}
    const sheet = $('busy-sheet');
    if (!sheet || !view || busySheetClosing) return;
    if (!history.state?.busySheet) history.pushState({ ...(history.state || {}), view, busySheet: true }, '', location.href);
    lingerMobileSetPanel(sheet, true);
    paintBusySheet();
  }

  function closeBusySheet({ fromHistory = false, afterClose = null } = {}) {
    if(context.chatAutomation){context.chatAutomation.close({fromHistory,afterClose});return;}
    const sheet = $('busy-sheet');
    lingerMobileSetPanel(sheet, false);
    if (afterClose) busySheetAfterClose = afterClose;
    if (fromHistory) return;
    if (busySheetClosing) return;
    if (history.state?.busySheet) {
      busySheetClosing = true;
      window.addEventListener('popstate', () => {
        busySheetClosing = false;
        const next = busySheetAfterClose;
        busySheetAfterClose = null;
        if (next) next();
      }, { once: true });
      history.back();
    } else {
      const next = busySheetAfterClose;
      busySheetAfterClose = null;
      if (next) next();
    }
  }

  function assertFixedReplySession(sessionId) {
    if (context.stopped || context.frozen || !sessionId || sessionId !== view) {
      throw Error('会话已切换，自动回复草稿已保留。');
    }
  }

  async function prepareFixedReply(sessionId) {
    assertFixedReplySession(sessionId);
    const row=frame?.sessions?.find(s=>s.id===sessionId);
    if(!row?.sessionAutonomyManaged&&!row?.sessionAutonomyMode)return;
    const request=async body=>{
      const controller=new AbortController();
      const changing=body.action==='control';
      let timer;
      const deadline=new Promise((_,reject)=>{
        timer=setTimeout(()=>{
          reject(Error(changing?'切换结果尚未确认，请核对后重试。未启用自动回复，草稿已保留。'
            :'读取会话状态超时，请稍后重试。草稿已保留。'));
          controller.abort();
        },changing?30000:10000);
      });
      try{return await Promise.race([api('/api/session-autonomy',body,{signal:controller.signal}),deadline]);}
      finally{clearTimeout(timer);}
    };
    let status=await request({action:'status',sessionId});
    let current=[...(status.goals||[])].reverse().find(v=>v.sessionId===sessionId);
    if(!current)throw Error('未能核对当前执行方式，请刷新后重试');
    const goalId=current.goal.id;
    assertFixedReplySession(sessionId);
    if(current.goal.mode!=='auto_reply'){
      context.automationTransitions.set(sessionId,'正在切换：等待原执行停止');context.chatAutomation?.refreshState();
      status=await request({action:'control',operationId:'reply-mode-'+crypto.randomUUID(),goalId:current.goal.id,expectedRevision:current.goal.control_revision,control:{action:'set_mode',mode:'auto_reply'}});
      current=[...(status.goals||[])].reverse().find(v=>v.sessionId===sessionId);
    }
    if(!current?.legacyAutoReplyReady){context.automationTransitions.set(sessionId,'正在切换：等待原执行停止');context.chatAutomation?.refreshState();}
    const revision=current?.goal.control_revision,deadline=Date.now()+30000;
    while(true){
      assertFixedReplySession(sessionId);
      if(current?.goal.id!==goalId||current.goal.mode!=='auto_reply'||current.goal.control_revision!==revision){
        throw Error('执行方式已变化，请重新核对后启用自动回复。');
      }
      if(current.unresolvedDeliveries?.length||current.goal.phase==='needs_input')throw Error('原执行需要核对，尚未启用自动回复；请先处理按目标执行面板中的提示');
      if(current.legacyAutoReplyReady)break;
      if(Date.now()>=deadline)throw Error('原执行仍在收束，尚未启用自动回复；稍后重新选择启用时长');
      await new Promise(resolve=>globalThis.setTimeout(resolve,500));
      assertFixedReplySession(sessionId);
      status=await request({action:'status',sessionId});current=[...(status.goals||[])].reverse().find(v=>v.sessionId===sessionId);
    }
    const live=frame?.sessions?.find(s=>s.id===sessionId);if(live)live.sessionAutonomyMode='auto_reply';
  }

  function postBusy(body) {
    const next = Object.assign({}, body || {});
    if (view && !next.sessionId && !next.draftSessionId) next.sessionId = view;
    const mine = ++busyApplyGen,target=next.sessionId||next.draftSessionId||'';busyOperationOwners.set(target,mine);const modeError=$('busy-mode-error');if(modeError)modeError.textContent='';
    const inlineTransport = next.enabled === false && context.chatAutomation?.isOpen();
    const operation=async()=>{
      if(next.enabled===true){
        await prepareFixedReply(next.sessionId);
        assertFixedReplySession(next.sessionId);
      }
      if(busyOperationOwners.get(target)!==mine)throw Error('automation_update_superseded');
      return api('/api/busy-auto',next,{background:inlineTransport});
    };
    return operation().then((res) => {
      if (mine !== busyApplyGen) return res;
      if (!res || res.ok === false) {
        showToast('自动回复没保存上');
        return res;
      }
      if (res.busyAuto && frame) {
        frame.busyAuto = res.busyAuto;
        const entry = view && res.busyAuto.sessions && res.busyAuto.sessions[view];
        if (entry && typeof entry.delayMs === 'number') frame.busyAutoDelayMs = entry.delayMs;
        renderBusyChrome();
        renderList();
        if (paintBusyArm()) ensureBusyArmMotion();
      }
      return res;
    }).catch((error) => {
      if (mine !== busyApplyGen||context.stopped||context.frozen||target!==view) return;
      const text = String(error?.message || error).replace(/^Error: /, '');
      // The native dialog is above the app toast. Keep transport errors visible
      // next to the control while avoiding a second toast outside the dialog.
      const transportMessage = text === 'offline' ? '桌面 Linger 不在线，重新连接后先核对自动回复状态'
        : text === 'auth 403' ? '桌面端已关闭手机同步'
        : text === 'auth 401' ? (token ? '配对已失效，请重新扫码' : '登录已失效，请重新登录') : '';
      const message = transportMessage || (text.includes('autonomy_auto_reply_not_ready') ? '原执行尚未停止，请等待方式切换完成'
        : text.includes('autonomy_revision_conflict') ? '状态已变化，请重新选择启用时长' : text);
      if (modeError) modeError.textContent = message;
      if ((inlineTransport || !transportMessage) && !modeError?.getClientRects().length) showToast(message);
    }).finally(()=>{if(busyOperationOwners.get(target)===mine){context.automationTransitions.delete(target);context.chatAutomation?.refreshState();}});
  }

  function chooseBusy(minutes,configuration) {
    if (!view) return;
    const note = configuration?.note??(($('busy-note') && $('busy-note').value) || '');
    const picked = Number(minutes) || 0;
    const draftSessionIds = [];
    composerDrafts.forEach((_, id) => {
      if (composerDraftOn(id)) draftSessionIds.push(id);
    });
    const targetSession=view;
    const body = {
      sessionId: targetSession,
      enabled: true,
      note,
      minutes: picked,
      draftSessionIds,
      maxCount: configuration?.maxCount??busyMaxDraft(),
      ...(configuration?{delaySeconds:configuration.delaySeconds}:{}),
    };
    if (!picked) body.untilManual = true;
    if(configuration?.preserveDuration){delete body.minutes;delete body.untilManual;}
    return postBusy(body).then((res) => {
      if (res && res.ok&&view===targetSession) showSuccess(picked ? '自动回复设置已保存' : '自动回复已启用，直到手动关闭');
      return res;
    });
  }

  function currentComposerDraft() {
    return { text: $('input').value, images: composerImages.slice(), review: composerReview };
  }

  function rememberComposerDraft(sessionId, schedule = true) {
    if (!sessionId) return;
    const previous = composerDrafts.get(sessionId);
    const draft = currentComposerDraft();
    if (previous?.replyOriginId && sameComposerDraft(previous, draft)) draft.replyOriginId = previous.replyOriginId;
    if (draft.text || draft.images.length || draft.review) composerDrafts.set(sessionId, draft);
    else composerDrafts.delete(sessionId);
    if (schedule) context.scheduleSave();
    reportBusyDraft(sessionId);
  }

  function dropComposerDraft(sessionId) {
    if (sessionId && view === sessionId && composerReview) {
      composerReview = null;
      renderComposerReview();
    }
    if (sessionId) composerDrafts.delete(sessionId);
    context.scheduleSave();
    reportBusyDraft(sessionId);
  }

  function renderComposerReview() {
    const review = composerReview;
    let host = $('composer-review');
    if (!host) {
      if (!review) return;
      host = document.createElement('div');
      host.id = 'composer-review';
      $('input').before(host);
    }
    host.replaceChildren();
    host.hidden = !review;
    if (!review) return;
    const current = () => !context.stopped && composerReview === review;
    const remove = () => {
      if (!current()) return;
      composerReview = null;
      rememberComposerDraft(view);
      renderComposerReview();
      syncSendEnabled();
    };
    const render = workflows => {
      if (current() && !host.querySelector('details[open]')) host.replaceChildren(workflows.reviewChecklist(review, remove, !!composerImages.length));
    };
    if (window.lingerWorkflows?.reviewChecklist) {
      render(window.lingerWorkflows);
      return;
    }
    // A saved draft can be opened before the workflow workbench is loaded.
    // Keep the complete context readable even if those lazy assets are offline.
    const details = document.createElement('details');
    const summary = document.createElement('summary');
    const body = document.createElement('div');
    const detach = document.createElement('button');
    summary.textContent = review.title + (review.workflow && !composerImages.length ? ' · 修完自动复审' : ' · 随消息发送');
    body.textContent = review.body;
    body.style.cssText = 'white-space:pre-wrap;overflow-wrap:anywhere;max-height:calc(var(--vv-h, 100dvh)*.3);overflow:auto';
    detach.type = 'button';
    detach.textContent = '移除评审清单';
    detach.onclick = remove;
    details.append(summary, body, detach);
    host.append(details);
    lingerMobileLoadWorkflows().then(render).catch(() => {});
  }

  /** 把某个会话的未发送内容放进唯一的输入框；没有草稿就清空，避免带着上一份。 */
  function showComposerDraft(sessionId) {
    const draft = (sessionId && composerDrafts.get(sessionId)) || null;
    const input = $('input');
    if (input) {
      input.value = draft ? (draft.text || '') : '';
      fitComposerInput(input);
    }
    composerImages = draft && draft.images ? draft.images.slice() : [];
    composerReview = draft?.review || null;
    renderAttachStrip();
    renderComposerReview();
    syncSendEnabled();
  }

  /** 发送失败时把这句话还回原会话。人已经切走时只写那一份草稿，不写进当前输入框。 */
  function parkFailedComposer(sessionId, text, images) {
    const imgs = Array.isArray(images) ? images.slice() : [];
    if (!sessionId) return;
    if (view === sessionId) {
      const input = $('input');
      if (input && !input.value && text) {
        input.value = text;
        fitComposerInput(input);
      }
      restoreComposerImages(imgs);
      rememberComposerDraft(sessionId);
      syncSendEnabled();
      return;
    }
    if (composerDrafts.has(sessionId)) return;
    if (!text && !imgs.length) return;
    composerDrafts.set(sessionId, { text: text || '', images: imgs });
    reportBusyDraft(sessionId);
  }

  function outboxCaption(item) {
    const text = item && item.text ? item.text : '';
    const n = Number(item && item.imageCount) || 0;
    if (!n) return text;
    if (!String(text).trim()) return n === 1 ? '图片' : ('图片 × ' + n);
    return text + (n === 1 ? ' · 图片' : (' · 图片 × ' + n));
  }

  function composerHasPayload() {
    const input = $('input');
    return !!((input && input.value.trim()) || composerImages.length);
  }

  function sendBlockedByCdp() {
    const front = waitOf(view) && waitOf(view).front;
    if (front) return false;
    const session = sessionForView();
    if (!lingerMobileSessionIsGrokBot(session)) return false;
    return lingerMobileGrokBotSendBlocked(frame, grokBotStatus, false);
  }

  function paintSendProgress(send) {
    const progress = sendingInView() ? 'sending' : modelSavingInView() ? 'preparing' : '';
    const label = progress === 'sending' ? '发送中…' : progress === 'preparing' ? '准备中…' : '发送';
    const labelNode = $('send-btn-label');
    send.classList.toggle('is-busy', !!progress);
    send.setAttribute('aria-busy', String(!!progress));
    if (labelNode.textContent !== label) {
      labelNode.textContent = label;
      if (progress) window.lingerInteractions?.announce?.(label);
    }
    const spin = send.querySelector(':scope > .spinner');
    if (progress) {
      send.dataset.sendProgress = progress;
      if (!spin) {
        const loader = document.createElement('span');
        loader.className = 'spinner';
        loader.setAttribute('aria-hidden', 'true');
        send.prepend(loader);
      }
    } else {
      delete send.dataset.sendProgress;
      spin?.remove();
    }
  }

  let lastSendBlocked;
  function syncSendEnabled() {
    renderTaskResume();
    lifecyclePanel?.update($('chatgpt-lifecycle'));
    const send = $('send-btn');
    if (!send) return;
    const blocked = sendBlockedInView();
    send.disabled = blocked || !composerHasPayload() || sendBlockedByCdp();
    paintSendProgress(send);
    if (lastSendBlocked === blocked) return;
    lastSendBlocked = blocked;
    for (const button of $('messages').querySelectorAll('[data-reply-action="retry"]')) {
      button.disabled = blocked || button.getAttribute('aria-busy') === 'true';
    }
    paintResendBusy();
    paintFollowupAction();
    for (const button of $('cmd-body').querySelectorAll('[data-act="send"]')) button.disabled = blocked;
  }

  function attachByteCap() {
    return sessionPlatform(view) === 'grok-bot' ? 8 * 1024 * 1024 : 12 * 1024 * 1024;
  }

  function clearComposerImages() {
    if (!composerImages.length) return;
    composerImages = [];
    renderAttachStrip();
    syncSendEnabled();
  }

  function restoreComposerImages(images) {
    if (!images || !images.length || composerImages.length) return;
    composerImages = images.slice();
    renderAttachStrip();
    syncSendEnabled();
  }

  function pendingImageBody(text, images) {
    const parts = images.map((img) => {
      const name = String(img.name || 'image').replace(/[\[\]]/g, '');
      return '![' + name + '](data:' + (img.mimeType || 'image/png') + ';base64,' + img.data + ')';
    });
    if (text) parts.push(text);
    return parts.join('\n\n');
  }

  function renderAttachStrip() {
    if (composerReview?.workflow) renderComposerReview();
    const strip = $('attach-strip');
    if (!strip) return;
    if (!composerImages.length) {
      strip.hidden = true;
      strip.replaceChildren();
      return;
    }
    strip.hidden = false;
    strip.replaceChildren(...composerImages.map((img, index) => {
      const chip = document.createElement('div');
      chip.className = 'attach-chip';
      const open = document.createElement('button');
      open.type = 'button';
      open.className = 'attach-preview';
      open.setAttribute('aria-label', '查看图片');
      const pic = document.createElement('img');
      pic.src = img.preview;
      pic.alt = img.name || '图片';
      open.appendChild(pic);
      open.addEventListener('click', () => openAttachPreview(composerImages, index, open));
      const rm = document.createElement('button');
      rm.type = 'button';
      rm.className = 'attach-remove';
      rm.setAttribute('aria-label', '移除图片');
      rm.textContent = '×';
      rm.addEventListener('click', () => {
        composerImages.splice(index, 1);
        renderAttachStrip();
        syncSendEnabled();
        rememberComposerDraft(view);
      });
      chip.append(open, rm);
      return chip;
    }));
  }

  function readFileAsDataUrl(file) {
    return new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => resolve(String(reader.result || ''));
      reader.onerror = () => reject(new Error('读图片失败'));
      reader.readAsDataURL(file);
    });
  }

  function splitDataUrl(url) {
    const mark = ';base64,';
    const at = String(url || '').indexOf(mark);
    if (at < 0) return null;
    return { data: url.slice(at + mark.length) };
  }

  function transcodeImageFile(file) {
    return new Promise((resolve, reject) => {
      const url = URL.createObjectURL(file);
      const img = new Image();
      img.onload = () => {
        const canvas = document.createElement('canvas');
        canvas.width = img.naturalWidth || img.width;
        canvas.height = img.naturalHeight || img.height;
        const ctx = canvas.getContext('2d');
        if (!ctx || !canvas.width || !canvas.height) {
          URL.revokeObjectURL(url);
          reject(new Error('这张图手机读不了，请换 png 或 jpeg'));
          return;
        }
        ctx.drawImage(img, 0, 0);
        URL.revokeObjectURL(url);
        canvas.toBlob((blob) => {
          if (!blob) {
            reject(new Error('这张图手机读不了，请换 png 或 jpeg'));
            return;
          }
          const base = String(file.name || 'image').replace(/\.[^.]+$/, '') || 'image';
          readFileAsDataUrl(blob).then((dataUrl) => {
            const parts = splitDataUrl(dataUrl);
            if (!parts) {
              reject(new Error('读不到图片数据'));
              return;
            }
            resolve({
              name: base + '.jpg',
              mimeType: 'image/jpeg',
              data: parts.data,
              preview: dataUrl,
            });
          }, reject);
        }, 'image/jpeg', 0.92);
      };
      img.onerror = () => {
        URL.revokeObjectURL(url);
        reject(new Error('这张图手机读不了，请换 png 或 jpeg'));
      };
      img.src = url;
    });
  }

  async function normalizeImageFile(file) {
    const type = String(file.type || '').toLowerCase();
    if (ATTACH_TYPES[type]) {
      const url = await readFileAsDataUrl(file);
      const parts = splitDataUrl(url);
      if (!parts) throw new Error('读不到图片数据');
      const mime = type === 'image/jpg' || type === 'image/x-tiff' ? (type === 'image/x-tiff' ? 'image/tiff' : 'image/jpeg') : type;
      if (type === 'image/jpg') {
        return { name: file.name || 'image.jpg', mimeType: 'image/jpeg', data: parts.data, preview: url };
      }
      return { name: file.name || ('image.' + ATTACH_TYPES[type]), mimeType: mime, data: parts.data, preview: url };
    }
    if (type.indexOf('image/') !== 0) throw new Error('只接受图片');
    return transcodeImageFile(file);
  }

  async function addImageFiles(files) {
    if (!files || !files.length) return;
    const room = ATTACH_MAX - composerImages.length;
    if (room <= 0) {
      showToast('一次最多 8 张图片');
      return;
    }
    const cap = attachByteCap();
    const batch = Array.from(files).slice(0, room);
    if (files.length > room) showToast('一次最多 8 张图片');
    let added = 0;
    const targetSession = view, batchGeneration = imageBatchGeneration;
    imageJobs++;
    try {
    for (const file of batch) {
      if (file.size && file.size > Math.floor(cap * 3 / 4)) {
        showToast(sessionPlatform(view) === 'grok-bot' ? 'Grok Bot 单张图片不超过 8MB' : '单张图片不超过 12MB');
        continue;
      }
      try {
        const image = await normalizeImageFile(file);
        if (context.stopped || batchGeneration !== imageBatchGeneration) break;
        if (!image.data || image.data.length > cap) {
          showToast(sessionPlatform(view) === 'grok-bot' ? 'Grok Bot 单张图片不超过 8MB' : '单张图片太大');
          continue;
        }
        if (view === targetSession) composerImages.push(image);
        else {
          const draft = composerDrafts.get(targetSession) || { text: '', images: [] };
          draft.images.push(image); composerDrafts.set(targetSession, draft);
        }
        added += 1;
      } catch (e) {
        showToast(e && e.message ? e.message : '这张图加不上');
      }
    }
    if (added) {
      if (view === targetSession) { renderAttachStrip(); syncSendEnabled(); rememberComposerDraft(view); }
      context.scheduleSave();
    }
    } finally { imageJobs--; }
  }

  function sameComposerDraft(draft, snapshot) {
    const images = draft?.images || [], expected = snapshot?.images || [];
    return !!draft && !!snapshot && draft.text === snapshot.text && draft.review?.id === snapshot.review?.id &&
      draft.review?.workflow?.revision === snapshot.review?.workflow?.revision &&
      images.length === expected.length &&
      images.every((image, index) => image.name === expected[index].name && image.mimeType === expected[index].mimeType && image.data === expected[index].data);
  }

  function consumeSubmittedComposer(sessionId, snapshot) {
    const input = $('input');
    if (view === sessionId) {
      if (!sameComposerDraft(currentComposerDraft(), snapshot)) return false;
      if (input) { input.value = ''; fitComposerInput(input); }
      composerImages = []; renderAttachStrip();
      $('send-btn').disabled = true;
    } else if (!sameComposerDraft(composerDrafts.get(sessionId), snapshot)) return false;
    dropComposerDraft(sessionId);
    return true;
  }

  /** 立刻把这句话从输入框送进对话。权威帧认领前先占着这条气泡。 */
  function beginPendingSend(sessionId, text, fromRect, composerSnapshot = null, queue = null, requestId = '', firstPreview = '') {
    const input = $('input');
    const rect = fromRect || (input ? input.getBoundingClientRect() : null);
    if (composerSnapshot) consumeSubmittedComposer(sessionId, composerSnapshot);
    else if (!queue && !requestId && view === sessionId && input && input.value.trim() === text) {
      input.value = '';
      fitComposerInput(input);
      $('send-btn').disabled = true;
      dropComposerDraft(sessionId);
    }
    const item = {
      id: 'pending-' + Date.now().toString(36) + Math.random().toString(36).slice(2, 6),
      sessionId,
      requestId,
      firstPreview,
      text,
      ts: Date.now(),
      knownIds: knownUserMessageIds(sessionId),
      knownMessageIds: knownUserMessageIds(sessionId, true),
      ...(queue ? {queued:true, requestId:queue.requestId, queueText:queue.text, imageCount:queue.imageCount} : {}),
    };
    pendingSends.push(item);
    if (view === sessionId) {
      if (item.queued) renderOutbox();
      if (!item.queued || item.requestId) appendPendingNode($('messages'), item, rect);
    }
    return item;
  }

  function retractPending(item, restoreText, restoreImages) {
    if (!item) return;
    pendingSends = pendingSends.filter((p) => p.id !== item.id);
    if (item.queued && view === item.sessionId) renderOutbox();
    const node = document.querySelector('[data-local-id="' + item.id + '"]');
    if (node) {
      const reduce = window.matchMedia && matchMedia('(prefers-reduced-motion: reduce)').matches;
      if (reduce) node.remove();
      else {
        node.classList.remove('msg-send');
        node.classList.add('msg-retract');
        const remove = () => { if (node.parentNode) node.remove(); };
        node.addEventListener('animationend', remove, { once: true });
        setTimeout(remove, 420);
      }
    }
    if (restoreText == null && !(restoreImages && restoreImages.length)) return;
    parkFailedComposer(item.sessionId, restoreText || '', restoreImages || []);
  }

  async function sendFollowup(text, fromRect) {
    if (!text || sendBlockedInView() || followupHiddenHere()) return;
    const sessionId = view;
    rememberFollowupHide(sessionId);
    paintFollowups([]);
    $('wait-bar').hidden = true;
    const ok = await sendText(text, { clearInput: true, fromRect });
    if (!ok) {
      clearFollowupHide(sessionId);
      if (view === sessionId) renderWaitBar();
      return;
    }
    const status = runtimeStatusOf(sessionId);
    if (!(status && status.status === 'replying')) {
      clearFollowupHide(sessionId);
      if (view === sessionId) renderWaitBar();
    }
  }

  function shouldPreviewOutbox(sessionId) {
    const front = waitOf(sessionId)?.front;
    return frame?.outboxCounts?.[sessionId] > 0 || rememberedOutboxItems(sessionId).length > 0 ||
      ((!front || front.parked) && runtimeStatusOf(sessionId)?.status === 'replying');
  }

  async function repairFailedReply(row) {
    const active = () => replyDeliveries.get(row.requestId) === row && row.sessionId === view
      && row.stage === 'failed' && replyConnectionFailed(row) && !row.retrying;
    if (row.repairing || !active()) return;
    row.repairing = true;
    const progress = text => { row.repairMessage = text; repaintReply(row); };
    progress('正在检查 ChatGPT 连接…');
    let result = '';
    try {
      if (await repairChatgptConnection(row.sessionId, active, progress, '连接恢复后请点「重试发送」，不会自动发送这条消息。')) {
        result = canRetryFailedReply(row, sessionForView()) ? '连接已恢复，请点「重试发送」' : '连接已恢复，请检查原消息后再发送';
      }
    } catch (error) {
      result = error.message || '暂时无法确认修复结果，请重新检查连接。';
    } finally {
      row.repairing = false;
      progress(result);
    }
  }

  async function retryFailedReply(row) {
    if (sendBlockedInView() || row.repairing || row.retrying || !canRetryFailedReply(row, sessionForView())) return;
    row.retrying = true;
    repaintReply(row);
    try {
      const { text, images, review, instruction } = await loadReplyDraft(row);
      if (context.stopped || context.frozen || view !== row.sessionId || replyDeliveries.get(row.requestId) !== row ||
          !canRetryFailedReply(row, sessionForView())) return;
      await sendText(text, { images, retry: { requestId: row.requestId, draft: { text: review ? instruction : text, images, review } } });
    } catch (error) {
      if (view === row.sessionId && !context.stopped && !context.frozen) showToast(error.message || '暂时无法读取原消息', 'error');
    } finally {
      row.retrying = false;
      repaintReply(row);
    }
  }

  async function sendText(text, opts) {
    const images = opts && Array.isArray(opts.images) ? opts.images : [];
    const instruction = String(text || '').trim();
    if ((!instruction && images.length === 0) || sendBlockedInView()) return false;
    if (lingerMobileComposerLiveOf(frame, view).pendingDecision) {
      // A deferred decision can still require attention after its card is hidden.
      showToast('请先处理当前决策');
      return false;
    }
    const sessionId = view;
    if (context.stopped || context.frozen) return false;
    const retry = opts?.retry;
    const sourceDraft = composerDrafts.get(sessionId);
    const currentDraft = opts?.fromComposer || retry ? currentComposerDraft() : null;
    const matchingRetryDraft = retry && sourceDraft?.replyOriginId === retry.requestId && sameComposerDraft(retry.draft, currentDraft);
    const composerSnapshot = !retry || matchingRetryDraft ? currentDraft : null;
    const submittedDraft = retry?.draft || composerSnapshot;
    const review = submittedDraft?.review;
    const question = !retry && opts?.fromComposer && !review && sessionListUi?.chatQuestion(frame?.sessionWorkflowRuns, sessionId, localStorage, instruction);
    if (question || (!retry && review?.workflow && !images.length)) {
      setSending(true);
      try {
        const workflows = window.lingerWorkflows || await lingerMobileLoadWorkflows();
        if (context.stopped || context.frozen || view !== sessionId) return false;
        if (question) await workflows.answerChatQuestion(question, instruction, !!images.length, {sessionId, storage:localStorage});
        else await workflows.submitChatRepair(review, sessionId, instruction);
        if (context.stopped || context.frozen) return false;
        consumeSubmittedComposer(sessionId, composerSnapshot);
        if (view === sessionId) {
          const message = question ? '已补充说明，继续执行' : '已提交修复，完成后自动复审';
          if (!workflows.chatFeedback(question?.id || review.workflow.runId, sessionId, message)) showSuccess(message);
          void requestViewFrame(sessionId);
        }
        return true;
      } catch (error) {
        const message = String(error?.message || error);
        if (!context.stopped && view === sessionId && !window.lingerWorkflows?.chatFeedback?.(question?.id || review.workflow.runId, sessionId, message)) showToast(message, 'error');
        return false;
      } finally { setSending(false); }
    }
    const trimmed = retry ? text : [instruction, review?.body].filter(Boolean).join('\n\n');
    const replyOriginId = retry?.requestId || (sourceDraft?.replyOriginId && sameComposerDraft(sourceDraft, composerSnapshot) ? sourceDraft.replyOriginId : undefined);
    const outgoingSession = sessionForView();
    if (sessionPlatform(sessionId) === 'antigravity') {
      const catalog = sessionModelId === sessionId ? sessionModelCache : null;
      const model = catalog?.effort || catalog?.model || outgoingSession?.preferredModel ||
        frame?.sessions?.find(row => row.id === sessionId)?.preferredModel;
      if (!window.lingerConfirmAntigravitySend(frame?.accountQuota?.antigravity, catalog, model)) return false;
    }
    const expectedLifecycleRevision = lingerMobileSessionIsChatgpt(outgoingSession) ? lifecycleSession()?.chatgptLifecycle?.revision || 0 : undefined;
    const previousUserKey = latestUserKey(outgoingSession?.messages);
    setSending(true);
    const queuedAtClick = shouldPreviewOutbox(sessionId);
    if (queuedAtClick) {
      // IndexedDB may still be saving attachments. Show a locked preview but
      // keep the original draft intact until prepareSubmission commits.
      preparingOutboxItem = { id: 'preparing-' + sessionId, sessionId, text: trimmed, imageCount: images.length, status: 'preparing' };
      renderOutbox();
    }
    const box = $('messages');
    chatJumps?.reset();
    anchorLatestMessage(box);
    const sendAnchorEpoch = anchorEpoch;
    let persistedRequestId;
    const afterId = outgoingSession?.messages?.at(-1)?.id || '';
    try {
      persistedRequestId = await context.prepareSubmission(
        { sessionId, text: trimmed, images, afterId, replyOriginId, expectedLifecycleRevision, ...(retry && { retryRejected: true }) }, undefined, submittedDraft);
    }
    catch (error) { showToast('提交内容未保存，暂未发送：' + (error.message || error)); }
    finally { preparingOutboxItem = null; }
    if (!persistedRequestId || context.stopped || context.frozen) {
      setSending(false);
      if (queuedAtClick && view === sessionId && !context.stopped) renderOutbox();
      return false;
    }
    if (replyOriginId && replyOriginId !== persistedRequestId) settleReplyNotice(replyOriginId, 'dismissed');
    const ownedComposer = retry && composerDrafts.get(sessionId)?.replyOriginId !== retry.requestId ? null : composerSnapshot;
    const pendingBody = pendingImageBody(trimmed, images);
    const front = waitOf(sessionId)?.front;
    const hadFront = !!front;
    const queueFirst = queuedAtClick || shouldPreviewOutbox(sessionId);
    const queue = queueFirst ? {requestId:persistedRequestId, text:trimmed, imageCount:images.length} : null;
    // A scroll gesture or session change during draft saving takes precedence.
    const snapToQuestion = view === sessionId && anchorEpoch === sendAnchorEpoch;
    if (snapToQuestion) beginChatSnap(sessionId);
    const previous = replyDeliveries.get(persistedRequestId);
    const pending = previous?.local || beginPendingSend(sessionId, pendingBody, opts?.fromRect, ownedComposer, queue, persistedRequestId);
    if (previous?.local) {
      if (queue && !previous.echoId) Object.assign(pending, { queued: true, queueText: trimmed, imageCount: images.length });
      if (ownedComposer) consumeSubmittedComposer(sessionId, ownedComposer);
      if (queuedAtClick && view === sessionId) renderOutbox();
    }
    pending.previousUserKey = previousUserKey;
    const delivery = trackReply(sessionId, persistedRequestId, trimmed, images, pending);
    if (review) Object.assign(delivery.draft, { review, instruction: submittedDraft.text });
    delivery.foreground = true;
    delivery.terminal = false;
    delivery.afterId = afterId;
    // 上一句已经把这条会话的推荐藏起来了。这一句如果只是进了队列或失败，不能把那场放出来。
    // 这一句自己的藏要记在请求之前。等帧回来再记，新答复已经在会话里，签名会对上，推荐就不再出现。
    const hideAlready = followupHides.has(sessionId);
    if (!hideAlready) rememberFollowupHide(sessionId);
    // 有等待就在请求回来之前亮回复中，并收起推荐。上一回合的过程先别铺开。
    // Grok 还没被唤起（没有可投递的等待）时，气泡已经在聊天里，同样先亮这条回复中。
    const grokCold = !hadFront && (
      lingerMobileSessionIsGrok(outgoingSession)
      || lingerMobileSessionIsGrokBot(outgoingSession)
      || lingerMobileSessionIsChatgpt(outgoingSession)
      || lingerMobileSessionIsClaude(outgoingSession)
      || lingerMobileSessionIsKiro(outgoingSession)
    );
    const armToken = !queueFirst && (hadFront || grokCold) ? armOutgoingReply(sessionId, previousUserKey) : '';
    if (snapToQuestion) settleChatSnap(box);
    const finishFeedback = window.lingerInteractions?.send($('send-btn'), () => view === sessionId) || (() => {});
    try {
      const res = await sendReplyRequest({ requestId: persistedRequestId, sessionId, text: trimmed, images, expectedLifecycleRevision });
      if (context.stopped || context.frozen) return false;
      if (!res.ok) throw Object.assign(Error(res.error || '桌面拒绝了这条消息'), res);
      settleReplyNotice(persistedRequestId, res.queued ? 'queued' : 'accepted');
      pending.queued = false;
      if (res.queued) {
        if (!hideAlready) clearFollowupHide(sessionId);
        if (armToken) disarmOutgoingReply(sessionId, true, armToken);
        if (delivery.stage !== 'accepted') rememberQueuedReply(sessionId, {
          id: res.id || persistedRequestId, requestId: persistedRequestId, text: trimmed, ts: pending.ts, imageCount: images.length,
        }, res);
        if (view === sessionId) renderOutbox();
      } else if (view) markSessionReplying(sessionId);
      if (view === sessionId) {
        const nextFrame = requestViewFrame(sessionId);
        if (opts?.waitFrame) await nextFrame;
      }
      return true;
    } catch (error) {
      if (context.stopped || context.frozen) return false;
      if (!hideAlready) clearFollowupHide(sessionId);
      if (armToken) disarmOutgoingReply(sessionId, true, armToken);
      pending.queued = false;
      delivery.terminal = error.deliveryRejected === true;
      await failReplyDelivery(delivery, error.deliveryUnknown ? '未收到桌面确认' : error.message);
      if (view === sessionId) renderOutbox();
      return false;
    } finally {
      delivery.foreground = false;
      finishFeedback();
      setSending(false);
    }
  }

  async function sendReply() {
    const input = $('input');
    const text = input.value.trim();
    const images = composerImages.slice();
    if ((!text && images.length === 0) || !view) return;
    await sendText(text, { clearInput: true, fromComposer: true, fromRect: input.getBoundingClientRect(), images });
  }

  // ---- 过程镜像 -----------------------------------------------------------
  function rememberComposers() {
    const snap = frame && frame.waitSnapshot;
    if (!snap) return;
    let changed = false;
    // 两张表都学：cursorComposerStatuses 只在有等待时有条目，sessionRuntimeStatuses 的
    // replying 条目在回复中也带 composerId——第一次进会话就订得上镜像。
    for (const table of [snap.cursorComposerStatuses, snap.sessionRuntimeStatuses]) {
      if (!table) continue;
      for (const [sessionId, status] of Object.entries(table)) {
        if (status && status.composerId && composerOf.get(sessionId) !== status.composerId) {
          composerOf.set(sessionId, status.composerId);
          changed = true;
        }
      }
    }
    if (changed) {
      localStorage.setItem('linger.mobile.composers',
        JSON.stringify(Object.fromEntries(composerOf)));
    }
  }

  /** 某个会话对应的 composerId：学到过就用学到的，没学到但 id 本身像 composerId 就用 id。 */
  function composerFor(sessionId) {
    if (!sessionId || retiredMirrors.has(sessionId)) return null;
    if (/^grok-/i.test(sessionId)) return sessionId;
    // 外部客户端用完整 id；ChatGPT 的 MCP 会话按平台路由到自己的执行记录。
    if (/^(claude-|chatgpt-|kiro-|antigravity-)/i.test(sessionId)) return sessionId;
    const session = (frame && frame.sessions || []).find((item) => item && item.id === sessionId);
    if (session && (lingerMobileSessionIsGrok(session) || lingerMobileSessionIsChatgpt(session) || lingerMobileSessionIsAntigravity(session) || lingerMobileSessionIsClaude(session) || lingerMobileSessionIsKiro(session))) return sessionId;
    return composerOf.get(sessionId) || (lingerMobileLooksLikeComposerId(sessionId) ? sessionId : null);
  }

  // 镜像随当前会话自动同步；移除旧的可关闭偏好，避免旧设置抑制执行记录。
  try { localStorage.removeItem('linger.mobile.mirrorEnabled.v1'); } catch (_) {}

  function wakeExecutionSync() {
    mirrorArchiveFeed.chatgptComplete?.wake();
    const scope = mirrorArchiveScope;
    if (scope?.subscribed || scope?.subscribing) return;
    if (scope) {
      clearTimeout(scope.retryTimer);
      scope.retryTimer = 0;
    }
    ensureMirror();
  }

  async function ensureMirror() {
    // Grok Bot replies are mirrored desktop-side into the Store (CDP poll),
    // not via Cursor process-mirror. Skip subscribe so we don't mark failure.
    if (context.stopped || !view || lingerMobileSessionIsGrokBot(sessionForView())) return;
    const composerId = composerFor(view);
    if (!composerId) return;
    bindMirrorScope(composerId);
    const scope = mirrorArchiveScope;
    // Poll the archive even if the live stream has not registered this phone.
    if (!mirrorArchiveFeed.chatgptComplete) completeMirror({ composerId, steps: [] });
    if (scope.subscribing || scope.subscribed || scope.retryTimer) return;
    scope.subscribing = true;
    try {
      const snapshot = await requestInMirrorScope('/api/mirror/subscribe', { composerId }, scope);
      if (scope !== mirrorArchiveScope || scope.resubscribe) return;
      if (!snapshot || snapshot.ok === false || snapshot.composerId !== composerId) {
        throw Error(snapshot?.error || '过程镜像订阅失败');
      }
      // Restoring a cached process must not turn the initial subscription's
      // already received text into a second streaming animation on re-entry.
      mergeMirror(snapshot, true);
      scope.subscribed = true;
      scope.retryCount = 0;
    } catch {
      if (scope === mirrorArchiveScope && !scope.resubscribe) {
        scope.retryCount = Math.min(scope.retryCount + 1, 5);
        scope.retryTimer = setTimeout(() => {
          scope.retryTimer = 0;
          if (scope === mirrorArchiveScope) ensureMirror();
        }, Math.min(15000, 1000 * 2 ** (scope.retryCount - 1)));
      }
    } finally {
      scope.subscribing = false;
      if (scope === mirrorArchiveScope) {
        if (scope.resubscribe) {
          scope.resubscribe = false;
          ensureMirror();
        } else renderExecutionSync();
      }
    }
  }

  function bindMirrorScope(composerId) {
    if (mirrorComposer === composerId && mirrorArchiveScope) return;
    unsubscribeMirror();
    mirrorComposer = composerId;
    mirrorArchiveScope = { id: composerId, controller: new AbortController(), subscribing: false, subscribed: false, retryCount: 0 };
    mirrorArchiveFeed.openId.value = composerId;
  }

  function rememberMirror() {
    if (!view || !mirrorComposer) return;
    const archive = currentExecutionArchive();
    const complete = archive && !archive.completeness.loading && !archive.completeness.error && archive.steps.length === archive.totalSteps;
    if (!complete && !mirrorOrder.length) return;
    const messages = sessionForView()?.messages || [];
    const user = messages.findLast(message => message.role === 'user');
    const userKey = user ? messageKey(user, messages.lastIndexOf(user)) : '';
    const previous = mirrorCache.get(view);
    if (!complete && previous?.snapshot.archiveSnapshot && previous.snapshot.composerId === mirrorComposer
      && previous.snapshot.sourceGeneration === archive?.sourceGeneration && previous.count === messages.length && previous.userKey === userKey) return;
    const snapshot = complete ? {
      ...archive, archiveSnapshot: true, cursor: archive.completeness.cursor,
    } : { ...mirrorMeta, composerId: mirrorComposer, order: mirrorOrder.slice(), steps: mirrorOrder.map(id => mirrorBodies.get(id)) };
    mirrorCache.delete(view);
    mirrorCache.set(view, { snapshot, count: messages.length, userKey });
    while (mirrorCache.size > SESSION_CACHE_MAX) mirrorCache.delete(mirrorCache.keys().next().value);
  }

  function restoreDetailExecution(next) {
    const snapshot = next?.execution;
    if (!view || next?.activeSession?.id !== view || !snapshot
      || snapshot.composerId !== composerFor(view) || !Array.isArray(snapshot.steps) || !Array.isArray(snapshot.order)) return;
    bindMirrorScope(snapshot.composerId);
    // History never replays the typewriter, including a refresh during a run.
    mergeMirror(snapshot, true);
  }

  function restoreCachedMirror() {
    const cached = mirrorCache.get(view), session = sessionForView();
    if (!cached || !session || cached.snapshot.composerId !== composerFor(view)) return;
    const messages = session.messages || [], user = messages.findLast(message => message.role === 'user');
    const userKey = user ? messageKey(user, messages.lastIndexOf(user)) : '';
    const count = frame?.sessions?.find(row => row.id === view)?.messageCount;
    if (userKey !== cached.userKey || typeof count === 'number' && count !== cached.count) return;
    bindMirrorScope(cached.snapshot.composerId);
    mergeMirror(cached.snapshot, true);
  }

  function unsubscribeMirror() {
    turnTyping.reset();
    turnFollow.bind(null, true);
    $('turn-dock').hidden = true;
    turnLiveSnapshotReady = false;
    turnLiveAnimateNew = false;
    turnLiveSig = '';
    turnLiveComposer = '';
    turnLiveHold = null;
    turnLiveEmptyStreak = 0;
    const composerId = mirrorComposer;
    for (const node of $('messages').querySelectorAll('.turn-history')) node.remove();
    stopMirrorArchive();
    clearTimeout(mirrorRecoveryTimer); mirrorRefetching = false; mirrorRefetchFailures = 0;
    mirrorComposer = null;
    mirrorBodies.clear();
    mirrorOrder = [];
    mirrorMeta = {};
    renderExecutionSync();
    const host = turnLiveHost;
    if (host) {
      host.hidden = true;
      host.replaceChildren();
    }
    if (composerId) api('/api/mirror/unsubscribe', { composerId }, { background: true }).catch(() => {});
  }

  function retireMirror(composerId) {
    retiredMirrors.add(composerId);
    mirrorCache.delete(composerId);
    if (mirrorComposer === composerId) unsubscribeMirror();
  }

  function stopMirrorArchive() {
    mirrorArchiveFeed.openId.value = '';
    const state = mirrorArchiveFeed.chatgptComplete;
    if (state) clearTimeout(state.timer);
    mirrorArchiveFeed.chatgptComplete = null;
    clearTimeout(mirrorArchiveScope?.retryTimer);
    mirrorArchiveScope?.controller.abort();
    mirrorArchiveScope = null;
    mirrorArchiveSnapshot = null;
    mirrorArchivePaintQueued = false;
  }

  async function requestInMirrorScope(path, request, scope) {
    if (!scope || scope !== mirrorArchiveScope || scope.controller.signal.aborted || context.stopped) throw Error('镜像会话已切换');
    const controller = new AbortController();
    const abort = () => controller.abort();
    scope.controller.signal.addEventListener('abort', abort, { once: true });
    const timer = setTimeout(abort, 10000);
    try {
      const result = await api(path, request, { signal: controller.signal, background: true });
      if (scope !== mirrorArchiveScope || context.stopped) throw Error('镜像会话已切换');
      return result;
    } finally {
      clearTimeout(timer);
      scope.controller.signal.removeEventListener('abort', abort);
    }
  }

  function requestMirrorArchive(request, scope = mirrorArchiveScope) {
    const sourceGeneration = request.sourceGeneration || mirrorArchiveFeed.chatgptComplete?.generation || undefined;
    return requestInMirrorScope('/api/mirror/archive', { ...request, sourceGeneration, composerId: scope?.id }, scope);
  }

  function completeMirror(snapshot) {
    const helper = window.lingerChatgptMirror;
    const session = frame?.sessions?.find(row => row.id === view) || sessionForView() || { id: view };
    if (!helper || !(lingerMobileSessionIsChatgpt(session) || snapshot.steps.some(helper.native))) return;
    const scope = mirrorArchiveScope;
    if (!scope) return;
    const publish = full => {
      if (scope !== mirrorArchiveScope || context.stopped) return;
      mirrorArchiveSnapshot = full;
      rememberMirror();
      // Hundreds of small body responses may finish together. Paint once per
      // frame, rather than repainting each turn for every hydrated paragraph.
      if (mirrorArchivePaintQueued) return;
      mirrorArchivePaintQueued = true;
      requestAnimationFrame(() => {
        if (scope !== mirrorArchiveScope || context.stopped) return;
        mirrorArchivePaintQueued = false;
        renderTurnLive();
      });
    };
    mirrorArchiveSnapshot = helper.completeFeed(mirrorArchiveFeed, snapshot,
      query => requestMirrorArchive(query, scope), publish);
  }

  function hydratedMirrorStep(step) {
    const full = mirrorArchiveFeed.chatgptComplete?.rows.get(step.bubbleId);
    if (!full) return step;
    if (step.kind !== 'text') return { ...step, revision: full.revision };
    if (!full._fullRevision) return step;
    // A newer live preview may lead the on-disk archive. Keep that preview
    // until the matching full body arrives, while retaining live status.
    const preview = String(step.detail || '').replace(/…$/, '');
    if (!full.detail.startsWith(preview)) return step;
    return { ...step, detail: full.detail, revision: full.revision };
  }

  function renderExecutionSync() {
    if (context.stopped) return;
    const notice = $('execution-sync'), status = $('execution-sync-status');
    const scope = mirrorArchiveScope, state = mirrorArchiveSnapshot?.completeness;
    let label = '';
    if (view && scope) {
      if (state?.failures >= 2) label = mirrorArchiveSnapshot.steps.length ? '部分执行记录暂未同步' : '执行记录暂未同步';
      else if (scope.retryCount >= 2 && !state?.canonical) label = '执行过程正在重连…';
    }
    const visible = !!label, wasVisible = !notice.hidden;
    let layoutChanged = visible !== wasVisible;
    if (visible) {
      const text = $('execution-sync-label');
      if (text.textContent !== label) {
        text.textContent = label;
        layoutChanged = true;
      }
      if (status.textContent !== label) status.textContent = label;
    } else if (wasVisible && scope && view) {
      status.textContent = '执行记录同步已恢复';
    } else if (!scope) {
      status.textContent = '';
    }
    if (visible !== wasVisible) notice.hidden = !visible;
    // Restore in the same paint as the notice change, before a browser scroll
    // event can replace the saved anchor with its clamped position.
    if (layoutChanged && view) {
      if (chatSnapSessionId === view) anchorLatestMessage($('messages'));
      else restoreChatPosition();
    }
  }

  function mirrorOutcomeText(steps) {
    const counts = {};
    for (const step of steps) {
      if (step.facet?.activity !== 'command' && step.facet?.type !== 'term') continue;
      const outcome = window.lingerChatgptMirror?.commandOutcome(step);
      if (outcome) counts[outcome.kind] = (counts[outcome.kind] || 0) + 1;
    }
    return [['completed', '条命令完成'], ['no-match', '条搜索无匹配'],
      ['error', '条命令未成功'], ['cancelled', '条命令已停止'], ['loading', '条命令进行中']]
      .filter(([kind]) => counts[kind]).map(([kind, label]) => counts[kind] + ' ' + label).join(' · ');
  }

  function mirrorFormatOptions() {
    const scope = mirrorArchiveScope;
    const sourceGeneration = mirrorArchiveFeed.chatgptComplete?.generation || undefined;
    return {
      composerId: mirrorComposer,
      deferCollapsed: true,
      compactSummary: true,
      animateDisclosure: true,
      cacheScope: JSON.stringify([context.scope || '', context.identityEpoch || 0, mirrorComposer, sourceGeneration || mirrorMeta.sourceGeneration || '']),
      markdown: lingerMobileRenderMarkdown,
      beforePaint: preserveExecutionReading,
      request: query => requestMirrorArchive({ ...query, sourceGeneration }, scope),
    };
  }

  function paintMirrorStep(detail, step) {
    const options = mirrorFormatOptions(), previous = detail.firstElementChild;
    if (window.lingerFormat.updateStep(previous, step, options)) return;
    detail.replaceChildren(window.lingerFormat.renderStep(step, options));
  }

  function executionReadingAnchor(rows, edge, bottom) {
    const visible = Array.from(rows, row => ({ row, rect: row.getBoundingClientRect() }))
      .filter(({ rect }) => rect.bottom > edge && rect.top < bottom);
    // A few pixels of the preceding step are not the reader's new anchor.
    // Prefer a visible complete row before falling back to a long partial row.
    return visible.find(({ rect }) => rect.top >= edge)?.row || visible[0]?.row;
  }

  function preserveExecutionReading(element) {
    const body = element.closest('.turn-live-steps');
    if (!body || body.hidden) return;
    const panel = body.closest('.turn-live');
    const following = panel === turnLiveHost && turnFollow.following;
    const rect = body.getBoundingClientRect();
    const anchor = following ? null : executionReadingAnchor(body.children, rect.top, rect.bottom);
    const offset = anchor?.getBoundingClientRect().top;
    const top = body.scrollTop;
    return () => {
      if (panel) fitExecutionHistory(panel);
      if (following) turnFollow.update();
      else if (anchor?.isConnected) body.scrollTop += anchor.getBoundingClientRect().top - offset;
      else body.scrollTop = top;
    };
  }

  function mergeMirror(payload, historical = false) {
    if (payload?.retired && payload.composerId) { retireMirror(payload.composerId); return; }
    if (!mirrorComposer || !payload || payload.composerId !== mirrorComposer) return;
    if (payload.error && !payload.order) return;
    const reset = payload.reset || payload.sourceGeneration && mirrorMeta.sourceGeneration && payload.sourceGeneration !== mirrorMeta.sourceGeneration;
    turnLiveAnimateNew = turnLiveSnapshotReady && !reset && !historical;
    if (reset) {
      mirrorBodies.clear(); mirrorOrder = [];
      turnTyping.reset(); turnLiveSig = ''; turnLiveHold = null; turnLiveEmptyStreak = 0;
    }
    for (const step of payload.steps || []) mirrorBodies.set(step.bubbleId, step);
    mirrorOrder = payload.order || [];
    const keep = new Set(mirrorOrder);
    for (const id of [...mirrorBodies.keys()]) if (!keep.has(id)) mirrorBodies.delete(id);
    mirrorMeta = {
      totalSteps: payload.totalSteps || 0,
      drift: payload.drift,
      error: payload.error,
      sourceGeneration: payload.sourceGeneration || mirrorMeta.sourceGeneration || "",
      turnStart: payload.turnStart ?? (reset ? undefined : mirrorMeta.turnStart),
      turnId: payload.turnId ?? (reset ? '' : mirrorMeta.turnId),
    };
    // 漏帧自愈：order 里有拿不到正文的 id → 重取一次全量（全量必带齐正文）。
    if (mirrorOrder.some((id) => !mirrorBodies.has(id))) {
      if (!mirrorRefetching) {
        mirrorRefetching = true;
        const composerId = mirrorComposer;
        const delay = Math.min(15000, 1500 * 2 ** Math.min(mirrorRefetchFailures++, 4));
        clearTimeout(mirrorRecoveryTimer);
        mirrorRecoveryTimer = setTimeout(() => {
          if (mirrorComposer !== composerId) { mirrorRefetching = false; return; }
          api('/api/mirror/get?composerId=' + encodeURIComponent(composerId), undefined, { background: true })
            .then((snap) => { mirrorRefetching = false; if (mirrorComposer === composerId) mergeMirror(snap); })
            .catch(() => { mirrorRefetching = false; if (mirrorComposer === composerId) mergeMirror(payload); });
        }, delay);
      }
      return;
    }
    mirrorRefetchFailures = 0;
    clearTimeout(mirrorRecoveryTimer); mirrorRefetching = false;
    completeMirror({ ...mirrorMeta, composerId: mirrorComposer, order: mirrorOrder,
      steps: mirrorOrder.map(id => mirrorBodies.get(id)),
      ...(payload.archiveSnapshot ? { archiveSnapshot: true, cursor: payload.cursor, warning: payload.warning,
        turnStart: payload.turnStart, turnId: payload.turnId } : {}) });
    rememberMirror();
    renderTurnLive();
    turnLiveSnapshotReady = true;
  }

  let turnLiveComposer = '';
  let turnLiveAll = false;
  let turnLiveUserCollapsed = false;
  let turnLiveBinding = null;
  let turnLiveHold = null;
  let turnLiveEmptyStreak = 0;
  let turnLiveSig = '';
  let turnLiveCompleted = null;
  let turnLiveDisclosureKey = '';
  let turnLiveSnapshotReady = false;
  let turnLiveAnimateNew = false;
  let observedTurnStep = null;
  let turnStepVisible = false;
  const turnStepObserver = window.IntersectionObserver ? new window.IntersectionObserver(entries => {
    const entry = entries.findLast(item => item.target === observedTurnStep);
    if (!entry) return;
    turnStepVisible = entry.intersectionRatio >= 0.99;
    paintTurnLiveStatus();
  }, { threshold: 0.99 }) : null;
  context.life.signal.addEventListener('abort', () => turnStepObserver?.disconnect(), { once: true });

  function turnStepBusy(step) {
    return lingerMobileStepBusy(step);
  }

  function turnFocus(steps) {
    return lingerMobileTurnActivity(steps);
  }

  function antigravityMobileSteps(steps, hold = false) {
    const api = window.lingerAntigravityMirror;
    if (!api || !steps.some(step => api.native(step))) return steps;
    return api.entries(steps).map(entry => {
      if (entry.kind === 'group') {
        const running = !hold && entry.steps.some(api.busy);
        const failed = entry.steps.some(step => step.status === 'error');
        return {
          bubbleId: entry.key,
          kind: 'tool',
          label: 'antigravity_group',
          detail: api.groupTitle(entry, hold),
          status: running ? 'loading' : failed ? 'error' : 'completed',
          live: running,
          createdAt: entry.steps[0]?.createdAt || '',
          facet: {
            type: 'antigravity',
            activity: 'group',
            title: api.groupTitle(entry, hold),
            steps: entry.steps,
          },
        };
      }
      if (entry.kind === 'steps') {
        return {
          ...entry.step,
          facet: { ...(entry.step.facet || {}), type: 'antigravity', activity: 'steps', steps: entry.items },
        };
      }
      if (entry.kind === 'notice') {
        return {
          ...entry.step,
          facet: { ...(entry.step.facet || {}), type: 'antigravity', activity: 'notice', title: entry.title, noticeKind: entry.noticeKind },
        };
      }
      return entry.step;
    });
  }

  function renderAntigravityStep(step, allowLive, existing = null) {
    const api = window.lingerAntigravityMirror;
    const row = existing || document.createElement('div');
    const act = step.facet?.activity || '';
    row.className = 'turn-step turn-step--antigravity turn-step--ag-' + act;
    row.dataset.stepId = step.bubbleId || '';
    const busy = allowLive && turnStepBusy(step);
    if (busy) row.classList.add('busy');

    if (act === 'steps') {
      const box = document.createElement('div');
      box.className = 'ag-mobile-steps';
      for (const item of step.facet?.steps || []) {
        const st = String(item.status || 'pending');
        const line = document.createElement('div');
        line.className = 'ag-mobile-steps-item is-' + st;
        const mark = document.createElement('span');
        mark.className = 'ag-mobile-steps-mark';
        mark.textContent = st === 'done' ? '✓' : st === 'in_progress' ? '⋯' : st === 'failed' ? '✕' : st === 'skipped' ? '−' : '○';
        const text = document.createElement('span');
        text.className = 'ag-mobile-steps-title';
        text.textContent = item.title || '';
        line.append(mark, text);
        box.append(line);
      }
      row.replaceChildren(box);
      row.dataset.state = 'completed';
      return row;
    }

    if (act === 'notice') {
      const prevOpen = existing?.querySelector('details')?.open || false;
      const details = document.createElement('details');
      details.className = 'ag-mobile-group ag-mobile-notice';
      details.open = prevOpen;
      const summary = document.createElement('summary');
      summary.textContent = step.facet?.title || step.detail || '通知';
      const body = document.createElement('pre');
      body.className = 'ag-mobile-notice-body';
      body.textContent = step.detail || '';
      details.append(summary, body);
      row.replaceChildren(details);
      row.dataset.state = step.status || 'completed';
      return row;
    }

    if (act === 'group') {
      const prevOpen = existing?.querySelector('details')?.open || false;
      const details = document.createElement('details');
      details.className = 'ag-mobile-group';
      details.open = prevOpen;
      const summary = document.createElement('summary');
      summary.textContent = step.facet?.title || step.detail || '执行步骤';
      const list = document.createElement('div');
      list.className = 'ag-mobile-group-items';
      const fill = () => {
        if (list.childElementCount) return;
        for (const sub of step.facet?.steps || []) {
          const item = document.createElement('div');
          item.className = 'ag-mobile-item is-' + (api?.stepActivity?.(sub) || sub.kind || 'tool');
          if (sub.kind === 'think') {
            item.textContent = sub.detail || '';
          } else {
            const head = document.createElement('div');
            head.className = 'ag-mobile-item-head';
            head.textContent = api?.itemLabel?.(sub) || sub.label || '';
            item.append(head);
            if (window.lingerFormat && (sub.facet?.activity === 'command' || sub.facet?.activity === 'edit' || sub.expandable)) {
              const inner = document.createElement('div');
              inner.className = 'ag-mobile-item-detail';
              paintMirrorStep(inner, sub);
              item.append(inner);
            } else if (sub.detail) {
              const pre = document.createElement('div');
              pre.className = 'ag-mobile-item-sub';
              pre.textContent = sub.detail;
              item.append(pre);
            }
          }
          list.append(item);
        }
      };
      if (prevOpen) fill();
      details.addEventListener('toggle', () => { if (details.open) fill(); });
      details.append(summary, list);
      row.replaceChildren(details);
      row.dataset.state = busy ? 'loading' : step.status || 'completed';
      return row;
    }
    return null;
  }

  function renderTurnStep(step, animate = false, allowLive = true, existing = null) {
    if (step?.facet?.type === 'antigravity' && ['group', 'steps', 'notice'].includes(step.facet.activity)) {
      const rendered = renderAntigravityStep(step, allowLive, existing);
      if (rendered) return rendered;
    }
    const row = existing || document.createElement('div');
    row.className = 'turn-step turn-step--' + (step.kind || 'tool');
    row.dataset.stepId = step.bubbleId || '';
    const busy = allowLive && turnStepBusy(step);
    if (busy) row.classList.add('busy');
    const kind = row.querySelector('.turn-step-kind') || document.createElement('div');
    kind.className = 'turn-step-kind';
    if (step.kind === 'think') {
      kind.textContent = busy ? '正在思考' : step.status === 'cancelled' ? '思考已停止'
        : step.status === 'error' ? '思考中断'
          : step.durationMs != null ? '思考 · ' + (Math.round(step.durationMs / 100) / 10) + 's' : '思考完成';
    } else if (step.kind === 'text') {
      kind.textContent = '回复';
    } else {
      kind.textContent = step.facet?.activity === 'command' || step.facet?.type === 'term' ? '运行命令'
        : step.facet?.activity === 'file' || step.facet?.type === 'file' ? '文件改动'
          : lingerMobileExecutionToolName(step) || step.label || KIND_LABEL[step.kind] || step.kind;
    }
    kind.title = step.label || '';
    if (step.kind !== 'think') {
      const outcome = step.facet?.activity === 'command' || step.facet?.type === 'term'
        ? window.lingerChatgptMirror?.commandOutcome?.(step) : null;
      const state = busy ? 'loading' : outcome?.kind || step.status;
      const label = { loading: allowLive ? '进行中' : '记录同步中', error: '失败', cancelled: '已停止', 'no-match': '无匹配' }[state]
        || (outcome?.kind === 'completed' ? (outcome.exitCode === 0 ? '成功' : '已完成') : '');
      if (label) {
        const badge = document.createElement('span');
        badge.className = 'turn-step-state turn-step-state--' + state;
        badge.textContent = label;
        kind.append(badge);
      }
    }
    if (!kind.parentNode) row.append(kind);
    if (step.detail || step.facet || step.preview || step.expandable) {
      const detail = row.querySelector('.turn-step-detail') || document.createElement('div');
      detail.className = 'turn-step-detail';
      const plainStream = allowLive && step.detail && (step.kind === 'think' || step.kind === 'text' && busy);
      if (!plainStream && window.lingerFormat) {
        paintMirrorStep(detail, step);
      }
      else if (!plainStream) detail.textContent = step.detail;
      if (!detail.parentNode) row.append(detail);
      // Provider snapshots often arrive with completed status. They are still
      // new output in a replying turn, not historical content to dump at once.
      // Code, disclosure labels and status are atomic UI. Typing their text
      // breaks highlighting, creates empty lines and races archive hydration.
      if (allowLive && (step.kind === 'think' || step.kind === 'text')) turnTyping.bind(detail, step, animate, !plainStream);
    } else row.querySelector('.turn-step-detail')?.remove();
    row.dataset.presentation = row.querySelector('.linger-format-step[data-command="true"]') ? 'command' : '';
    const state = row.querySelector('.linger-format-step')?.dataset.commandOutcome || (busy ? 'loading' : step.status || '');
    row.dataset.state = !allowLive && state === 'loading' ? 'syncing' : state;
    return row;
  }

  function turnRowSignature(step, waiting) {
    const source = mirrorArchiveFeed.chatgptComplete?.generation || mirrorMeta.sourceGeneration || '';
    return (step.kind === 'think' || step.kind === 'text') && turnStepBusy(step)
      ? JSON.stringify([source, step.kind, step.label, step.status, step.live, step.durationMs, waiting])
      // A tool can append full output without changing its visible preview.
      // Retained renderers still need the new revision to revalidate that body.
      : JSON.stringify([source, step, waiting]);
  }

  function turnTextAlreadyShown(step, replies = null) {
    if (step.kind !== 'text' || !String(step.detail || '').trim()) return false;
    const messages = replies || sessionForView()?.messages || [];
    const text = lingerMobileNormalizeBody(step.detail).trim();
    for (let i = messages.length - 1; i >= 0; i--) {
      if (messages[i].role === 'user') break;
      if (messages[i].role === 'assistant' && lingerMobileNormalizeBody(messages[i].body).trim() === text) return true;
    }
    return false;
  }

  function turnAwaitingHistory(messages) {
    const meta = frame?.sessions?.find(session => session.id === view);
    const question = messages[0];
    // The first question's list preview already supplies its authoritative ID.
    // Its attachments can still be loading when we attach the execution steps.
    if (meta?.messageCount === 1 && messages.length === 1 && question?.role === 'user'
      && question.id && question.id === meta.lastMessage?.id) return false;
    return lingerMobileChatAwaitingTranscript({ sessionId: view, activeSession: frame?.activeSession,
      messageCount: meta?.messageCount, cachedCount: sessionCache.get(view)?.messages?.length });
  }

  function collectTurnExecutions(messages, awaitingEcho, awaitingTranscript) {
    if (!view || !mirrorComposer) return [];
    let cache = turnExecutionCache.get(view);
    if (awaitingEcho) {
      // Keep confirmed history visible without claiming new mirror rows for the
      // previous question while the submitted message is still in flight.
      if (cache?.composer !== mirrorComposer) return [];
      return messages.flatMap((message, index) => {
        const record = message.role === 'user' && cache.records.get(messageKey(message, index));
        return record ? [record] : [];
      });
    }
    if (awaitingTranscript) return [];
    const raw = mirrorPresentationSteps();
    const archive = currentExecutionArchive();
    const source = archive?.sourceGeneration || mirrorMeta.sourceGeneration || '';
    if (!cache || cache.composer !== mirrorComposer || source && cache.source && source !== cache.source) {
      cache = { composer: mirrorComposer, source, owners: new Map(), markers: new Map(), records: new Map() };
    }
    if (source) cache.source = source;
    turnExecutionCache.delete(view); turnExecutionCache.set(view, cache);
    while (turnExecutionCache.size > SESSION_CACHE_MAX) turnExecutionCache.delete(turnExecutionCache.keys().next().value);
    const metadata = archive || mirrorMeta;
    const turns = lingerMobileExecutionTurns(raw, messages, metadata, cache.owners, cache.markers);
    if (archive && raw !== archive.steps) {
      // A cropped live window can contain its own question marker. Keep its
      // authoritative ownership, and add earlier canonical records to their
      // transcript questions so all history remains reachable in the chat.
      const liveIds = new Set(raw.map(step => step.bubbleId));
      const archived = lingerMobileExecutionTurns(archive.steps, messages, archive, new Map(cache.owners), new Map());
      for (const previous of archived) {
        const turn = turns.find(turn => turn.userKey === previous.userKey);
        if (!turn) continue;
        const earlier = previous.steps.filter(step => !liveIds.has(step.bubbleId));
        turn.steps = earlier.concat(turn.steps);
        for (const step of earlier) if (step.bubbleId) cache.owners.set(step.bubbleId, turn.userKey);
      }
    }
    // A delayed user echo can supply a more precise timestamp boundary.
    for (const record of cache.records.values()) for (const id of record.rows.keys()) {
      if (cache.owners.get(id) !== record.userKey) record.rows.delete(id);
    }
    return turns.map(turn => {
      let record = cache.records.get(turn.userKey);
      if (!record) {
        record = { userKey: turn.userKey, rows: new Map(), steps: [], open: false, node: null, signature: '' };
        cache.records.set(turn.userKey, record);
      }
      if (turn.steps.length || turn === turns.at(-1)) record.rows = new Map(turn.steps.map(step => [step.bubbleId, step]));
      record.steps = Array.from(record.rows.values());
      record.ordinal = turn.ordinal; record.replies = turn.replies; record.interrupted = turn.interrupted;
      record.automatic = turn.message.autonomyControl === true;
      record.workflowDispatchId = turn.message.workflowDispatchId;
      return record;
    });
  }

  function executionDisplaySteps(record) {
    let steps = record.steps;
    if (window.lingerChatgptMirror && steps.some(step => window.lingerChatgptMirror.native(step))) {
      steps = window.lingerChatgptMirror.entries(steps).flatMap(entry => entry.steps || [entry.step]);
    } else if (window.lingerAntigravityMirror && steps.some(step => window.lingerAntigravityMirror.native(step))) {
      steps = antigravityMobileSteps(steps, true);
    }
    return visibleTurnSteps(steps, record);
  }

  function visibleTurnSteps(steps, record) {
    return steps.flatMap(raw => {
      const step = hydratedMirrorStep(raw);
      const shown = window.lingerChatgptMirror?.workflowReplyStep?.(step, record?.workflowDispatchId) || step;
      if (shown !== step && !shown.detail || turnTextAlreadyShown(shown, record?.replies)) return [];
      return [shown];
    });
  }

  function setExecutionSubtitle(host, record, steps) {
    host.dataset.turnUserKey = record?.userKey || '';
    const subtitle = host.querySelector('.turn-live-subtitle');
    if (!subtitle) return;
    const tools = steps.filter(step => step.kind === 'tool').length;
    const thoughts = steps.filter(step => step.kind === 'think' || /思考/.test(step.label || '')).length;
    const label = record ? '第 ' + record.ordinal + ' 轮' : '本轮';
    subtitle.textContent = label + (tools ? '  /  ' + tools + ' 项操作' : '') + (thoughts ? '  /  ' + thoughts + ' 段思考' : '');
  }

  function fitExecutionHistory(host) {
    if (!host.classList.contains('settled') || host.classList.contains('collapsed')) return;
    const body = host.querySelector('.turn-live-steps');
    if (!body) return;
    const rowsHeight = Array.from(body.children).reduce((height, row) => height + row.getBoundingClientRect().height, 0);
    const chromeHeight = Array.from(host.children).filter(node => node !== body && node.id !== 'turn-latest' && !node.hidden)
      .reduce((height, node) => height + node.getBoundingClientRect().height, 0);
    host.style.setProperty('--turn-content-height', Math.ceil(chromeHeight + rowsHeight + 24) + 'px');
  }

  function setExecutionOutcome(host, outcome) {
    host.dataset.outcome = outcome;
    host.querySelector('.activity-pulse path')?.setAttribute('d', outcome === 'error' ? 'm7 7 10 10M7 17 17 7'
      : outcome === 'warning' ? 'M12 5v9m0 3v1' : outcome === 'cancelled' ? 'M7 7h10v10H7z' : 'm5 12 4 4L19 6');
  }

  function executionHeaderMarkup() {
    return '<span class="activity-pulse" aria-hidden="true"><svg viewBox="0 0 24 24" focusable="false"><path d="m5 12 4 4L19 6"/></svg></span>'
      + '<span class="turn-live-heading"><span class="turn-live-title"><span class="turn-live-label"></span><span class="turn-live-separator" aria-hidden="true"></span><span class="turn-live-count"></span></span><span class="turn-live-subtitle"></span></span>'
      + '<span class="turn-live-status"></span><svg class="turn-live-chevron" viewBox="0 0 24 24" aria-hidden="true" focusable="false"><path d="m6 9 6 6 6-6"/></svg>';
  }

  function placePastTurnExecutions() {
    const box = $('messages'), cache = turnExecutionCache.get(view);
    if (!box || !cache || !mirrorComposer) return;
    let questions;
    for (const record of cache.records.values()) {
      if (!record.node || record.node.hidden || record.userKey === turnLiveHost.dataset.turnUserKey && !turnLiveHost.hidden) continue;
      if (!questions) {
        questions = new Map();
        for (const row of box.children) if (row.classList.contains('msg-user')) questions.set(row.dataset.msgKey, row);
      }
      const question = questions.get(record.userKey);
      if (!question) record.node.remove();
      else if (question.nextSibling !== record.node) {
        question.after(record.node);
        chatResizeObserver?.observe(record.node);
      }
    }
  }

  function renderPastTurnExecutions(records, activeRecord) {
    const cache = turnExecutionCache.get(view);
    const keep = new Set();
    for (const record of records) {
      if (record === activeRecord) { record.node?.remove(); continue; }
      if (!record.completed) { record.open = false; record.completed = true; }
      const steps = executionDisplaySteps(record);
      if (!steps.length) { record.node?.remove(); continue; }
      let host = record.node;
      if (!host) {
        host = document.createElement('section'); record.node = host;
        host.className = 'turn-live turn-history settled collapsed';
        host.dataset.msgKey = 'turn:' + view + ':' + record.userKey;
        const header = document.createElement('div'); header.className = 'turn-live-header';
        const title = document.createElement('button'); title.type = 'button'; title.className = 'turn-live-head';
        title.innerHTML = executionHeaderMarkup(); header.append(title); host.append(header);
        const body = document.createElement('div'); body.className = 'turn-live-steps'; body.tabIndex = 0;
        body.id = 'turn-history-body-' + (++turnHistorySerial); body.hidden = true; host.append(body);
        title.setAttribute('aria-controls', body.id);
        title.addEventListener('click', () => {
          if (!host.isConnected || record !== turnExecutionCache.get(view)?.records.get(record.userKey)) return;
          rememberChatPosition();
          record.open = !record.open;
          host.classList.add('disclosing');
          renderTurnLive();
        });
        host.addEventListener('transitionend', event => { if (event.propertyName === 'height') host.classList.remove('disclosing'); });
        host.addEventListener('toggle', () => fitExecutionHistory(host), true);
      }
      keep.add(host);
      const title = host.querySelector('.turn-live-head'), body = host.querySelector('.turn-live-steps');
      title.querySelector('.turn-live-label').textContent = '执行过程';
      title.querySelector('.turn-live-separator').textContent = ' · ';
      title.querySelector('.turn-live-count').textContent = steps.length + ' 步';
      const failed = steps.some(step => step.status === 'error');
      const stopped = record.stopped || !failed && steps.some(step => step.status === 'cancelled');
      const status = title.querySelector('.turn-live-status');
      const ended = record.automatic ? '本轮结束' : '已结束';
      status.textContent = record.interrupted ? '已中断' : stopped ? '已停止' : failed ? ended + ' · 有步骤失败' : ended;
      setExecutionOutcome(host, record.interrupted ? 'warning' : stopped ? 'cancelled' : failed && record.replies?.length ? 'warning' : failed ? 'error' : 'completed');
      setExecutionSubtitle(host, record, steps);
      title.setAttribute('aria-expanded', String(record.open));
      title.setAttribute('aria-label', (record.open ? '收起' : '展开') + '第 ' + record.ordinal + ' 轮执行过程，共 ' + steps.length + ' 步');
      body.setAttribute('aria-label', '第 ' + record.ordinal + ' 轮执行输出');
      // Closed history costs one summary row, not hundreds of rich renderers.
      const signature = record.open ? JSON.stringify(steps) : '';
      if (record.open && record.signature !== signature) {
        const top = body.scrollTop, restoreSelection = lingerMobileSaveSelection(body);
        const anchor = executionReadingAnchor(body.children, body.getBoundingClientRect().top, body.getBoundingClientRect().bottom);
        const anchorTop = anchor?.getBoundingClientRect().top;
        const old = new Map(Array.from(body.children).map(row => [row.dataset.stepId, row]));
        const desired = steps.map(step => {
          const signature = turnRowSignature(step, true), previous = old.get(step.bubbleId);
          const row = previous?.dataset.turnSig === signature ? previous : renderTurnStep(step, false, false, step.kind === 'tool' ? previous : null);
          row.dataset.turnSig = signature; return row;
        });
        const keepRows = new Set(desired);
        for (const row of Array.from(body.children)) if (!keepRows.has(row)) row.remove();
        desired.forEach((row, index) => { if (body.children[index] !== row) body.insertBefore(row, body.children[index] || null); });
        // A shorter preceding row can already clamp scrollTop during layout.
        // Offset the current position so that compensation is applied once.
        body.scrollTop = anchor?.isConnected ? body.scrollTop + anchor.getBoundingClientRect().top - anchorTop : top;
        restoreSelection(); record.signature = signature;
      }
      body.hidden = !record.open;
      host.classList.toggle('collapsed', !record.open); host.classList.toggle('expanded', record.open);
      host.hidden = false;
    }
    for (const node of $('messages').querySelectorAll('.turn-history')) if (!keep.has(node)) node.remove();
    if (!mirrorComposer) for (const record of cache?.records.values() || []) record.node?.remove();
    placePastTurnExecutions();
    for (const node of keep) if (node.isConnected) fitExecutionHistory(node);
  }

  let turnHistorySerial = 0;

  function turnLiveSignature(steps, pack, running, all) {
    return [
      mirrorComposer || '',
      mirrorArchiveFeed.chatgptComplete?.generation || mirrorMeta.sourceGeneration || '',
      all ? '1' : '0',
      running ? '1' : '0',
      pack.active.length,
      pack.hidden,
      mirrorMeta.totalSteps || mirrorOrder.length,
      // The formatter also consumes optional previews and body flags. Keep the
      // whole wire row, including false, missing and zero, in the render key.
      steps.map((step) => JSON.stringify(step)).join('\u0001'),
    ].join('\u0003');
  }

  /** 当前回合嵌入聊天；完整记录仍可从镜像入口打开。 */
  function renderTurnLive() {
    const messages = sessionForView()?.messages || [];
    const userKey = latestUserKey(messages);
    const awaitingEcho = sendArmFor(view)?.previousUserKey === userKey ||
      pendingSends.some(item => item.sessionId === view && !item.queued && item.previousUserKey === userKey);
    const awaitingTranscript = turnAwaitingHistory(messages);
    const records = collectTurnExecutions(messages, awaitingEcho, awaitingTranscript);
    const activeRecord = awaitingEcho ? undefined : records.at(-1);
    updateTurnLive(activeRecord, messages, userKey, awaitingEcho, awaitingTranscript);
    paintTurnLiveStatus();
    placeTurnLive();
    renderPastTurnExecutions(records, activeRecord);
    turnFollow.update();
    restoreChatPosition();
    observeChatPosition();
    renderTurnJump();
    renderExecutionSync();
  }

  function ensureTurnLiveHeader() {
    let header = turnLiveHost.querySelector('.turn-live-header');
    if (header) return { header, title: header.querySelector('.turn-live-head') };
    header = document.createElement('div');
    header.className = 'turn-live-header';
    const title = document.createElement('button');
    title.type = 'button'; title.className = 'turn-live-head';
    title.innerHTML = executionHeaderMarkup();
    let disclosureEndTimer;
    title.addEventListener('click', () => {
      if (title.disabled) return;
      const reveal = title.getAttribute('aria-expanded') !== 'true';
      turnLiveHost.classList.add('disclosing');
      clearTimeout(disclosureEndTimer);
      turnLiveAll = reveal;
      turnLiveUserCollapsed = !reveal;
      renderTurnLive();
      disclosureEndTimer = setTimeout(() => turnLiveHost.classList.remove('disclosing'), 220);
    });
    const elapsed = document.createElement('span');
    elapsed.className = 'turn-live-elapsed'; elapsed.hidden = true;
    const feedback = document.createElement('span');
    feedback.className = 'turn-live-feedback'; feedback.hidden = true;
    feedback.setAttribute('role', 'status');
    const subtitle = title.querySelector('.turn-live-subtitle');
    const meta = document.createElement('span'); meta.className = 'turn-live-meta';
    subtitle.replaceWith(meta); meta.append(subtitle, feedback, elapsed);
    header.append(title, turnStopButton);
    turnLiveHost.prepend(header);
    return { header, title };
  }

  function renderTurnStatusOnly(record, stopped) {
    const host = turnLiveHost;
    const { header, title } = ensureTurnLiveHeader();
    for (const child of Array.from(host.children)) if (child !== header) child.remove();
    title.disabled = true;
    title.setAttribute('aria-expanded', 'false'); title.removeAttribute('aria-controls');
    title.dataset.phaseLabel = stopped ? '已停止' : '正在处理';
    for (const selector of ['.turn-live-count', '.turn-live-separator', '.turn-live-status']) {
      const node = title.querySelector(selector); node.textContent = ''; node.hidden = true;
    }
    setExecutionSubtitle(host, record, []);
    setExecutionOutcome(host, stopped ? 'cancelled' : 'active');
    turnLiveCompleted = stopped;
    host.classList.remove('expanded', 'settled', 'disclosing');
    host.classList.add('status-only', 'collapsed'); host.hidden = false;
    turnLiveSig = '';
    turnFollow.bind(null);
  }

  function paintTurnLiveStatus() {
    if (context.stopped) return;
    if (stopArmedSession && stopArmedSession !== view || turnStopArmed && !turnStopMatches(turnStopArmed)) resetStopButton();
    const host = turnLiveHost;
    const active = !!view && !host.hidden && turnLiveCompleted === false;
    const runtime = runtimeStatusOf(view);
    const offline = !!$('app')?.classList.contains('is-offline');
    const stopping = turnStopMatches(turnStopTarget);
    const feedback = turnStopMatches(turnStopFeedback) ? turnStopFeedback : null;
    const title = host.querySelector('.turn-live-head');
    if (offline && stopArmedSession === view && turnStopButton.classList.contains('confirm')) resetStopButton();
    turnStopButton.hidden = !stopping && (!active || runtime?.status !== 'replying');
    turnStopButton.disabled = stopPending || offline;
    const stopText = stopPending && stopPendingSession === view ? '停止中…'
      : stopArmedSession === view && turnStopButton.classList.contains('confirm') ? '确认停止？' : '停止';
    paintStopButton(turnStopButton, stopText);
    host.setAttribute('aria-busy', String(active && !offline));
    const currentStep = active && !stopping && !offline && !host.classList.contains('collapsed')
      ? host.querySelector('.turn-step-activity') : null;
    if (currentStep !== observedTurnStep) {
      if (observedTurnStep) turnStepObserver?.unobserve(observedTurnStep);
      observedTurnStep = currentStep;
      turnStepVisible = false;
      if (currentStep) turnStepObserver?.observe(currentStep);
    }
    if (!title) return;
    const phase = active && offline ? '连接中断，正在重连' : stopping ? '正在停止…' : title.dataset.phaseLabel || '执行过程';
    const label = title.querySelector('.turn-live-label');
    if (label.textContent !== phase) label.textContent = phase;
    const disclosure = title.getAttribute('aria-expanded') === 'true' ? '收起执行记录' : '展开执行记录';
    title.setAttribute('aria-label', title.disabled ? phase : phase + '，' + disclosure);
    const activity = active && offline ? 'offline' : stopping ? 'stopping'
      : active ? turnStepVisible ? 'step' : 'header'
        : phase === '等待你的确认' ? 'waiting' : phase === '已停止' ? 'stopped' : '';
    if (turnStatusNeedsKick && active && !offline && host.dataset.activity === activity) {
      delete host.dataset.activity;
      void host.offsetWidth;
    }
    if (active && !offline) turnStatusNeedsKick = false;
    if (activity && host.dataset.activity !== activity) host.dataset.activity = activity;
    else if (!activity) delete host.dataset.activity;
    const notice = title.querySelector('.turn-live-feedback');
    const errorText = feedback?.error?.startsWith('Antigravity 停止结果待核对') ? '停止结果待核对'
      : feedback?.error ? '停止失败，可重试' : '';
    notice.hidden = !errorText;
    if (notice.textContent !== errorText) notice.textContent = errorText;
    if (errorText) notice.title = feedback.error;
    else notice.removeAttribute('title');
    const elapsed = host.querySelector('.turn-live-elapsed');
    const since = active && runtime?.status === 'replying' ? fmtSince(runtime.since) : '';
    elapsed.hidden = !since;
    const elapsedText = since ? '已 ' + since : '';
    if (elapsed.textContent !== elapsedText) elapsed.textContent = elapsedText;
  }

  setInterval(() => {
    if (view && !document.hidden && !turnLiveHost.hidden) paintTurnLiveStatus();
  }, 1000);

  function renderTurnJump() {
    const button = $('turn-jump'), box = $('messages'), thread = box?.closest('.chat-thread');
    if (!button || !box) return;
    // Keyboard/landscape can leave much less room than the visual viewport.
    const height = thread?.clientHeight || box.clientHeight;
    const limit = Math.max(48, Math.min(height - 8, Math.max(104, height * .58))) + 'px';
    if (turnLiveHost.style.getPropertyValue('--turn-panel-max-height') !== limit) turnLiveHost.style.setProperty('--turn-panel-max-height', limit);
    const panel = turnLiveHost.getBoundingClientRect(), viewport = box.getBoundingClientRect();
    button.hidden = !view || $('chat-screen').hidden || turnLiveHost.hidden || turnLiveHost.classList.contains('docked') || turnLiveHost.classList.contains('settled')
      || (panel.bottom <= viewport.bottom + 2 && panel.top >= viewport.top - 2);
  }

  function placeTurnLive() {
    const box = $('messages');
    if (!box || !turnLiveHost) return;
    const users = Array.from(box.children).filter(row => row.classList.contains('msg-user'));
    const user = turnLiveBinding?.session === view
      ? users.find(row => row.dataset.msgKey === turnLiveBinding.userKey) : users[users.length - 1];
    const dock = $('turn-dock');
    const docked = !turnLiveHost.hidden && (turnLiveCompleted === false ||
      turnLiveHost.dataset.outcome === 'cancelled' && turnStopFeedback?.stopped && turnStopMatches(turnStopFeedback));
    turnLiveHost.classList.toggle('docked', docked);
    dock.hidden = !docked;
    turnLiveHost.dataset.msgKey = 'turn:' + (view || '') + ':' + (user?.dataset.msgKey || 'initial');
    if (docked) {
      if (turnLiveHost.parentNode !== dock) dock.append(turnLiveHost);
      return;
    }
    const next = user ? user.nextSibling : null;
    if (next !== turnLiveHost && (user || turnLiveHost.parentNode !== box)) box.insertBefore(turnLiveHost, next);
  }

  function updateTurnLive(record, messages, userKey, awaitingEcho, awaitingTranscript) {
    const host = turnLiveHost;
    if (!host) return;
    const raw = mirrorPresentationSteps();
    let steps = record?.steps || [];
    const marker = raw.findLast(step => step.kind === 'user')?.bubbleId || '';
    const source = mirrorMeta.sourceGeneration || '';
    const fresh = !turnLiveBinding || turnLiveBinding.session !== view || turnLiveBinding.composer !== mirrorComposer
      || turnLiveBinding.userKey !== userKey;
    const hydrated = !fresh && turnLiveBinding.awaitingTranscript && !awaitingTranscript;
    const awaitingUser = !fresh && !!marker && !!turnLiveBinding.marker && marker !== turnLiveBinding.marker && turnLiveBinding.userKey === userKey;
    // An explicit user marker owns its entire process, including late steps.
    // Only unmarked feeds need the new-step frontier as a fallback boundary.
    const newMirrorTurn = !fresh && (turnLiveBinding.awaitingUser && turnLiveBinding.userKey !== userKey || (marker ? marker !== turnLiveBinding.marker
      : !turnLiveBinding.marker && turnLiveBinding.userKey !== userKey && steps.some(step => !turnLiveBinding.ids.has(step.bubbleId))));
    if (fresh || hydrated || newMirrorTurn) {
      turnLiveBinding = { session: view, composer: mirrorComposer, userKey, marker, source, ids: new Set(), completed: false, replying: false, awaitingUser, awaitingTranscript };
    }
    const staleTurn = turnLiveBinding.userKey !== userKey;
    if (!staleTurn) {
      for (const step of steps) turnLiveBinding.ids.add(step.bubbleId);
      if (marker) turnLiveBinding.marker = marker;
      turnLiveBinding.source = source;
    }
    if (!awaitingEcho) placeTurnLive();
    if (window.lingerChatgptMirror && steps.some(step => window.lingerChatgptMirror.native(step))) steps=window.lingerChatgptMirror.entries(steps).flatMap(entry => entry.steps || [entry.step]);
    else if (window.lingerAntigravityMirror && steps.some(step => window.lingerAntigravityMirror.native(step))) steps = antigravityMobileSteps(steps, false);
    const snap = view ? waitOf(view) : null;
    // 等待条还没画出来时，过程卡会先占住「本回合」。列表已知在等就先收起。
    const runtime = view ? runtimeStatusOf(view) : null;
    const interrupted = !awaitingEcho && !!record?.interrupted;
    const replying = runtime?.status === 'replying' && !interrupted;
    const stopping = !awaitingEcho && turnStopMatches(turnStopTarget, userKey);
    const confirmedStop = !awaitingEcho && turnStopFeedback?.stopped && turnStopMatches(turnStopFeedback, userKey);
    if (record && confirmedStop) record.stopped = true;
    const stopped = confirmedStop || !replying && record?.stopped;
    if (replying && !turnLiveBinding.replying) turnLiveBinding.completed = false;
    turnLiveBinding.replying = replying;
    const userIndex = messages.findLastIndex(message => message.role === 'user');
    if (!staleTurn && !replying && messages.slice(userIndex + 1).some(message => message.role === 'assistant' && String(message.body || '').trim())) turnLiveBinding.completed = true;
    const waiting = runtime?.status === 'waitingUser' || !sendArmFor(view) && (!!(snap && snap.front) || listKnowsWait(view));
    const runtimeActive = stopping || replying && !waiting;
    // Keep execution hidden until there is a reliable question anchor.
    const hide = !view || !mirrorComposer || awaitingTranscript || awaitingEcho || staleTurn;
    if (!hide && steps.length === 0) {
      turnLiveEmptyStreak += 1;
      if (turnLiveEmptyStreak <= 1 && turnLiveHold && turnLiveHold.composer === mirrorComposer && turnLiveHold.binding === turnLiveBinding) {
        steps = turnLiveHold.steps;
      }
    } else if (steps.length) {
      turnLiveEmptyStreak = 0;
    }
    if (hide || steps.length === 0) {
      turnTyping.reset();
      if (hide) turnLiveHold = null;
      if (awaitingEcho) turnLiveDisclosureKey = '';
      if (view && (stopped || runtimeActive)) { renderTurnStatusOnly(record, !!stopped); return; }
      if (!host.hidden || host.childElementCount) {
        host.hidden = true;
        host.replaceChildren();
      }
      turnLiveSig = '';
      return;
    }
    turnLiveHold = { composer: mirrorComposer, binding: turnLiveBinding, steps };
    steps = visibleTurnSteps(steps, record);
    if (!steps.length) {
      if (stopped || runtimeActive) { turnTyping.reset(); renderTurnStatusOnly(record, !!stopped); return; }
      host.hidden = true;
      host.replaceChildren();
      turnLiveSig = '';
      turnTyping.reset();
      return;
    }
    if (turnLiveComposer !== mirrorComposer) {
      turnLiveComposer = mirrorComposer;
      turnLiveAll = false;
      turnTyping.reset();
    }
    const pack = turnFocus(steps);
    // A completed tool can be followed by more work. Only fold a known
    // replying session when the reply ends; mirror-only clients use liveness.
    const completed = interrupted || !!stopped || !stopping && (waiting || turnLiveBinding.completed || (!replying && pack.active.length === 0));
    const awaitingConfirmation = completed && !stopped && !interrupted && waiting && !turnLiveBinding.completed;
    const disclosureKey = [host.dataset.msgKey, mirrorComposer,
      mirrorMeta.sourceGeneration || ''].join('|');
    const newDisclosure = disclosureKey !== turnLiveDisclosureKey;
    if (disclosureKey !== turnLiveDisclosureKey) {
      turnLiveDisclosureKey = disclosureKey;
      turnLiveCompleted = null;
      turnLiveAll = completed && record?.completed && record.open;
      turnLiveUserCollapsed = false;
    }
    if (completed && !confirmedStop && turnLiveCompleted !== true && !(newDisclosure && record?.completed)) turnLiveAll = false;
    if (!completed && turnLiveCompleted === true) { turnLiveAll = false; turnLiveUserCollapsed = false; }
    if (newDisclosure || completed !== turnLiveCompleted) host.classList.remove('disclosing');
    turnLiveCompleted = completed;
    const collapsed = completed && !confirmedStop ? !turnLiveAll : turnLiveUserCollapsed;
    const running = !completed && pack.active.length > 0;
    const current = pack.active[0];
    const draw = !completed || !collapsed ? steps : pack.focus;
    const automatic = !!record?.automatic;
    const hasReply = automatic && record.replies.some(message => String(message.body || '').trim());
    const sig = turnLiveSignature(steps, pack, running, turnLiveAll) + '|' + [completed, collapsed, !!stopped, interrupted, awaitingConfirmation, automatic, hasReply].join('|');
    if (sig === turnLiveSig && !host.hidden) return;
    const animate = turnLiveAnimateNew && !completed && !collapsed;
    turnLiveSig = sig;
    const restoreSelection = lingerMobileSaveSelection(host);
    // Preserve the disclosure control through mirror frames and rapid toggles:
    // replacing it resets the chevron transition, pressed state and focus.
    const { header, title } = ensureTurnLiveHeader();
    title.disabled = false;
    title.setAttribute('aria-expanded', String(!collapsed));
    title.setAttribute('aria-controls', 'turn-live-body');
    title.dataset.phaseLabel = stopped ? '已停止' : awaitingConfirmation ? '等待你的确认' : completed ? '执行过程' : !running ? '正在处理'
      : pack.active.length > 1 ? '正在执行 · ' + pack.active.length + ' 步进行中'
        : current.kind === 'think' ? '正在思考'
          : current.kind === 'text' ? '正在回复'
            : current.facet?.activity === 'command' || current.facet?.type === 'term' ? '正在运行命令'
            : '正在执行 · ' + (lingerMobileExecutionToolName(current) || current.label || KIND_LABEL[current.kind] || '工具');
    setExecutionSubtitle(host, record, steps);
    if (record) { record.open = !collapsed; record.completed = completed; }
    // A baseline turn can finish normally after reproducing failed checks.
    let outcome = 'active';
    if (interrupted) outcome = 'warning';
    else if (stopped) outcome = 'cancelled';
    else if (completed) {
      if (steps.some(step => step.status === 'error')) outcome = hasReply ? 'warning' : 'error';
      else outcome = steps.some(step => step.status === 'cancelled') ? 'cancelled' : 'completed';
    }
    setExecutionOutcome(host, outcome);
    const separator = title.querySelector('.turn-live-separator');
    separator.hidden = !completed;
    separator.textContent = completed ? ' · ' : '';
    const count = title.querySelector('.turn-live-count');
    count.hidden = !completed;
    count.textContent = completed ? steps.length + ' 步' : '';
    const status = title.querySelector('.turn-live-status');
    status.hidden = !completed || stopped || awaitingConfirmation;
    status.textContent = status.hidden ? '' : interrupted ? '已中断' : host.dataset.outcome === 'cancelled' ? '已停止' : automatic ? '本轮结束' : '已结束';
    const prevSteps = host.querySelector('.turn-live-steps');
    const body = prevSteps || document.createElement('div');
    body.id = 'turn-live-body'; body.className = 'turn-live-steps'; body.tabIndex = 0;
    body.setAttribute('aria-label', '当前回合执行输出');
    body.hidden = collapsed;
    const outcomes = mirrorOutcomeText(steps);
    const summary = document.createElement('div');
    if (outcomes) {
      summary.className = 'turn-live-outcomes';
      summary.textContent = outcomes;
      summary.hidden = collapsed;
    }
    const previousTop = body.scrollTop;
    const scrollAnchor = !turnFollow.following ? executionReadingAnchor(Array.from(body.children).filter(row => row.matches('.turn-step')), body.getBoundingClientRect().top, body.getBoundingClientRect().bottom) : null;
    const scrollAnchorTop = scrollAnchor?.getBoundingClientRect().top;
    let chip = null;
    if (completed && collapsed && pack.hidden) {
      chip = document.createElement('button');
      chip.type = 'button';
      chip.className = 'turn-done-more';
      chip.textContent = '查看全部 ' + steps.length + ' 步';
      chip.addEventListener('click', (ev) => {
        ev.stopPropagation();
        turnLiveAll = true;
        turnLiveUserCollapsed = false;
        renderTurnLive();
      });
    }
    const restoreToggleFocus = host.contains(document.activeElement)
      && (document.activeElement !== turnStopButton || completed)
      && (collapsed || document.activeElement.matches('.turn-live-head, .turn-done-more'));
    const oldRows = new Map(Array.from(prevSteps?.querySelectorAll('.turn-step') || []).map(row => [row.dataset.stepId, row]));
    const desired = chip ? [chip] : [];
    for (const step of draw) {
      const old = oldRows.get(step.bubbleId), signature = turnRowSignature(step, completed);
      const row = old?.dataset.turnSig === signature ? old : renderTurnStep(step, animate, !completed, step.kind === 'tool' ? old : null);
      row.dataset.turnSig = signature;
      const marker = row.querySelector('.turn-step-activity');
      if (running && step === current) {
        if (!marker) {
          const indicator = document.createElement('span');
          indicator.className = 'turn-step-activity';
          indicator.setAttribute('aria-hidden', 'true');
          row.prepend(indicator);
        }
      } else marker?.remove();
      if (!completed && row === old && (step.kind === 'think' || step.kind === 'text')) {
        const detail = row.querySelector('.turn-step-detail');
        const plainStream = step.detail && (step.kind === 'think' || step.kind === 'text' && turnStepBusy(step));
        if (detail) turnTyping.bind(detail, step, animate, !plainStream);
      }
      desired.push(row);
    }
    turnTyping.retain(new Set(completed ? [] : draw.map(step => String(step.bubbleId || ''))));
    // Reconcile in place: moving every row to a fresh detached body loses the
    // native scroll offset and text selection on every transport revision.
    const keep = new Set(desired);
    for (const child of Array.from(body.children)) if (!keep.has(child)) child.remove();
    desired.forEach((node, index) => { if (body.children[index] !== node) body.insertBefore(node, body.children[index] || null); });
    for (const child of Array.from(host.children)) if (child !== body && child !== header && child.id !== 'turn-latest') child.remove();
    if (host.firstElementChild !== header) host.prepend(header);
    if (outcomes) header.after(summary);
    if (body.parentNode !== host) host.append(body);
    let latest = host.querySelector('#turn-latest');
    if (!latest) {
      latest = document.createElement('button'); latest.id = 'turn-latest'; latest.type = 'button'; latest.className = 'turn-latest'; latest.hidden = true;
      latest.setAttribute('aria-label', '回到最新'); latest.title = '回到最新';
      latest.innerHTML = '<svg viewBox="0 0 24 24" aria-hidden="true" focusable="false"><path d="M12 5v14m-6-6 6 6 6-6"/></svg>';
      latest.addEventListener('click', () => turnFollow.resume()); host.append(latest);
    }
    host.classList.toggle('collapsed', collapsed);
    host.classList.toggle('expanded', !collapsed && turnLiveAll);
    host.classList.toggle('settled', completed);
    host.classList.remove('status-only');
    host.hidden = false;
    fitExecutionHistory(host);
    if (restoreToggleFocus) title.focus({ preventScroll: true });
    restoreSelection();
    if (!turnFollow.following) body.scrollTop = scrollAnchor?.isConnected ? body.scrollTop + scrollAnchor.getBoundingClientRect().top - scrollAnchorTop : previousTop;
    // A settled panel is history. Archive refreshes must keep its reading position.
    turnFollow.bind(completed ? null : body, newDisclosure || !prevSteps);
  }

  const KIND_LABEL = LINGER_MOBILE_KIND_LABEL;

  // ---- 新建会话（选窗口 → 选模型 → 第一句） ------------------------------------
  const LAST_MODEL_KEY = 'linger.mobile.lastModel.v2';
  const LAST_GROK_COMPOSE_KEY = 'linger.mobile.grokCompose.v1';
  const CHATGPT_COMPOSE_CATALOG_KEY = 'linger.mobile.chatgptComposeCatalog.v1:';
  const CHATGPT_COMPOSE_CACHE_MS = 5 * 60 * 1000;
  const CHATGPT_SILENT_COMPOSE_RECHECK_MS = 30 * 1000;
  const chatgptComposeCatalogRequests = new Map();
  let composeClients = [];
  let composeClientId = '';
  let composeModels = [];
  let composeBusy = false;
  let composeImageGeneration = 0;
  let composeImageJobs = 0;
  let composeImages = [];
  let composeModelSheetKind = 'cursor';
  let composeGrokMode = 'bypassPermissions';
  let composeGrokModeOpen = false;
  let composeAcpModes = [];
  let composeAcpParams = {};
  let composeCatalogRequest = 0;
  let composeGrokModels = [];
  let composeGrokModel = '';
  let composeAntigravityCatalog = null;
  let composeAntigravityEfforts = Object.create(null);
  let composeGrokEffort = '';
  let composeGrokServiceTier = '';
  let composeChatgptTransport = 'desktop';
  let composeChatgptCatalogScope = '';
  let composeChatgptChoiceTouched = false;
  let composeChatgptPendingChoice = null;
  let composeChatgptFallbackActive = false;
  const composeChatgptTransportChoices = new Map();
  let composeGrokModelsReady = false;
  // 当前旋钮取值 {参数id: 取值}；始终是所选模型下的一个合法组合。maxMode 由该组合的 variant 推导。
  let composeParams = {};
  let composeMaxMode = false;
  // 所选窗口最近一个对话的配置（/api/models 的 last），默认值的第一来源。
  let composeLast = null;
  let composeMode = 'agent';
  let composeModel = '';
  let composeModelsReady = false;

  function loadLastModel() {
    const empty = { model: '', maxMode: false, params: {} };
    try {
      const saved = JSON.parse(localStorage.getItem(LAST_MODEL_KEY) || 'null');
      return saved && typeof saved === 'object'
        ? { model: saved.model || '', maxMode: !!saved.maxMode, params: saved.params || {} }
        : empty;
    } catch (e) { return empty; }
  }

  function saveLastModel(model, maxMode, params) {
    localStorage.setItem(LAST_MODEL_KEY, JSON.stringify({ model, maxMode, params: params || {} }));
  }

  function loadLastGrokCompose() {
    const empty = { model: '', effort: '', mode: 'bypassPermissions', transport: 'desktop' };
    try {
      const saved = JSON.parse(localStorage.getItem(composeEngine === 'grok' ? LAST_GROK_COMPOSE_KEY : LAST_GROK_COMPOSE_KEY + ':' + composeEngine) || 'null');
      return saved && typeof saved === 'object'
        ? { model: saved.model || '', effort: saved.effort || '', modelEfforts: saved.modelEfforts, serviceTier: saved.serviceTier || '', params:saved.params||{}, mode: saved.mode || 'bypassPermissions', transport: saved.transport === 'silent' ? 'silent' : 'desktop' }
        : empty;
    } catch (e) { return empty; }
  }

  function saveLastGrokCompose() {
    localStorage.setItem(composeEngine === 'grok' ? LAST_GROK_COMPOSE_KEY : LAST_GROK_COMPOSE_KEY + ':' + composeEngine, JSON.stringify({
      model: composeGrokModel,
      effort: composeGrokEffort,
      modelEfforts: composeEngine === 'antigravity' ? composeAntigravityEfforts : undefined,
      serviceTier: composeGrokServiceTier,
      transport: composeEngine === 'chatgpt' ? composeChatgptTransport : undefined,
      mode: composeGrokMode,
      params: composeEngine === 'claude' ? composeAcpParams : undefined,
    }));
  }

  function composeFieldText(id) {
    const el = $(id);
    return el ? el.value.trim() : '';
  }

  function composeImagePayload() {
    return composeImages.map((img) => ({ name: img.name, mimeType: img.mimeType, data: img.data }));
  }

  function composeFirstTitle(text, fallback) {
    const firstLine = (String(text || '').split('\n').find((line) => line.trim()) || '').trim();
    if (firstLine) return [...firstLine].slice(0, 40).join('');
    if (composeImages.length === 1) return '图片';
    if (composeImages.length > 1) return '图片 × ' + composeImages.length;
    return fallback;
  }

  function composeByteCap() {
    return composeEngine === 'grok-bot' ? 8 * 1024 * 1024 : 12 * 1024 * 1024;
  }

  function clearComposeImages() {
    composeImageGeneration += 1;
    composeImageJobs = 0;
    composeImages = [];
    renderComposeAttachStrips();
  }

  function renderComposeAttachStrips() {
    for (const id of ['compose-attach-strip', 'compose-grok-attach-strip', 'compose-bot-attach-strip']) {
      const strip = $(id);
      if (!strip) continue;
      if (!composeImages.length) {
        strip.hidden = true;
        strip.replaceChildren();
        continue;
      }
      strip.hidden = false;
      strip.replaceChildren(...composeImages.map((img, index) => {
        const chip = document.createElement('div');
        chip.className = 'attach-chip';
        const open = document.createElement('button');
        open.type = 'button';
        open.className = 'attach-preview';
        open.setAttribute('aria-label', '查看图片');
        const pic = document.createElement('img');
        pic.src = img.preview;
        pic.alt = img.name || '图片';
        open.appendChild(pic);
        open.addEventListener('click', () => openAttachPreview(composeImages, index, open));
        const rm = document.createElement('button');
        rm.type = 'button';
        rm.className = 'attach-remove';
        rm.setAttribute('aria-label', '移除图片');
        rm.textContent = '×';
        rm.addEventListener('click', () => {
          if (composeBusy) return;
          composeImages.splice(index, 1);
          renderComposeAttachStrips();
          composeUpdateSendState();
        });
        chip.append(open, rm);
        return chip;
      }));
    }
  }

  async function addComposeImageFiles(files) {
    if (context.stopped || context.frozen) return;
    if (!files || !files.length || composeBusy) return;
    const generation = composeImageGeneration;
    const room = ATTACH_MAX - composeImages.length;
    if (room <= 0) {
      showToast('一次最多 8 张图片');
      return;
    }
    const cap = composeByteCap();
    const batch = Array.from(files).slice(0, room);
    if (files.length > room) showToast('一次最多 8 张图片');
    const tooBig = composeEngine === 'grok-bot' ? 'Grok Bot 单张图片不超过 8MB' : '单张图片不超过 12MB';
    let added = 0;
    composeImageJobs += 1;
    composeUpdateSendState();
    try {
      for (const file of batch) {
        if (file.size && file.size > Math.floor(cap * 3 / 4)) {
          showToast(tooBig);
          continue;
        }
        try {
          const image = await normalizeImageFile(file);
          if (context.stopped || context.frozen || composeBusy || generation !== composeImageGeneration) return;
          if (!image.data || image.data.length > cap) {
            showToast(tooBig);
            continue;
          }
          composeImages.push(image);
          added += 1;
        } catch (e) {
          showToast(e && e.message ? e.message : '这张图加不上');
        }
      }
      if (added) {
        context.scheduleSave();
        renderComposeAttachStrips();
      }
    } finally {
      if (generation === composeImageGeneration) {
        composeImageJobs = Math.max(0, composeImageJobs - 1);
        composeUpdateSendState();
      }
    }
  }

  function insertTextareaPlain(el, text) {
    if (!el || !text) return;
    const start = el.selectionStart || 0;
    const end = el.selectionEnd || 0;
    const value = el.value || '';
    el.value = value.slice(0, start) + text + value.slice(end);
    const pos = start + text.length;
    try { el.setSelectionRange(pos, pos); } catch (e) { /* 旧 WebView 可能没有选区 */ }
  }

  function composePasteImages(ev) {
    if (composeBusy) { ev.preventDefault(); return; }
    const files = lingerMobileFilesFromClipboard(ev.clipboardData);
    if (!files.length) return;
    ev.preventDefault();
    const plain = ev.clipboardData && ev.clipboardData.getData
      ? ev.clipboardData.getData('text/plain')
      : '';
    if (plain) insertTextareaPlain(ev.target, plain);
    addComposeImageFiles(files);
  }

  function composeModelRow(name) {
    return composeModels.find((m) => m.name === name) || null;
  }

  let composeCloseGen = 0;
  let composeOrigin = null;
  let composeModelOpener = null;
  let releaseComposeBackground = null;
  let releaseComposeModelBackground = null;
  function composeSetStatus(text, isError) {
    const el = $('compose-status');
    if (!el) return;
    // Creation progress lives in the submit button; only failures need a note.
    el.hidden = !text || !isError;
    el.textContent = isError ? text || '' : '';
    el.classList.toggle('error', !!isError);
  }

  function composeFailureText(error) {
    const text = String(error && error.message || error || '');
    if (text.includes('auth')) return '';
    if (error && error.serverResponse && text.trim()) return text.trim();
    return '连不上桌面端';
  }

  function composeSendLabel() {
    if (composeBusy) return '正在创建';
    if (composeImageJobs > 0) return '正在处理图片';
    if (composeEngine === 'grok-bot') {
      return (composeFieldText('compose-bot-text') || composeImages.length) ? '创建并发送' : '创建会话';
    }
    if (['grok', 'claude', 'kiro', 'kiro-ide'].includes(composeEngine)) {
      return (composeFieldText('compose-grok-text') || composeImages.length) ? '创建并发送' : '创建会话';
    }
    if (composeEngine === 'antigravity' || composeEngine === 'chatgpt') {
      return (composeFieldText('compose-grok-text') || composeImages.length) ? '创建并发送' : '创建会话';
    }
    if (composeCursorFromGroup) {
      return (composeFieldText('compose-text') || composeImages.length) ? '创建并发送' : '创建会话';
    }
    return '发出并开始';
  }

  function composeSetBusy(busy) {
    if (busy && !composeBusy) {
      // Invalidate pending image reads before taking ownership of this form.
      composeImageGeneration += 1;
      closeComposePickSelects();
      closeComposeModelSheet();
      if (cmdTrigger?.dataset.composeCommand) closeCmdSheet();
      const focused = document.activeElement;
      if ($('compose-sheet')?.contains(focused)) focused.blur();
    }
    composeBusy = busy;
    composeUpdateSendState();
  }

  function composeProjectReady() {
    return !!composeGrokCwd && composeGrokModelsReady && !composeUnavailableWorkspaces.has(composeGrokCwd);
  }

  function composeUpdateSendState() {
    // Native fieldset semantics also lock controls added by async renderers,
    // without overwriting each control's own availability when we unlock.
    const fields = $('compose-fields');
    if (fields) fields.disabled = composeBusy;
    const close = $('compose-close');
    if (close) close.disabled = composeBusy;
    const btn = $('compose-send');
    if (!btn) return;
    const pending = composeBusy || composeImageJobs > 0;
    let disabled = pending;
    if (!pending) {
      if (composeEngine === 'grok-bot') disabled = !composeAgentId;
      else if (['grok', 'chatgpt', 'claude', 'kiro', 'kiro-ide', 'antigravity'].includes(composeEngine)) disabled = !composeProjectReady();
      else if (composeCursorFromGroup) disabled = !composeClientId;
      else disabled = !composeClientId || (!composeFieldText('compose-text') && !composeImages.length);
    }
    btn.disabled = disabled;
    btn.classList.toggle('is-busy', pending);
    btn.setAttribute('aria-busy', pending ? 'true' : 'false');
    window.lingerInteractions?.busy(btn, pending);
    const transportChoices = $('compose-chatgpt-transport');
    if (transportChoices) transportChoices.querySelectorAll('button').forEach((button) => { button.disabled = composeBusy; });
    const label = composeSendLabel();
    if (pending) {
      if (window.lingerInteractions?.busy) { btn.textContent = label; return; }
      btn.replaceChildren();
      const spin = document.createElement('span');
      spin.className = 'spinner';
      spin.setAttribute('aria-hidden', 'true');
      btn.append(spin, document.createTextNode(label));
      return;
    }
    btn.textContent = label;
  }

  function syncComposeSheetForEngine() {
    const cursorBlock = $('compose-cursor-block');
    const botBlock = $('compose-bot-block');
    const grokBlock = $('compose-grok-block');
    if (cursorBlock) cursorBlock.hidden = composeEngine !== 'cursor';
    if (botBlock) botBlock.hidden = composeEngine !== 'grok-bot';
    const workspaceEngine = ['grok', 'chatgpt', 'claude', 'kiro', 'kiro-ide', 'antigravity'].includes(composeEngine);
    if (grokBlock) grokBlock.hidden = !workspaceEngine;
    syncComposeGrokChrome();
  }

  /** 共用项目输入页；模式仅 Grok 使用，桌面引擎也提供模型选择。 */
  function saveComposeChatgptTransportOnly() {
    const key = composeEngine === 'grok' ? LAST_GROK_COMPOSE_KEY : LAST_GROK_COMPOSE_KEY + ':' + composeEngine;
    try {
      const saved = JSON.parse(localStorage.getItem(key) || 'null');
      const next = saved && typeof saved === 'object' ? saved : {};
      next.transport = composeChatgptTransport;
      localStorage.setItem(key, JSON.stringify(next));
    } catch {}
  }

  function renderComposeChatgptTransport() {
    const block = $('compose-chatgpt-transport-block');
    const choices = $('compose-chatgpt-transport');
    const note = $('compose-chatgpt-transport-note');
    if (!block || !choices) return;
    block.hidden = composeEngine !== 'chatgpt';
    if (block.hidden) return;
    choices.replaceChildren();
    for (const item of [{ id: 'desktop', label: '桌面兼容' }, { id: 'silent', label: '静默后台' }]) {
      const button = document.createElement('button');
      button.type = 'button';
      button.className = 'status-chip' + (item.id === composeChatgptTransport ? ' on' : '');
      button.textContent = item.label;
      button.dataset.chatgptTransport = item.id;
      button.setAttribute('aria-pressed', item.id === composeChatgptTransport ? 'true' : 'false');
      button.disabled = composeBusy;
      button.addEventListener('click', () => {
        if (composeBusy) return;
        const hadFocus = document.activeElement === button;
        if (composeChatgptTransport === item.id) return;
        const prev = composeGrokModel ? {
          model: composeGrokModel,
          effort: composeGrokEffort,
          serviceTier: composeGrokServiceTier,
          fromTransport: composeChatgptTransport,
          touched: composeChatgptChoiceTouched,
        } : null;
        if (prev && !composeChatgptFallbackActive) composeChatgptTransportChoices.set(composeChatgptTransport, prev);
        composeChatgptPendingChoice = (composeChatgptFallbackActive && composeChatgptTransportChoices.get(item.id))
          || prev
          || composeChatgptTransportChoices.get(item.id)
          || null;
        composeChatgptFallbackActive = false;
        composeChatgptTransport = item.id;
        saveComposeChatgptTransportOnly();
        syncComposeSheetForEngine();
        closeComposeModelSheet();
        loadComposeGrokModels();
        if (hadFocus) choices.querySelector('[data-chatgpt-transport="' + item.id + '"]').focus();
      });
      choices.append(button);
    }
    if (note) note.textContent = composeChatgptTransport === 'silent'
      ? '后台运行，保持桌面窗口不动。'
      : '通过 ChatGPT 桌面窗口发送。';
  }

  function syncComposeGrokChrome() {
    renderComposeChatgptTransport();
    const antigravityNote = $('compose-antigravity-note');
    const attach = $('compose-grok-attach-btn');
    const tools = $('compose-grok-tools');
    const bar = $('compose-grok-bar');
    const grok = composeEngine === 'grok';
    const antigravity = composeEngine === 'antigravity';
    const chatgpt = composeEngine === 'chatgpt';
    const kiro = composeEngine === 'kiro';
    if (antigravityNote) antigravityNote.hidden = !antigravity;
    if (attach) attach.hidden = false;
    if (tools) tools.hidden = !grok && !antigravity && !chatgpt && !kiro && composeEngine !== 'claude';
    if (bar) bar.hidden = false;
  }

  function placePickSelectMenu(trigger, menu) {
    const sheet = $('compose-sheet');
    if (!trigger || !menu || !sheet || trigger.hidden) return;
    const rect = trigger.getBoundingClientRect();
    const host = sheet.getBoundingClientRect();
    if (rect.width < 1) return;
    const gap = 6;
    const below = host.bottom - rect.bottom - gap - 8;
    const above = rect.top - host.top - gap - 8;
    const openUp = below < 120 && above > below;
    const room = openUp ? above : below;
    menu.style.left = Math.max(8, rect.left - host.left) + 'px';
    menu.style.width = rect.width + 'px';
    menu.style.maxHeight = Math.max(72, Math.min(240, room)) + 'px';
    if (openUp) {
      menu.style.top = 'auto';
      menu.style.bottom = (host.bottom - rect.top + gap) + 'px';
    } else {
      menu.style.bottom = 'auto';
      menu.style.top = (rect.bottom - host.top + gap) + 'px';
    }
  }

  function applyPickSelect(field, trigger, menu, open) {
    if (!field || !trigger || !menu) return;
    const show = !!open && !trigger.hidden;
    field.classList.toggle('is-open', show);
    trigger.setAttribute('aria-expanded', show ? 'true' : 'false');
    menu.hidden = !show;
    if (show) placePickSelectMenu(trigger, menu);
  }

  function syncComposePickSelects() {
    applyPickSelect($('compose-clients-field'), $('compose-clients-trigger'), $('compose-clients'), composeClientsOpen);
    applyPickSelect($('compose-grok-workspace-field'), $('compose-grok-workspace-trigger'), $('compose-grok-workspaces'), composeGrokWorkspaceOpen);
  }

  function closeComposePickSelects() {
    composeClientsOpen = false;
    composeGrokWorkspaceOpen = false;
    syncComposePickSelects();
  }

  function setComposeClientsPlaceholder(text) {
    composeClientsOpen = false;
    const trigger = $('compose-clients-trigger');
    const empty = $('compose-clients-empty');
    const menu = $('compose-clients');
    if (trigger) trigger.hidden = true;
    if (empty) {
      empty.hidden = false;
      empty.textContent = text;
    }
    if (menu) menu.replaceChildren();
    syncComposePickSelects();
  }

  function grokWorkspaceKey(path) {
    return String(path || '').replace(/\\/g, '/').replace(/\/+$/, '').toLowerCase();
  }

  function grokWorkspaceLabel(path) {
    const parts = String(path || '').replace(/\\/g, '/').split('/').filter(Boolean);
    return parts[parts.length - 1] || path;
  }

  function grokWorkspacesFromFrame() {
    const sessions = (frame && frame.sessions) || [];
    const seen = new Set();
    const out = [];
    for (const session of sessions) {
      const path = lingerMobileAuthoritativeWorkspace(session);
      const trimmed = String(path || '').trim();
      if (!trimmed) continue;
      const key = grokWorkspaceKey(trimmed);
      if (seen.has(key)) continue;
      seen.add(key);
      out.push(trimmed);
    }
    out.sort((a, b) => grokWorkspaceLabel(a).localeCompare(grokWorkspaceLabel(b), 'zh'));
    return out;
  }

  function renderComposeGrokWorkspaces() {
    const list = $('compose-grok-workspaces');
    const trigger = $('compose-grok-workspace-trigger');
    const empty = $('compose-grok-workspace-empty');
    if (!list) return;
    let paths = grokWorkspacesFromFrame();
    if (composeGrokCwd && !paths.some((path) => grokWorkspaceKey(path) === grokWorkspaceKey(composeGrokCwd))) {
      paths = [composeGrokCwd].concat(paths);
    }
    if (!paths.length) {
      composeGrokWorkspaceOpen = false;
      if (trigger) trigger.hidden = true;
      if (empty) empty.hidden = false;
      list.replaceChildren();
      syncComposePickSelects();
      return;
    }
    if (trigger) trigger.hidden = false;
    if (empty) empty.hidden = true;
    const name = $('compose-grok-workspace-name');
    const pathEl = $('compose-grok-workspace-path');
    const current = paths.find((path) => grokWorkspaceKey(path) === grokWorkspaceKey(composeGrokCwd)) || '';
    const choiceLabel = (path) => lingerMobileWorkspaceChoiceLabel(
      path,
      lingerMobileBranchForWorkspace(path, frame && frame.sessions),
    );
    if (name) name.textContent = current ? choiceLabel(current) : '选择项目';
    if (pathEl) pathEl.textContent = current || '';
    list.replaceChildren(...paths.map((path) => {
      const on = grokWorkspaceKey(path) === grokWorkspaceKey(composeGrokCwd);
      const item = document.createElement('button');
      item.type = 'button';
      item.className = 'pick-item' + (on ? ' selected' : '');
      item.dataset.workspace = path;
      item.setAttribute('role', 'option');
      item.setAttribute('aria-selected', on ? 'true' : 'false');
      const main = document.createElement('div');
      main.className = 'pick-main';
      const nameEl = document.createElement('div');
      nameEl.className = 'pick-name';
      nameEl.textContent = choiceLabel(path);
      const subEl = document.createElement('div');
      subEl.className = 'pick-sub';
      subEl.textContent = path;
      main.append(nameEl, subEl);
      const status = document.createElement('span');
      status.className = 'pick-tag pick-tag-unavailable';
      status.textContent = '目录不可用';
      item.append(main, status);
      item.addEventListener('click', () => {
        composeGrokCwd = path;
        composeGrokWorkspaceOpen = false;
        renderComposeGrokWorkspaces();
        composeUpdateSendState();
      });
      return item;
    }));
    paintComposeWorkspaceAvailability();
    syncComposePickSelects();
  }

  function paintComposeWorkspaceAvailability() {
    const trigger = $('compose-grok-workspace-trigger');
    const badge = $('compose-grok-workspace-unavailable');
    badge.hidden = !composeUnavailableWorkspaces.has(composeGrokCwd);
    if (badge.hidden) trigger.removeAttribute('aria-describedby');
    else trigger.setAttribute('aria-describedby', badge.id);
    for (const item of $('compose-grok-workspaces').children) {
      item.disabled = composeUnavailableWorkspaces.has(item.dataset.workspace);
      item.querySelector('.pick-tag-unavailable').hidden = !item.disabled;
    }
  }

  async function loadComposeWorkspaceAvailability(openGen) {
    try {
      const res = await api('/api/compose/workspace-availability', undefined, { background: true, cache: 'no-store' });
      if (openGen !== composeCloseGen || !Array.isArray(res?.unavailableWorkspaces)) return;
      composeUnavailableWorkspaces = new Set(res.unavailableWorkspaces);
      paintComposeWorkspaceAvailability();
      composeUpdateSendState();
    } catch (e) { /* Older or temporarily offline hosts leave availability unknown. */ }
  }

  function renderComposeAgents() {
    const list = $('compose-agents');
    const note = $('compose-bot-note');
    if (!list) return;
    if (note) {
      note.hidden = !grokBotAgentsNote || !grokBotAgents.length;
      note.textContent = grokBotAgentsNote || '';
    }
    if (!grokBotAgents.length) {
      list.replaceChildren(Object.assign(document.createElement('div'), {
        className: 'pick-empty',
        textContent: grokBotAgentsNote || '没有 Bot Agent。请在电脑启动 Grok Bot 后重试。',
      }));
      return;
    }
    list.replaceChildren(...grokBotAgents.map((agent) => {
      const item = document.createElement('button');
      item.type = 'button';
      item.className = 'pick-item' + (agent.id === composeAgentId ? ' selected' : '');
      item.dataset.agentId = agent.id;
      const main = document.createElement('div');
      main.className = 'pick-main';
      const name = document.createElement('div');
      name.className = 'pick-name';
      name.textContent = agent.name || agent.id;
      const subEl = document.createElement('div');
      subEl.className = 'pick-sub';
      subEl.textContent = agent.id
        + (agent.source ? ' · ' + agent.source : '');
      main.append(name, subEl);
      item.append(main);
      if (agent.selected) {
        const tag = document.createElement('span');
        tag.className = 'pick-tag';
        tag.textContent = '当前';
        item.appendChild(tag);
      }
      item.addEventListener('click', () => {
        composeAgentId = agent.id;
        renderComposeAgents();
        composeUpdateSendState();
      });
      return item;
    }));
  }

  function grokEffortsOf(modelName) {
    const row = composeGrokModels.find((item) => item.name === modelName);
    return row && Array.isArray(row.efforts) ? row.efforts : [];
  }

  function antigravityPickerState(state) {
    return state?.engine === 'antigravity' && state.picker ? { ...state, ...state.picker, nativeModels: state.models } : state;
  }

  function snapGrokEffort(modelName, want) {
    const efforts = grokEffortsOf(modelName).filter(item => composeEngine !== 'antigravity' || !item.disabled);
    if (!efforts.length) {
      composeGrokEffort = ['chatgpt','antigravity'].includes(composeEngine) ? '' : want || '';
      return;
    }
    if (want && efforts.some((item) => item.id === want)) {
      composeGrokEffort = want;
      return;
    }
    const fallback = efforts.find((item) => item.default) || efforts[0];
    composeGrokEffort = fallback ? fallback.id : '';
  }

  function setComposeGrokModeOpen(open) {
    composeGrokModeOpen = !!open;
    renderComposeGrokModeRow();
  }

  function renderComposeGrokModeRow() {
    const row = $('compose-grok-mode-row');
    const peek = $('compose-grok-mode-peek');
    if (!row) return;
    const modes = composeEngine === 'grok'
      ? [{id:'default',label:'正常'},{id:'plan',label:'计划'},{id:'auto',label:'自动'},{id:'bypassPermissions',label:'始终批准'}]
      : composeEngine === 'claude' ? composeAcpModes : [];
    if (!modes.length) {
      row.hidden = true;
      if (peek) peek.hidden = true;
      return;
    }
    const chips = row.querySelector('.mode-chips');
    if (chips) chips.replaceChildren(...modes.map(mode => {
      const button = document.createElement('button');
      button.type = 'button';
      button.className = 'status-chip';
      button.dataset.mode = mode.id;
      button.textContent = mode.label || mode.name || mode.id;
      button.disabled = composeBusy;
      button.setAttribute('aria-pressed', String(mode.id === composeGrokMode));
      return button;
    }));
    row.hidden = !composeGrokModeOpen;
    row.querySelectorAll('[data-mode]').forEach((btn) => {
      btn.classList.toggle('on', btn.getAttribute('data-mode') === composeGrokMode);
    });
    if (peek) {
      peek.hidden = composeGrokModeOpen;
      const selected = modes.find(mode => mode.id === composeGrokMode);
      peek.textContent = selected ? selected.label || selected.name || selected.id : '客户端默认模式';
      peek.title = '展开模式';
    }
  }

  function composeGrokModelChip() {
    const row = composeGrokModels.find((item) => item.name === composeGrokModel);
    const name = (row && row.label) || composeGrokModel || '';
    if (!name || name === '模型') return '';
    const effort = grokEffortsOf(composeGrokModel).find((item) => item.id === composeGrokEffort);
    const effortLabel = effort
      ? (effort.label || effort.id)
      : (!composeGrokModelsReady ? (composeGrokEffort || '') : '');
    const tier = grokServiceTiersOf(composeGrokModel).find((item) => item.value === composeGrokServiceTier);
    const extras = composeEngine === 'claude' ? (row?.params||[]).map(def=>{
      const selected=(def.values||[]).find(value=>value.value===composeAcpParams[def.id]);
      return selected ? (def.name||def.id)+': '+(selected.label||selected.value) : '';
    }) : [];
    return [name, effortLabel, tier && tier.label,...extras].filter(Boolean).join(' · ');
  }

  function renderComposeGrokModelTrigger() {
    const peek = $('compose-grok-model-peek');
    if (!peek) return;
    if (!['grok', 'chatgpt', 'antigravity', 'kiro', 'claude'].includes(composeEngine)) {
      peek.hidden = true;
      return;
    }
    peek.hidden = false;
    const text = composeGrokModelChip();
    const loading = !composeGrokModelsReady;
    peek.classList.toggle('is-loading', loading);
    peek.setAttribute('aria-busy', loading ? 'true' : 'false');
    peek.disabled = loading || !composeGrokModels.length;
    peek.textContent = text || (loading ? '正在读取…' : '选择模型');
    peek.title = loading ? '正在读取模型和档位' : '选择模型和档位';
  }

  function renderComposeGrokEfforts() {
    const box = $('compose-grok-effort');
    const block = $('compose-grok-effort-block');
    if (!box) return;
    const efforts = grokEffortsOf(composeGrokModel);
    const sheet = $('compose-model-sheet');
    const show = composeModelSheetKind === 'grok' && efforts.length > 0 && sheet && !sheet.hidden;
    if (block) block.hidden = !show;
    const selected = composeGrokModels.find(row=>row.name===composeGrokModel);
    const heading = selected?.effortHeading || (['chatgpt','antigravity'].includes(composeEngine) ? '推理强度' : '推理档位');
    if (block) block.querySelector('.field-label').textContent = heading;
    if (composeEngine === 'antigravity') {
      box.setAttribute('role', 'group');
      box.setAttribute('aria-label', heading);
    } else {
      box.removeAttribute('role');
      box.removeAttribute('aria-label');
    }
    box.replaceChildren(...efforts.map((item) => {
      const chip = document.createElement('button');
      chip.type = 'button';
      chip.className = 'status-chip' + (item.id === composeGrokEffort ? ' on' : '');
      chip.dataset.effort = item.id;
      chip.setAttribute('aria-pressed', String(item.id === composeGrokEffort));
      chip.textContent = item.label || item.id;
      chip.disabled = composeEngine === 'antigravity' && (item.disabled === true || efforts.length === 1);
      if (item.description) chip.title = item.description;
      chip.addEventListener('click', () => {
        if (composeEngine === 'chatgpt') { composeChatgptChoiceTouched = true; composeChatgptFallbackActive = false; }
        composeGrokEffort = item.id;
        if (composeEngine === 'antigravity') composeAntigravityEfforts[composeGrokModel] = item.id;
        renderComposeGrokEfforts();
        renderComposeGrokModelTrigger();
      });
      return chip;
    }));
    renderComposeGrokServiceTiers();
  }

  function grokServiceTiersOf(model) {
    const row = composeGrokModels.find((item) => item.name === model);
    const def = row && (row.params || []).find((item) => item.id === 'serviceTier');
    return composeEngine === 'chatgpt' && def ? def.values || [] : [];
  }

  function snapGrokServiceTier(want) {
    const values = grokServiceTiersOf(composeGrokModel);
    composeGrokServiceTier = values.some((item) => item.value === want) ? want : (values.find(item => item.default) || values[0])?.value || '';
  }

  function renderComposeGrokServiceTiers() {
    const block = $('compose-chatgpt-speed-block');
    const box = $('compose-chatgpt-speed');
    if (!block || !box) return;
    if (composeEngine === 'claude') {
      const model = composeGrokModels.find(row=>row.name===composeGrokModel);
      const defs=(model?.params||[]).filter(def=>def.values?.length);
      block.hidden = composeModelSheetKind !== 'grok' || !defs.length || $('compose-model-sheet').hidden;
      block.querySelector('.field-label').textContent=defs.length===1?(defs[0].name||defs[0].id):'模型设置';
      const note=block.querySelector('.field-note');
      if(note){note.textContent=defs.map(def=>def.tooltip).filter(Boolean).join('；');note.hidden=!note.textContent;}
      box.replaceChildren(...defs.flatMap(def=>{
        const nodes=[];
        if(defs.length>1){const name=document.createElement('span');name.textContent=def.name||def.id;nodes.push(name);}
        for(const item of def.values){
          const button=document.createElement('button');button.type='button';
          button.className='status-chip'+(composeAcpParams[def.id]===item.value?' on':'');
          button.dataset.acpParam=def.id;button.dataset.value=item.value;button.textContent=item.label||item.value;
          button.setAttribute('aria-pressed',String(composeAcpParams[def.id]===item.value));
          if(def.tooltip)button.title=def.tooltip;
          button.addEventListener('click',()=>{composeAcpParams[def.id]=item.value;renderComposeGrokServiceTiers();renderComposeGrokModelTrigger();});
          nodes.push(button);
        }
        return nodes;
      }));
      return;
    }
    const values = grokServiceTiersOf(composeGrokModel);
    const model = composeGrokModels.find(item => item.name === composeGrokModel);
    const def = model?.params?.find(item => item.id === 'serviceTier');
    const label = block.querySelector('.field-label');
    if (label && def?.name) label.textContent = def.name;
    const note = block.querySelector('.field-note');
    if (note) { note.textContent = values.find(item=>item.value===composeGrokServiceTier)?.description || '';note.hidden=!note.textContent; }
    block.hidden = composeModelSheetKind !== 'grok' || !values.length || $('compose-model-sheet').hidden;
    box.replaceChildren(...values.map((item) => {
      const chip = document.createElement('button');
      chip.type = 'button';
      chip.className = 'status-chip' + (item.value === composeGrokServiceTier ? ' on' : '');
      chip.dataset.serviceTier = item.value;
      chip.setAttribute('aria-pressed', String(item.value === composeGrokServiceTier));
      chip.textContent = item.label || item.value;
      if (item.description) chip.title = item.description;
      chip.addEventListener('click', () => {
        composeChatgptChoiceTouched = true;
        composeChatgptFallbackActive = false;
        composeGrokServiceTier = item.value;
        renderComposeGrokServiceTiers();
        renderComposeGrokModelTrigger();
      });
      return chip;
    }));
  }

  function snapComposeAcpParams(want) {
    const model=composeGrokModels.find(row=>row.name===composeGrokModel),next={};
    for(const def of model?.params||[]){
      const choice=(def.values||[]).find(item=>item.value===want?.[def.id])
        ||(def.values||[]).find(item=>item.default)||def.values?.[0];
      if(choice)next[def.id]=choice.value;
    }
    composeAcpParams=next;
  }

  function chatgptComposeCatalogScope(transport) {
    return frame?.chatgptComposeCatalogScopes?.[transport] || '';
  }

  function refreshComposeCatalogIfAccountChanged() {
    if (composeChatgptCatalogScope === chatgptComposeCatalogScope(composeChatgptTransport)) return false;
    closeComposeModelSheet();
    loadComposeGrokModels();
    return true;
  }

  function cachedComposeChatgptCatalog(transport, scope) {
    if (!scope) return null;
    try {
      const cached = JSON.parse(localStorage.getItem(CHATGPT_COMPOSE_CATALOG_KEY + transport) || 'null');
      const age = Date.now() - cached?.at;
      if (cached?.payload?.catalogScope === scope && age >= 0 && age < CHATGPT_COMPOSE_CACHE_MS
          && modelRows(cached.payload).some(row => row?.id || row?.name)) return cached;
    } catch {}
    return null;
  }

  function readComposeChatgptCatalog(transport, scope, background) {
    const key = transport + ':' + scope;
    const pending = chatgptComposeCatalogRequests.get(key);
    if (pending) return pending;
    const read = api('/api/chatgpt/models?transport=' + encodeURIComponent(transport), undefined, {
      background, cache: 'no-store', signal: context.life.signal,
    }).then(payload => {
      if (!payload || payload.ok === false) throw new Error(payload?.error || 'ChatGPT 模型读取失败');
      if (scope && payload.catalogScope === scope && scope === chatgptComposeCatalogScope(transport)
          && !context.stopped && !context.frozen && modelRows(payload).some(row => row?.id || row?.name)) {
        try { localStorage.setItem(CHATGPT_COMPOSE_CATALOG_KEY + transport, JSON.stringify({ at: Date.now(), payload })); }
        catch {}
      }
      return payload;
    }).finally(() => chatgptComposeCatalogRequests.delete(key));
    chatgptComposeCatalogRequests.set(key, read);
    return read;
  }

  async function loadComposeGrokModels() {
    const request = ++composeCatalogRequest;
    const engine = composeEngine, generation = composeCloseGen;
    const transport = composeChatgptTransport;
    const scope = engine === 'chatgpt' ? chatgptComposeCatalogScope(transport) : '';
    const isCurrent = () => request === composeCatalogRequest && engine === composeEngine
      && generation === composeCloseGen && !context.stopped && !context.frozen && !composeBusy;
    const cached = engine === 'chatgpt' ? cachedComposeChatgptCatalog(transport, scope) : null;
    composeChatgptCatalogScope = scope;
    if (!composeChatgptPendingChoice) composeChatgptChoiceTouched = false;
    composeSetStatus('');
    if (cached) {
      applyComposeGrokModels(cached.payload, false, true);
      if (transport === 'silent' && Date.now() - cached.at < CHATGPT_SILENT_COMPOSE_RECHECK_MS) return;
    } else {
      composeGrokModels = [];
      composeGrokModel = '';
      composeGrokEffort = '';
      composeGrokServiceTier = '';
      composeGrokModelsReady = false;
      composeUpdateSendState();
      renderComposeGrokModelTrigger();
    }
    let payload = null;
    try {
      if (composeEngine === 'claude') {
        payload = await api('/api/claude/models');
        if (!payload || payload.ok === false) throw new Error(payload?.error || 'Claude 模型读取失败');
      } else if (composeEngine === 'kiro') {
        payload = await api('/api/kiro/models');
        if (!payload || payload.ok === false) throw new Error(payload?.error || 'Kiro 模型读取失败');
      } else if (composeEngine === 'kiro-ide') {
        payload = { models: [], modes: [] };
      } else if (composeEngine === 'antigravity') {
        payload = antigravityPickerState(await api('/api/antigravity/models'));
        if (!payload || payload.ok === false) throw new Error(payload?.error || 'Antigravity 模型读取失败');
      } else if (composeEngine === 'chatgpt') {
        payload = await readComposeChatgptCatalog(transport, scope, !!cached);
      } else {
        payload = await api('/api/grok/models');
      }
    } catch (e) {
      if (!isCurrent()) return;
      if (cached) {
        try { localStorage.removeItem(CHATGPT_COMPOSE_CATALOG_KEY + transport); } catch {}
      }
      composeSetStatus('模型读取失败，将沿用客户端默认设置。' + String(e.message || e), true);
      payload = null;
    }
    if (!isCurrent()) return;
    if (cached && payload?.catalogScope === scope && !$('compose-model-sheet').hidden) {
      // Keep the open picker stable. The refreshed catalog is saved for the next open.
      return;
    }
    applyComposeGrokModels(payload, !!cached && payload?.catalogScope === scope && composeChatgptChoiceTouched, false);
  }

  function applyComposeGrokModels(payload, keepChatgptChoice = false, fromCache = false) {
    composeAntigravityCatalog = composeEngine === 'antigravity' ? payload : null;
    const rows = payload && Array.isArray(payload.models) ? payload.models : [];
    composeGrokModels = rows.map((row) => ({
      name: row.id || row.name || '',
      label: row.label || row.name || row.id || '',
      disabled: row.disabled === true,
      efforts: Array.isArray(row.efforts) ? row.efforts : [],
      effortHeading: row.effortHeading,
      params: Array.isArray(row.params) ? row.params : [],
    })).filter((row) => row.name);
    if (composeEngine === 'chatgpt' && composeChatgptPendingChoice) {
      const want = composeChatgptPendingChoice;
      if (!composeGrokModels.length) {
        if (!fromCache) composeChatgptPendingChoice = null;
        composeGrokModel = '';
        composeGrokEffort = '';
        composeGrokServiceTier = '';
        composeGrokModelsReady = true;
        composeUpdateSendState();
        renderComposeGrokModeRow();
        renderComposeGrokModelTrigger();
        renderComposeGrokEfforts();
        return;
      }
      const transportName = t => t === 'silent' ? '静默后台' : '桌面兼容';
      const warnings = [];
      const matched = composeGrokModels.find(row => row.name === want.model && !row.disabled);
      if (matched) {
        composeGrokModel = matched.name;
        composeChatgptChoiceTouched = true;
        if (want.effort) {
          if (grokEffortsOf(composeGrokModel).some(item => item.id === want.effort)) {
            composeGrokEffort = want.effort;
          } else {
            snapGrokEffort(composeGrokModel, payload?.effort || '');
            warnings.push(transportName(composeChatgptTransport) + '不支持推理强度「' + want.effort + '」（已改为默认）');
          }
        } else {
          snapGrokEffort(composeGrokModel, payload?.effort || '');
        }
        if (want.serviceTier) {
          if (grokServiceTiersOf(composeGrokModel).some(item => item.value === want.serviceTier)) {
            composeGrokServiceTier = want.serviceTier;
          } else {
            snapGrokServiceTier((payload && (payload.serviceTier || currentParam(payload, 'serviceTier'))) || '');
            const tierLabel = { standard: '标准', priority: '快速' }[want.serviceTier] || want.serviceTier;
            warnings.push(transportName(composeChatgptTransport) + '不支持速度「' + tierLabel + '」（已改为默认）');
          }
        } else {
          snapGrokServiceTier((payload && (payload.serviceTier || currentParam(payload, 'serviceTier'))) || '');
        }
        composeChatgptFallbackActive = warnings.length > 0;
      } else {
        if (want.model) warnings.push(transportName(composeChatgptTransport) + '不支持已选模型「' + want.model + '」');
        const enabledModels = composeGrokModels.filter(row => !row.disabled);
        const pool = enabledModels.length ? enabledModels : composeGrokModels;
        const fallback = pool.some(row => row.name === payload?.model) ? payload.model
          : pool.some(row => row.name === payload?.defaultModel) ? payload.defaultModel
          : pool[0]?.name || '';
        composeGrokModel = fallback;
        composeChatgptFallbackActive = Boolean(want.model);
        snapGrokEffort(fallback, payload?.effort || '');
        snapGrokServiceTier((payload && (payload.serviceTier || currentParam(payload, 'serviceTier'))) || '');
      }
      if (!fromCache || !warnings.length) composeChatgptPendingChoice = null;
      composeGrokModelsReady = true;
      composeUpdateSendState();
      renderComposeGrokModeRow();
      renderComposeGrokModelTrigger();
      renderComposeGrokEfforts();
      if (warnings.length) {
        composeSetStatus(warnings.join('；') + (want.fromTransport && want.fromTransport !== composeChatgptTransport
          ? '，已保留其余兼容设置。切回' + transportName(want.fromTransport) + '可恢复原设置。'
          : '。'), true);
      } else {
        composeSetStatus('');
      }
      if (!grokEffortsOf(composeGrokModel).length) closeComposeModelSheet();
      return;
    }
    const remembered = keepChatgptChoice
      ? { model: composeGrokModel, effort: composeGrokEffort, serviceTier: composeGrokServiceTier }
      : loadLastGrokCompose();
    const selectable = composeGrokModels.filter(row => composeEngine !== 'antigravity' || !row.disabled);
    if (composeEngine === 'antigravity') {
      composeAntigravityEfforts = Object.assign(Object.create(null), remembered.modelEfforts);
      // The previous phone client stored the original variant as its model ID.
      const legacy = selectable.find(row => row.efforts.some(item => item.id === remembered.model && !item.disabled));
      if (legacy) {
        remembered.effort = remembered.model;
        remembered.model = legacy.name;
      }
    }
    composeAcpModes = composeEngine === 'claude' && Array.isArray(payload?.modes) ? payload.modes : [];
    const knownMode = composeEngine === 'grok' ? ['default', 'plan', 'auto', 'bypassPermissions'] : composeAcpModes.map(mode => mode.id);
    composeGrokMode = knownMode.includes(remembered.mode) ? remembered.mode : knownMode.includes(payload?.mode) ? payload.mode : '';
    // ChatGPT uses client defaults until the user edits the current form.
    const useRemembered = (composeEngine !== 'chatgpt' || keepChatgptChoice)
      && selectable.some((row) => row.name === remembered.model);
    const wanted = useRemembered
      ? remembered.model
      : (selectable.some(row => row.name === payload?.model) ? payload.model
        : selectable.some(row => row.name === payload?.defaultModel) ? payload.defaultModel : selectable[0]?.name || '');
    composeGrokModel = wanted;
    snapComposeAcpParams(composeEngine === 'claude' && useRemembered ? remembered.params : {});
    snapGrokEffort(
      wanted,
      useRemembered
        ? remembered.effort
        : (payload && payload.effort) || (composeEngine === 'chatgpt' ? '' : remembered.effort),
    );
    if (composeEngine === 'antigravity' && composeGrokEffort) composeAntigravityEfforts[wanted] = composeGrokEffort;
    snapGrokServiceTier(composeEngine === 'chatgpt' && !useRemembered
      ? (payload && (payload.serviceTier || currentParam(payload, 'serviceTier'))) || ''
      : remembered.serviceTier || (payload && payload.serviceTier) || '');
    composeGrokModelsReady = true;
    composeUpdateSendState();
    renderComposeGrokModeRow();
    renderComposeGrokModelTrigger();
    renderComposeGrokEfforts();
    if (composeEngine !== 'antigravity' && !grokEffortsOf(composeGrokModel).length) {
      closeComposeModelSheet();
    }
  }

  function pickComposeGrokModel(name) {
    const next = name || '';
    if (!next) return;
    if (composeEngine === 'chatgpt') { composeChatgptChoiceTouched = true; composeChatgptFallbackActive = false; }
    if (next !== composeGrokModel) {
      composeGrokModel = next;
      snapGrokEffort(next, composeEngine === 'antigravity' ? composeAntigravityEfforts[next] : composeGrokEffort);
      if (composeEngine === 'antigravity' && composeGrokEffort) composeAntigravityEfforts[next] = composeGrokEffort;
      snapGrokServiceTier(composeGrokServiceTier);
      snapComposeAcpParams(composeAcpParams);
    }
    renderComposeGrokModelTrigger();
    renderComposeModelList();
    renderComposeGrokEfforts();
  }

  function focusComposeInput(id) {
    if (!cmdTrigger?.dataset.composeCommand && document.activeElement === $('compose-close')) {
      $(id).focus({ preventScroll: true });
    }
  }

  async function openComposeSheet(opener, groupKey, options = {}) {
    if (composeBusy) return;
    composeEngine = options.engine || lingerMobileEngineForCreation(clientEngine);
    closeCmdSheet();
    // 再开一页时作废上一趟的异步操作，避免影响新弹层。
    composeCloseGen += 1;
    const openGen = composeCloseGen;
    // 组头路径先收进这一趟。关掉或改从右上角打开时，不能让上一次的「创建会话」还亮着。
    const cursorWorkspace = pendingComposeCursorWorkspace;
    pendingComposeCursorWorkspace = '';
    composeCursorFromGroup = false;
    closeComposeSheet.pending = false;
    closeComposePickSelects();
    const sheet = $('compose-sheet');
    composeOrigin = { opener, groupKey };
    lingerMobileSetPanel(sheet, true);
    releaseComposeBackground ??= lingerMobileIsolatePanel(sheet);
    $('compose-fields').scrollTop = 0;
    if (!sheet.contains(document.activeElement)) $('compose-close').focus({ preventScroll: true });
    composeSetStatus('');
    clearComposeImages();
    syncComposeSheetForEngine();

    if (['grok', 'chatgpt', 'claude', 'kiro', 'kiro-ide', 'antigravity'].includes(composeEngine)) {
      composeBusy = false;
      composeGrokModeOpen = false;
      const rememberedGrok = loadLastGrokCompose();
      composeChatgptTransport = composeEngine === 'chatgpt' && (options.transport || rememberedGrok.transport) === 'silent' ? 'silent' : 'desktop';
      composeChatgptPendingChoice = null;
      composeChatgptFallbackActive = false;
      composeChatgptTransportChoices.clear();
      syncComposeSheetForEngine();
      const knownGrokMode = ['default', 'plan', 'auto', 'bypassPermissions'];
      if (knownGrokMode.indexOf(rememberedGrok.mode) >= 0) composeGrokMode = rememberedGrok.mode;
      const paths = grokWorkspacesFromFrame();
      if (pendingComposeGrokCwd) {
        const hit = paths.find((path) => grokWorkspaceKey(path) === grokWorkspaceKey(pendingComposeGrokCwd));
        composeGrokCwd = hit || pendingComposeGrokCwd;
      } else if (!paths.some((path) => grokWorkspaceKey(path) === grokWorkspaceKey(composeGrokCwd))) {
        composeGrokCwd = paths[0] || '';
      }
      pendingComposeGrokCwd = '';
      composeUnavailableWorkspaces.clear();
      renderComposeGrokWorkspaces();
      if (composeGrokCwd) void loadComposeWorkspaceAvailability(openGen);
      composeAcpModes = [];
      renderComposeGrokModeRow();
      if (options.draft) {
        $('compose-grok-text').value = options.draft.text || '';
        composeImages = Array.isArray(options.draft.images) ? options.draft.images.slice() : [];
        renderComposeAttachStrips();
        composeUpdateSendState();
      }
      const models = loadComposeGrokModels();
      if (!composeGrokModelsReady) await models;
      if (openGen === composeCloseGen) focusComposeInput('compose-grok-text');
      return;
    }

    if (composeEngine === 'grok-bot') {
      composeBusy = false;
      const agentId = pendingComposeAgentId;
      pendingComposeAgentId = '';
      await refreshGrokBotAgents();
      const claimed = lingerMobileClaimComposeAgent(agentId, openGen, composeCloseGen);
      if (claimed === null) return;
      if (claimed && grokBotAgents.some((a) => a.id === claimed)) {
        composeAgentId = claimed;
      } else if (!grokBotAgents.some((a) => a.id === composeAgentId)) {
        const selected = grokBotAgents.find((a) => a.selected) || grokBotAgents[0];
        composeAgentId = selected ? selected.id : '';
      }
      renderComposeAgents();
      composeUpdateSendState();
      focusComposeInput('compose-bot-text');
      return;
    }

    // Cursor 路径（原行为）
    composeModels = [];
    composeParams = {};
    composeMaxMode = false;
    composeLast = null;
    composeMode = 'agent';
    composeModel = '';
    composeModelsReady = false;
    closeComposeModelSheet();
    $('compose-model-search').value = '';
    renderComposeModeRow();
    renderComposeModelTrigger();
    renderComposeModelList();
    $('compose-model-note').hidden = true;
    renderComposeParams(null);
    composeUpdateSendState();
    setComposeClientsPlaceholder('正在找在线的 Cursor 窗口…');
    try {
      const res = await api('/api/clients');
      if (openGen !== composeCloseGen) return;
      composeClients = Array.isArray(res.clients) ? res.clients : [];
    } catch (e) {
      if (openGen !== composeCloseGen) return;
      composeClients = [];
    }
    if (openGen !== composeCloseGen) return;
    if (cursorWorkspace) {
      const want = lingerMobileNormalizeGroupKey(cursorWorkspace);
      const matches = composeClients.filter((c) => clientWorkspaceKey(c) === want);
      const picked = matches.find((c) => c.focused) || matches[0] || null;
      composeCursorFromGroup = true;
      composeClientId = picked ? picked.clientId : '';
    } else if (!composeClients.some((c) => c.clientId === composeClientId)) {
      // 默认选有焦点的窗口（用户刚在电脑上用着的那个），没有就选第一个。
      const focused = composeClients.find((c) => c.focused) || composeClients[0];
      composeClientId = focused ? focused.clientId : '';
    }
    renderComposeClients();
    if (composeCursorFromGroup && !composeClientId) {
      composeSetStatus('这个项目没有在线的 Cursor 窗口', true);
    }
    await loadComposeModels();
    if (openGen !== composeCloseGen) return;
    composeUpdateSendState();
    if (composeClientId) focusComposeInput('compose-text');
  }

  function closeComposeSheet(opts) {
    if (composeBusy && opts?.force !== true) return;
    composeCloseGen += 1;
    pendingComposeCursorWorkspace = '';
    pendingComposeGrokCwd = '';
    pendingComposeAgentId = '';
    composeCursorFromGroup = false;
    closeComposeModelSheet({ restoreFocus: false });
    closeComposePickSelects();
    if (cmdTrigger?.dataset.composeCommand) closeCmdSheet();
    const sheet = $('compose-sheet');
    releaseComposeBackground?.();
    releaseComposeBackground = null;
    lingerMobileSetPanel(sheet, false);
    const origin = composeOrigin;
    composeOrigin = null;
    if (opts?.force || !origin || $('list-screen').hidden) return;
    let opener = origin.opener;
    if (origin.groupKey && !opener?.isConnected) {
      opener = $('session-list').querySelector(`.group-head[data-group-key="${CSS.escape(origin.groupKey)}"] .group-add`);
    }
    if (!opener?.isConnected || opener.matches(':disabled')) opener = $('compose-btn');
    opener?.focus({ preventScroll: true });
  }

  function closeComposeModelSheet({ restoreFocus = true } = {}) {
    const sheet = $('compose-model-sheet');
    if (sheet.hidden) return;
    releaseComposeModelBackground?.();
    releaseComposeModelBackground = null;
    lingerMobileSetPanel(sheet, false);
    if (restoreFocus) composeModelOpener?.focus({ preventScroll: true });
    composeModelOpener = null;
  }

  function showComposeModelSheet(opener) {
    const sheet = $('compose-model-sheet');
    composeModelOpener = opener;
    lingerMobileSetPanel(sheet, true);
    releaseComposeModelBackground ??= lingerMobileIsolatePanel(sheet);
    if (!sheet.contains(document.activeElement)) $('compose-model-close').focus({ preventScroll: true });
  }

  function setComposeModelSheetTitle(text) {
    const title = document.querySelector('#compose-model-sheet .sheet-title');
    if (title) title.textContent = text;
  }

  function openComposeModelSheet() {
    if (composeBusy) return;
    $('compose-model-sheet').classList.remove('is-antigravity');
    composeModelSheetKind = 'cursor';
    if (!composeClientId || !composeModelsReady) return;
    $('compose-model-search').value = '';
    setComposeModelSheetTitle('选择模型');
    const effortBlock = $('compose-grok-effort-block');
    if (effortBlock) effortBlock.hidden = true;
    if ($('compose-chatgpt-speed-block')) $('compose-chatgpt-speed-block').hidden = true;
    renderComposeModelList();
    showComposeModelSheet($('compose-model-trigger'));
  }

  function openComposeGrokModelSheet() {
    if (composeBusy) return;
    if (!composeGrokModelsReady || !composeGrokModels.length) return;
    composeModelSheetKind = 'grok';
    $('compose-model-search').value = '';
    $('compose-model-sheet').classList.toggle('is-antigravity', composeEngine === 'antigravity');
    setComposeModelSheetTitle(composeEngine === 'chatgpt' ? '模型、推理强度和速度' : composeEngine === 'antigravity' ? '模型和推理强度' : '模型和档位');
    renderComposeModelList();
    showComposeModelSheet($('compose-grok-model-peek'));
    renderComposeGrokEfforts();
  }

  function composeModelLabel(name) {
    if (!name) return '不指定（用窗口当前模型）';
    const row = composeModelRow(name);
    return (row && row.label) || name;
  }

  function composeParamSummary(row) {
    const defs = row && Array.isArray(row.params) ? row.params : [];
    const parts = [];
    for (const def of defs) {
      const cur = composeParams[def.id];
      if (typeof cur !== 'string') continue;
      const values = Array.isArray(def.values) ? def.values : [];
      const isSwitch = def.kind === 'boolean'
        && values.length === 2 && values.every((v) => v.value === 'true' || v.value === 'false');
      if (isSwitch) {
        if (cur === 'true') parts.push(def.name || def.id);
        continue;
      }
      const hit = values.find((v) => v.value === cur);
      parts.push((hit && hit.label) || cur);
    }
    return parts.join(' · ');
  }

  function renderComposeModelTrigger() {
    const btn = $('compose-model-trigger');
    const nameEl = $('compose-model-name');
    const subEl = $('compose-model-sub');
    if (!btn || !nameEl || !subEl) return;
    btn.dataset.model = composeModel;
    btn.disabled = !composeClientId || !composeModelsReady;
    if (!composeModelsReady) {
      nameEl.textContent = '加载中…';
      subEl.textContent = '';
      return;
    }
    nameEl.textContent = composeModelLabel(composeModel);
    subEl.textContent = composeParamSummary(composeModelRow(composeModel));
  }

  function renderComposeModelPick(name, label, selectedName, disabled = false) {
    const item = document.createElement('button');
    item.type = 'button';
    item.className = 'pick-item' + (name === selectedName ? ' selected' : '');
    item.dataset.model = name;
    item.disabled = disabled;
    const main = document.createElement('div');
    main.className = 'pick-main';
    const title = document.createElement('div');
    title.className = 'pick-name';
    title.textContent = label;
    main.append(title);
    item.append(main);
    return item;
  }

  function renderComposeModelList() {
    const list = $('compose-model-list');
    if (!list) return;
    const q = ($('compose-model-search').value || '').trim().toLowerCase();
    const source = composeModelSheetKind === 'grok' ? composeGrokModels : composeModels;
    const selected = composeModelSheetKind === 'grok' ? composeGrokModel : composeModel;
    const items = composeModelSheetKind === 'grok'
      ? []
      : [renderComposeModelPick('', '不指定（用窗口当前模型）', selected)];
    const matched = source.filter((m) => {
      if (!q) return true;
      return String(m.label || '').toLowerCase().includes(q)
        || String(m.name || '').toLowerCase().includes(q);
    });
    if (q && !matched.length) {
      items.push(Object.assign(document.createElement('div'), {
        className: 'pick-empty',
        textContent: '没有匹配的模型',
      }));
    } else {
      for (const m of matched) items.push(renderComposeModelPick(m.name, m.label || m.name, selected, composeEngine === 'antigravity' && m.disabled));
    }
    list.replaceChildren(...items);
  }

  function pickComposeModel(name) {
    if (composeModelSheetKind === 'grok') {
      pickComposeGrokModel(name);
      return;
    }
    const next = name || '';
    closeComposeModelSheet();
    if (next === composeModel) return;
    composeModel = next;
    if (composeLast) $('compose-model-note').hidden = true;
    syncModelKnobs(composeParams, null);
  }

  function clientProjectName(client) {
    const path = Array.isArray(client.workspacePaths) && client.workspacePaths[0];
    if (!path) return '（没打开工作区）';
    const branch = (client && client.gitBranch) || lingerMobileBranchForWorkspace(path, frame && frame.sessions);
    return lingerMobileWorkspaceChoiceLabel(path, branch);
  }

  function clientComposeSubText(client) {
    // glass（Cursor Agents）窗口的一个项目：标题已是项目名（文件夹名，与会话分组一致），副标题给窗口名，
    // 再带上 Cursor 侧栏「Repositories」显示的 owner/repo（文件夹名与仓库名不一样时靶得上）；没加载过的
    // 项目首次建会话要先实体化，多等几秒，提前说一句免得用户以为卡了。
    const isProject = !!client.workspaceId;
    let subText = isProject ? (client.windowTitle || client.clientId) : (client.title || client.clientId);
    if (isProject && client.repoName && client.repoName.split('/').pop() !== client.title) subText += ' · ' + client.repoName;
    if (isProject && client.materialized === false) subText += ' · 未加载，首次会慢几秒';
    if (client.lingerManaged === false) subText += ' · 未装 Linger，发送时会写入规则';
    return subText;
  }

  function clientWorkspaceKey(client) {
    return lingerMobileNormalizeGroupKey(Array.isArray(client.workspacePaths) ? client.workspacePaths[0] : '') || LINGER_UNGROUPED_KEY;
  }

  function paintComposeClientTrigger(client, swatches) {
    const name = $('compose-clients-name');
    const sub = $('compose-clients-sub');
    const tag = $('compose-clients-tag');
    const swatch = $('compose-clients-swatch');
    if (!client) {
      if (name) name.textContent = '选择窗口';
      if (sub) sub.textContent = '';
      if (tag) {
        tag.hidden = true;
        tag.textContent = '';
      }
      if (swatch) swatch.hidden = true;
      return;
    }
    if (name) name.textContent = clientProjectName(client);
    if (sub) sub.textContent = clientComposeSubText(client);
    const tagText = client.focused ? (client.workspaceId ? '当前项目' : '当前窗口') : '';
    if (tag) {
      tag.hidden = !tagText;
      tag.textContent = tagText;
    }
    if (swatch) {
      swatch.hidden = false;
      swatch.className = 'pick-swatch group-swatch swatch-' + swatches.get(clientWorkspaceKey(client));
    }
  }

  function renderComposeClients() {
    const list = $('compose-clients');
    const trigger = $('compose-clients-trigger');
    const empty = $('compose-clients-empty');
    if (!list) return;
    if (composeClients.length === 0) {
      setComposeClientsPlaceholder('没有在线的 Cursor 窗口：请确认 Cursor 已打开、Linger 补丁已生效（装完要完全重启 Cursor）');
      return;
    }
    if (trigger) trigger.hidden = false;
    if (empty) empty.hidden = true;
    const swatches = lingerMobileAssignSwatches(composeClients.map(clientWorkspaceKey));
    paintComposeClientTrigger(
      composeClients.find((client) => client.clientId === composeClientId) || null,
      swatches,
    );
    list.replaceChildren(...composeClients.map((client) => {
      const on = client.clientId === composeClientId;
      const item = document.createElement('button');
      item.type = 'button';
      item.className = 'pick-item' + (on ? ' selected' : '');
      item.dataset.clientId = client.clientId;
      item.setAttribute('role', 'option');
      item.setAttribute('aria-selected', on ? 'true' : 'false');
      const swatch = document.createElement('span');
      swatch.className = 'pick-swatch group-swatch swatch-' + swatches.get(clientWorkspaceKey(client));
      const main = document.createElement('div');
      main.className = 'pick-main';
      const name = document.createElement('div');
      name.className = 'pick-name';
      name.textContent = clientProjectName(client);
      const sub = document.createElement('div');
      sub.className = 'pick-sub';
      sub.textContent = clientComposeSubText(client);
      main.append(name, sub);
      item.append(swatch, main);
      if (client.focused) {
        const tag = document.createElement('span');
        tag.className = 'pick-tag';
        tag.textContent = client.workspaceId ? '当前项目' : '当前窗口';
        item.appendChild(tag);
      }
      item.addEventListener('click', async () => {
        const same = composeClientId === client.clientId;
        composeClientsOpen = false;
        if (!same) composeClientId = client.clientId;
        renderComposeClients();
        if (same) return;
        await loadComposeModels();
        composeUpdateSendState();
      });
      return item;
    }));
    syncComposePickSelects();
  }

  async function loadComposeModels() {
    const note = $('compose-model-note');
    note.hidden = true;
    composeModelsReady = false;
    composeModel = '';
    composeModels = [];
    composeParams = {};
    composeMaxMode = false;
    renderComposeModelTrigger();
    renderComposeParams(null);
    renderComposeModelList();
    if (!composeClientId) {
      composeModelsReady = true;
      renderComposeModelTrigger();
      return;
    }
    // 连点两个窗口时两趟请求可能乱序回来：只采纳「回来时仍是当前窗口」的那一趟。
    const forClient = composeClientId;
    let models = [];
    let reason = '';
    let lastCfg = null;
    try {
      const res = await api('/api/models?client=' + encodeURIComponent(forClient));
      models = Array.isArray(res.models) ? res.models : [];
      reason = res.reason || '';
      lastCfg = res.last && typeof res.last === 'object' ? res.last : null;
    } catch (e) {
      reason = '模型清单取不到，先用「不指定」';
    }
    if (composeClientId !== forClient) return;
    composeModels = models;
    composeLast = null;
    if (reason) { note.hidden = false; note.textContent = reason; }

    // 默认值三级：窗口上一个对话的配置 → 手机记住的上次 → Cursor 该模型的默认档。
    let wantModel = '';
    let wantMax = false;
    let wantParams = {};
    let fromLast = false;
    // Cursor 的 Auto 在 modelConfig 里叫 "default"，清单里没有这一项（等价于「不指定」）。
    const lastIsAuto = !!(lastCfg && lastCfg.modelName === 'default');
    if (lastCfg && lastCfg.modelName && (lastIsAuto || composeModels.some((m) => m.name === lastCfg.modelName))) {
      composeLast = lastCfg;
      wantModel = lastIsAuto ? '' : lastCfg.modelName;
      wantMax = !!lastCfg.maxMode;
      wantParams = lingerMobileParamsToMap(lastCfg.params);
      fromLast = true;
    } else {
      const remembered = loadLastModel();
      if (remembered.model && composeModels.some((m) => m.name === remembered.model)) {
        wantModel = remembered.model;
        wantMax = !!remembered.maxMode;
        wantParams = remembered.params || {};
      }
    }
    composeModel = wantModel;
    composeModelsReady = true;
    syncModelKnobs(wantParams, null, wantMax);
    renderComposeModelList();
    if (fromLast) {
      const row = composeModelRow(wantModel);
      note.hidden = false;
      note.textContent = '默认沿用这个窗口上一个对话的设置：'
        + (lastIsAuto ? 'Auto（不指定）' : ((row && row.label) || wantModel));
    }
  }

  /**
   * 切模型 / 刚拿到清单 / 翻旋钮之后把旋钮收敛到一个合法组合并重画。
   * `want` 是意愿取值（可带别的模型的键，吸附时只认当前模型认的），`pinned` 是刚翻的那一位。
   * `preferMax` 只在并列时打破平局；不传则沿用当前推导出的 composeMaxMode。
   */
  function syncModelKnobs(want, pinned, preferMax) {
    const row = composeModelRow(composeModel);
    const hint = typeof preferMax === 'boolean' ? preferMax : composeMaxMode;
    const snapped = lingerMobileSnapModelParams(row, hint, want || {}, pinned || null);
    composeParams = snapped.params;
    composeMaxMode = snapped.maxMode;
    renderComposeParams(row);
    renderComposeModelTrigger();
  }

  /** 旋钮一行一个：布尔 → 开关，枚举 → 芯片。哪个模型有哪几个由清单说了算，前端不认识具体参数名。 */
  function renderComposeParams(row) {
    const box = $('compose-params');
    const focused = box.contains(document.activeElement) ? document.activeElement : null;
    const focusParam = focused?.closest('.param-row')?.dataset.paramId;
    const focusValue = focused?.dataset.value;
    const defs = row && Array.isArray(row.params) ? row.params : [];
    if (!defs.length) {
      box.hidden = true;
      box.replaceChildren();
      return;
    }
    box.hidden = false;
    box.replaceChildren(...defs.map((def) => {
      const label = document.createElement('span');
      label.className = 'param-name';
      label.textContent = def.name || def.id;
      const values = Array.isArray(def.values) ? def.values : [];
      // 显示什么就发什么：合法组合表没覆盖到的旋钮退回第一项，并记进 composeParams。
      let current = composeParams[def.id];
      if (values.length && !values.some((v) => v.value === current)) {
        current = values[0].value;
        composeParams[def.id] = current;
      }
      const isSwitch = def.kind === 'boolean'
        && values.length === 2 && values.every((v) => v.value === 'true' || v.value === 'false');
      const line = document.createElement(isSwitch ? 'label' : 'div');
      line.className = isSwitch ? 'param-row param-toggle' : 'param-row';
      line.dataset.paramId = def.id;
      if (def.tooltip) line.title = def.tooltip;
      let control;
      if (isSwitch) {
        control = document.createElement('input');
        control.type = 'checkbox';
        control.className = 'param-switch';
        control.checked = current === 'true';
        control.addEventListener('change', () => {
          syncModelKnobs(composeParams, { id: def.id, value: control.checked ? 'true' : 'false' });
        });
      } else {
        control = document.createElement('div');
        control.className = 'param-chips';
        control.setAttribute('role', 'group');
        control.setAttribute('aria-label', label.textContent);
        for (const v of values) {
          const chip = document.createElement('button');
          chip.type = 'button';
          chip.className = 'status-chip' + (v.value === current ? ' on' : '');
          chip.setAttribute('aria-pressed', String(v.value === current));
          chip.dataset.value = v.value;
          chip.textContent = v.label || v.value;
          chip.addEventListener('click', () => {
            syncModelKnobs(composeParams, { id: def.id, value: v.value });
          });
          control.appendChild(chip);
        }
      }
      line.append(label, control);
      return line;
    }));
    if (focusParam !== undefined) {
      const nextRow = [...box.children].find(line => line.dataset.paramId === focusParam);
      const button = focusValue === undefined ? nextRow?.querySelector('input')
        : [...(nextRow?.querySelectorAll('button') || [])].find(chip => chip.dataset.value === focusValue);
      button?.focus({ preventScroll: true });
    }
  }

  function renderComposeModeRow() {
    const row = $('compose-mode-row');
    if (!row) return;
    row.querySelectorAll('[data-mode]').forEach((btn) => {
      const on = btn.classList.toggle('on', btn.dataset.mode === composeMode);
      btn.setAttribute('aria-pressed', String(on));
    });
  }

  function firstReplyPreview(text, images) {
    return lingerMobileNormalizeBody([...images.map(() => '[图片]'), text].filter(Boolean).join('\n\n'));
  }

  function sendCreatedReply(body, field, title, created, { warning = '', timing = null } = {}) {
    const draft = { text: $(field).value, images: composeImages.slice() };
    composerDrafts.set(body.sessionId, draft);
    firstRepliesInFlight.add(body.sessionId);
    const sentLabel = composeEngine === 'grok-bot' ? '已创建并发送（经电脑端 CDP）' : '已创建并发送';
    openCreatedSession(body.sessionId, title, field, created);
    // The chat owns the draft now. A late receipt must never touch the creation sheet or navigation.
    deliverCreatedReply(body, draft, sentLabel, warning, timing).catch(console.warn);
  }

  async function deliverCreatedReply(body, draft, sentLabel, warning, timing) {
    const { sessionId, text } = body;
    const { images } = draft;
    let delivery;
    try {
      const requestId = await context.prepareSubmission({ ...body, images });
      if (context.stopped || context.frozen) return;
      const firstPreview = firstReplyPreview(text, images);
      const local = beginPendingSend(sessionId, pendingImageBody(text, images), null, draft, null, requestId, firstPreview);
      delivery = trackReply(sessionId, requestId, text, images, local);
      delivery.foreground = true;
      if (timing) {
        timing.preparedAt = performance.now();
        delivery.firstReplyTiming = timing;
      }
      const result = await sendReplyRequest({ ...body, requestId });
      if (context.stopped || context.frozen) return;
      if (!result.ok) throw Object.assign(Error(result.error || '桌面拒绝了第一句'), result);
      settleReplyNotice(requestId, result.queued ? 'queued' : 'accepted');
      if (!result.queued) markSessionReplying(sessionId);
      if (view === sessionId) {
        const label = result.queued ? '已创建，第一句已排队' : sentLabel;
        if (warning) showToast(label + '。' + warning); else showSuccess(label);
        if (!viewRequest && !delivery.echoId) requestViewFrame(sessionId);
      }
    } catch (error) {
      if (context.stopped || context.frozen) return;
      if (delivery) {
        delivery.terminal = error.deliveryRejected === true;
        await failReplyDelivery(delivery, error.deliveryUnknown ? '未收到桌面确认' : error.message);
      } else {
        let message = '首句暂未发送，保存提交记录失败（' + (error.message || error) + '）';
        try { await context.flush(); }
        catch (failure) { message += '；草稿尚未保存：' + (failure.message || failure); }
        if (view === sessionId) showToast(message, 'error');
      }
    } finally {
      if (delivery) delivery.foreground = false;
      firstRepliesInFlight.delete(sessionId);
      if (view === sessionId && !context.stopped && !context.frozen) {
        syncSendEnabled();
        paintResendBusy();
      }
    }
  }

  async function submitCompose(event) {
    if ($('compose-sheet').hidden || composeBusy || composeImageJobs > 0) return;
    closeComposePickSelects();

    if (['grok', 'chatgpt', 'claude', 'kiro', 'kiro-ide', 'antigravity'].includes(composeEngine)) {
      if (composeEngine === 'chatgpt' && refreshComposeCatalogIfAccountChanged()) return;
      if (!composeProjectReady()) return;
      if (composeEngine !== 'grok') {
        const text = composeFieldText('compose-grok-text');
        const images = composeImagePayload();
        const cwd = composeGrokCwd;
        const title = grokWorkspaceLabel(cwd);
        const openedTitle = composeFirstTitle(text, title);
        const path = '/api/' + composeEngine + '/create';
        if (composeEngine === 'antigravity' && (text || images.length) &&
            !window.lingerConfirmAntigravitySend(frame?.accountQuota?.antigravity, composeAntigravityCatalog,
              composeGrokEffort || composeGrokModel)) return;
        const prepareFirstReply = composeEngine === 'chatgpt' && composeChatgptTransport === 'silent' && Boolean(text || images.length);
        const timing = prepareFirstReply ? context.syncDiagnostics.beginFirstReply(event) : null;
        composeSetBusy(true);
        composeSetStatus(text || images.length ? '正在创建并发送…' : '正在创建会话…');
        try {
          const res = await api(path, { cwd, workspace: cwd,
            transport: composeEngine === 'chatgpt' ? composeChatgptTransport : undefined,
            prepareFirstReply: prepareFirstReply || undefined,
            model: composeEngine === 'antigravity' ? (composeGrokEffort || composeGrokModel)
              : ['chatgpt', 'kiro', 'claude'].includes(composeEngine) ? composeGrokModel : undefined,
            effort: ['chatgpt','kiro','claude'].includes(composeEngine) ? composeGrokEffort : undefined,
            mode: composeEngine === 'claude' && composeGrokMode ? composeGrokMode : undefined,
            modelParams: composeEngine === 'claude' ? Object.entries(composeAcpParams).map(([id,value])=>({id,value})) : composeEngine === 'chatgpt' && composeGrokServiceTier
              ? [{ id: 'serviceTier', value: composeGrokServiceTier }] : undefined });
          if (!(res && res.ok && res.sessionId)) {
            composeSetStatus((res && res.error) || '新建失败', true);
            return;
          }
          if (composeEngine === 'chatgpt' && composeChatgptTransport === 'silent' && (res.transport || res.chatgptTransport) !== 'silent') {
            composeSetStatus('电脑端未确认静默通道，本次没有发送。请更新电脑端后重试。', true);
            return;
          }
          const sessionId = res.sessionId;
          if (timing) timing.createdAt = performance.now();
          const created = { workspace: cwd, chatgptTransport: res.transport || res.chatgptTransport };
          if (['chatgpt','kiro','antigravity','claude'].includes(composeEngine)) saveLastGrokCompose();
          if (res.modeError || res.modelError) {
            if (text || images.length) composerDrafts.set(sessionId, { text, images: composeImages.slice() });
            openCreatedSession(sessionId, openedTitle, 'compose-grok-text', created);
            showToast('会话已创建，设置未应用，首句已保留。' + [res.modeError,res.modelError].filter(Boolean).join('；'), 'error');
            return;
          }
          if (text || images.length) {
            sendCreatedReply({ sessionId, text, images, queue: true }, 'compose-grok-text', openedTitle, created, { timing });
            return;
          }
          openCreatedSession(sessionId, openedTitle, 'compose-grok-text', created);
          showSuccess('已创建会话');
        } catch (err) {
          composeSetStatus(String(err && err.message || err || '新建失败'), true);
        } finally {
          composeSetBusy(false);
        }
        return;
      }
      const text = composeFieldText('compose-grok-text');
      const images = composeImagePayload();
      const cwd = composeGrokCwd;
      const title = grokWorkspaceLabel(cwd);
      const openedTitle = composeFirstTitle(text, title);
      composeSetBusy(true);
      composeSetStatus((text || images.length) ? '正在创建并经电脑端 Grok CLI 发送…' : '正在创建 Grok 会话…');
      try {
        const res = await api('/api/grok/create', {
          cwd,
          mode: composeGrokMode,
          model: composeGrokModel,
          effort: composeGrokEffort,
        });
        if (!(res && res.ok && res.sessionId)) {
          composeSetStatus((res && res.error) || '新建失败', true);
          return;
        }
        saveLastGrokCompose();
        const sessionId = res.sessionId;
        const openedModel = composeGrokModelChip();
        pendingSessionModel = openedModel
          ? { id: sessionId, text: openedModel }
          : null;
        const prefErr = [res.modeError, res.modelError].filter(Boolean).join('；');
        if (text || images.length) {
          sendCreatedReply({ sessionId, text, images, queue: true }, 'compose-grok-text', openedTitle, { workspace: cwd }, { warning: prefErr });
          return;
        }
        openCreatedSession(sessionId, title, 'compose-grok-text', { workspace: cwd });
        if (prefErr) showToast('已创建 Grok 会话。' + prefErr); else showSuccess('已创建 Grok 会话');
      } catch (e) {
        const failure = composeFailureText(e); if (failure) composeSetStatus(failure, true);
      } finally {
        composeSetBusy(false);
      }
      return;
    }

    if (composeEngine === 'grok-bot') {
      if (!composeAgentId) return;
      const agent = grokBotAgents.find((a) => a.id === composeAgentId);
      const agentName = agent && agent.name ? agent.name : '';
      const text = composeFieldText('compose-bot-text');
      const images = composeImagePayload();
      const openedTitle = composeFirstTitle(text, agentName);
      composeSetBusy(true);
      composeSetStatus((text || images.length) ? '正在创建并经电脑端 CDP 发送…' : '正在创建 Grok Bot 会话…');
      try {
        const res = await api('/api/grok-bot/create', {
          agentId: composeAgentId,
          agentName: agentName || undefined,
        });
        if (!(res && res.ok && res.sessionId)) {
          composeSetStatus((res && res.error) || '新建失败', true);
          return;
        }
        const sessionId = res.sessionId;
        if (text || images.length) {
          sendCreatedReply({ sessionId, text, images, queue: false }, 'compose-bot-text', openedTitle);
          return;
        }
        openCreatedSession(sessionId, agentName, 'compose-bot-text');
        showSuccess('已创建 Grok Bot 会话');
      } catch (e) {
        const failure = composeFailureText(e); if (failure) composeSetStatus(failure, true);
      } finally {
        composeSetBusy(false);
      }
      return;
    }

    const text = composeFieldText('compose-text');
    const images = composeImagePayload();
    if (composeCursorFromGroup && !text && !images.length) {
      const client = composeClients.find((c) => c.clientId === composeClientId);
      const workspace = client && Array.isArray(client.workspacePaths) ? String(client.workspacePaths[0] || '').trim() : '';
      if (!workspace) {
        composeSetStatus('这个项目没有在线的 Cursor 窗口', true);
        return;
      }
      composeSetBusy(true);
      composeSetStatus('正在创建会话…');
      try {
        const res = await api('/api/cursor/group-session', {
          workspace,
          clientId: composeClientId,
        });
        if (res && res.ok && res.sessionId) {
          openCreatedSession(res.sessionId, grokWorkspaceLabel(workspace), 'compose-text', { workspace });
          showSuccess('已创建会话');
        } else {
          composeSetStatus((res && res.error) || '新建失败', true);
        }
      } catch (e) {
        const failure = composeFailureText(e); if (failure) composeSetStatus(failure, true);
      } finally {
        composeSetBusy(false);
      }
      return;
    }
    if ((!text && !images.length) || !composeClientId) return;
    const model = composeModel;
    const row = composeModelRow(model);
    const maxMode = composeMaxMode;
    const modelParams = lingerMobileModelParamsPayload(row, composeParams);
    const mode = lingerMobileNormalizeComposerMode(composeMode);
    const openedTitle = composeFirstTitle(text, '');
    composeSetBusy(true);
    composeSetStatus('正在让 Cursor 新开对话…');
    try {
      const res = await api('/api/compose', {
        clientId: composeClientId, text, model, maxMode, modelParams, mode, images,
      });
      if (res.ok && res.sessionId) {
        saveLastModel(model, maxMode, composeParams);
        openCreatedSession(res.sessionId, openedTitle, 'compose-text', { text, images });
        showSuccess('已发出，agent 开始干活');
      } else {
        composeSetStatus(res.error || '新建失败', true);
      }
    } catch (e) {
      const failure = composeFailureText(e); if (failure) composeSetStatus(failure, true);
    } finally {
      composeSetBusy(false);
    }
  }

  function openAttachPreview(images, index, opener) {
    const items = (images || []).map((img) => ({
      src: img.preview,
      alt: img.name || '图片',
    })).filter((it) => it.src);
    if (!items.length) return;
    const at = Math.min(Math.max(index, 0), items.length - 1);
    opener.focus({ preventScroll: true });
    openImageLightbox(items[at].src, items[at].alt, { items, index: at });
  }

  // ---- 导航 ---------------------------------------------------------------
  // 两层：showSession / leaveSession 只切画面；openSession / backToList 是用户动作，画面与浏览器历史
  // 一起改。进会话压一条历史（URL 不变，只挂 state），这样 Android 的系统返回手势 / 返回键、
  // iOS Safari 自带的边缘返回都变成「回列表」，而不是把页面退出去。
  const LB_SCALE_MIN = 1;
  const LB_SCALE_MAX = 5;
  let lbScale = 1;
  let lbX = 0;
  let lbY = 0;
  let lbTouch = null;
  let lbMoved = false;
  let lbIgnoreClick = false;
  let lbGallery = null;
  let lbClosing = false;

  function clampLightboxPan() {
    const img = $('image-lightbox-img');
    const stage = $('image-lightbox') && $('image-lightbox').querySelector('.image-lightbox-stage');
    if (!img || !stage) return;
    const maxX = Math.max(0, (img.offsetWidth * lbScale - stage.clientWidth) / 2);
    const maxY = Math.max(0, (img.offsetHeight * lbScale - stage.clientHeight) / 2);
    lbX = Math.min(maxX, Math.max(-maxX, lbX));
    lbY = Math.min(maxY, Math.max(-maxY, lbY));
  }

  function applyLightboxTransform() {
    const img = $('image-lightbox-img');
    if (!img) return;
    if (lbScale <= 1.001) {
      lbScale = 1;
      lbX = 0;
      lbY = 0;
    } else {
      clampLightboxPan();
    }
    img.style.transform = (lbScale === 1 && !lbX && !lbY)
      ? ''
      : 'translate(' + lbX + 'px,' + lbY + 'px) scale(' + lbScale + ')';
  }

  function resetLightboxTransform() {
    lbScale = 1;
    lbX = 0;
    lbY = 0;
    lbTouch = null;
    applyLightboxTransform();
  }

  function lightboxCenter() {
    const stage = $('image-lightbox').querySelector('.image-lightbox-stage');
    const box = (stage || $('image-lightbox')).getBoundingClientRect();
    return { x: box.left + box.width / 2 + lbX, y: box.top + box.height / 2 + lbY };
  }

  function zoomLightboxAt(clientX, clientY, newScale) {
    const next = Math.min(LB_SCALE_MAX, Math.max(LB_SCALE_MIN, newScale));
    const c = lightboxCenter();
    const factor = next / lbScale;
    lbX = (clientX - c.x) * (1 - factor) + lbX * factor;
    lbY = (clientY - c.y) * (1 - factor) + lbY * factor;
    lbScale = next;
    if (lbScale === 1) { lbX = 0; lbY = 0; }
    applyLightboxTransform();
  }

  function syncLightboxChrome() {
    const count = $('image-lightbox-count');
    if (!count) return;
    const multi = !!(lbGallery && lbGallery.items.length > 1);
    count.hidden = !multi;
    count.textContent = multi ? ((lbGallery.index + 1) + ' / ' + lbGallery.items.length) : '';
  }

  function stepLightbox(delta) {
    if (!lbGallery || lbGallery.items.length < 2) return;
    const n = lbGallery.items.length;
    lbGallery.index = (lbGallery.index + delta + n) % n;
    const cur = lbGallery.items[lbGallery.index];
    const img = $('image-lightbox-img');
    resetLightboxTransform();
    if (img && cur) {
      img.src = cur.src;
      img.alt = cur.alt || '';
    }
    syncLightboxChrome();
  }

  function hideImageLightbox() {
    const box = $('image-lightbox');
    const img = $('image-lightbox-img');
    lbClosing = false;
    lbGallery = null;
    syncLightboxChrome();
    if (!box || box.hidden) return;
    box.close();
    box.hidden = true;
    resetLightboxTransform();
    if (img) {
      img.removeAttribute('src');
      img.alt = '';
    }
  }

  function openImageLightbox(src, alt, gallery) {
    const box = $('image-lightbox');
    const img = $('image-lightbox-img');
    if (!box || !img || !src) return;
    resetLightboxTransform();
    lbIgnoreClick = false;
    if (gallery && gallery.items && gallery.items.length) {
      const max = gallery.items.length - 1;
      let index = gallery.index || 0;
      if (index < 0 || index > max) index = 0;
      lbGallery = { items: gallery.items, index, pick: !!gallery.pick };
    } else {
      lbGallery = null;
    }
    const cur = lbGallery ? lbGallery.items[lbGallery.index] : null;
    img.src = cur ? cur.src : src;
    img.alt = (cur && cur.alt) || alt || '';
    // The compose sheet isolates its siblings, including the closed preview.
    box.inert = false;
    box.hidden = false;
    box.showModal();
    syncLightboxChrome();
    if (view && !(history.state && history.state.lightbox)) {
      history.pushState({ ...history.state, view, lightbox: true }, '', location.href);
    }
  }

  // A transcript preview owns a history entry. Draft previews close in place.
  function requestCloseLightbox() {
    if ($('image-lightbox').hidden || lbClosing) return;
    if (history.state?.lightbox) {
      lbClosing = true;
      history.back();
    } else {
      hideImageLightbox();
    }
  }

  function onLightboxClick(ev) {
    if (ev.target.closest('#image-lightbox-close')) {
      requestCloseLightbox();
      return;
    }
    if (lbIgnoreClick) {
      lbIgnoreClick = false;
      return;
    }
    if (ev.target === $('image-lightbox-img') && lbScale > 1.05) resetLightboxTransform();
    else requestCloseLightbox();
  }

  function lightboxTouchDist(a, b) {
    return Math.hypot(a.clientX - b.clientX, a.clientY - b.clientY);
  }

  function onLightboxTouchStart(ev) {
    const box = $('image-lightbox');
    if (box.hidden || ev.target.closest('#image-lightbox-close')) return;
    if (!lbTouch) {
      lbMoved = false;
      lbIgnoreClick = false;
    }
    if (ev.touches.length >= 2) {
      const a = ev.touches[0], b = ev.touches[1];
      lbTouch = {
        mode: 'pinch',
        dist: lightboxTouchDist(a, b),
        scale: lbScale,
        x: lbX,
        y: lbY,
        mx: (a.clientX + b.clientX) / 2,
        my: (a.clientY + b.clientY) / 2,
      };
    } else if (ev.touches.length === 1) {
      const t = ev.touches[0];
      lbTouch = { mode: 'pan', x: t.clientX, y: t.clientY, lx: lbX, ly: lbY };
    }
  }

  function onLightboxTouchMove(ev) {
    if (!lbTouch) return;
    if (ev.touches.length >= 2 && lbTouch.dist > 0) {
      const a = ev.touches[0], b = ev.touches[1];
      const d = lightboxTouchDist(a, b);
      const mx = (a.clientX + b.clientX) / 2;
      const my = (a.clientY + b.clientY) / 2;
      if (Math.abs(d - lbTouch.dist) > 4 || Math.hypot(mx - lbTouch.mx, my - lbTouch.my) > 4) lbMoved = true;
      const next = Math.min(LB_SCALE_MAX, Math.max(LB_SCALE_MIN, lbTouch.scale * (d / lbTouch.dist)));
      const c = lightboxCenter();
      const factor = next / lbTouch.scale;
      lbX = (lbTouch.mx - c.x) * (1 - factor) + lbTouch.x * factor + (mx - lbTouch.mx);
      lbY = (lbTouch.my - c.y) * (1 - factor) + lbTouch.y * factor + (my - lbTouch.my);
      lbScale = next;
      applyLightboxTransform();
      if (ev.cancelable) ev.preventDefault();
    } else if (lbTouch.mode === 'pan' && lbScale > 1 && ev.touches.length === 1) {
      const t = ev.touches[0];
      const dx = t.clientX - lbTouch.x;
      const dy = t.clientY - lbTouch.y;
      if (Math.hypot(dx, dy) > 4) lbMoved = true;
      lbX = lbTouch.lx + dx;
      lbY = lbTouch.ly + dy;
      applyLightboxTransform();
      if (ev.cancelable) ev.preventDefault();
    }
  }

  function onLightboxTouchEnd(ev) {
    if (ev.touches.length === 0) {
      if (lbTouch && lbTouch.mode === 'pan' && lbScale <= 1.05 && lbGallery && lbGallery.items.length > 1) {
        const t = ev.changedTouches && ev.changedTouches[0];
        if (t) {
          const dx = t.clientX - lbTouch.x;
          const dy = t.clientY - lbTouch.y;
          if (Math.abs(dx) > 48 && Math.abs(dx) > Math.abs(dy) * 1.2) {
            stepLightbox(dx < 0 ? 1 : -1);
            lbMoved = true;
          }
        }
      }
      if (lbMoved) lbIgnoreClick = true;
      if (lbScale < 1.05) resetLightboxTransform();
      lbTouch = null;
    } else if (ev.touches.length === 1) {
      const t = ev.touches[0];
      lbTouch = { mode: 'pan', x: t.clientX, y: t.clientY, lx: lbX, ly: lbY };
    }
  }

  function onLightboxWheel(ev) {
    const box = $('image-lightbox');
    if (!box || box.hidden) return;
    ev.preventDefault();
    zoomLightboxAt(ev.clientX, ev.clientY, lbScale * (ev.deltaY < 0 ? 1.18 : 1 / 1.18));
  }

  function showSession(id, title, created = null) {
    ++workflowOpenRequest;
    chatJumps?.reset();
    closeUnreadPanel();
    resetSwipe();
    hideImageLightbox();
    // 进任何会话都收起「回来了」卡片：去的是它本人已满足；去的是别的会话，角标 / 圆点仍在。
    hideTurnNotice();
    // 提示卡片 / 通知可能在选择模式或某行滑开时跳过来：列表状态先归位。
    if (selecting) exitSelectMode();
    setRowSwipeOpen(null);
    revealTurnSessions([id]);
    rememberClientSession(((frame && frame.sessions) || []).find(session => session.id === id));
    if (mirrorComposer && composerFor(id) !== mirrorComposer) unsubscribeMirror();
    cancelChatPaint(id);
    snapReleaseFor = '';
    snapReleaseToken += 1;
    anchorEpoch += 1;
    chatSnapSessionId = id;
    chatReplySeen = null;
    chatReplyPending = '';
    chatReadingAnchor = null;
    resetChatScrollSlack($('messages'));
    transcriptGapFor = '';
    transcriptGapTries = 0;
    transcriptGapRounds = 0;
    clearTimeout(transcriptGapTimer);
    transcriptGapTimer = null;
    transcriptErrorFor = '';
    $('chat-load-error').hidden = true;
    const openToken = ++openFrameSeq;
    openFrameWait = created ? 0 : openToken;
    const switchingComposer = view !== id;
    if (switchingComposer) rememberComposerDraft(view);
    view = id;
    createdChat = created;
    // Header controls, outbox and mirror can all start their own desktop reads.
    const pending = requestViewFrame(id);
    armReplyingListReturn(id);
    // 进会话即「这一轮看过了」，记进台账。这里**只**更新角标、不调 renderList：
    // `/api/view` + includeFrame 会立刻带回这一会话的全量，`render()` 再刷列表。
    if (markSeen(id)) {
      renderBadge();
      renderEngineFilter();
    }
    renderChatSub(title || id);
    finishStatusSwipe(true);
    clearStatusListMotion();
    cancelSessionListView();
    $('list-screen').hidden = true;
    $('chat-screen').hidden = false;
    // iOS 从后台或隐藏的会话恢复时，重启一次标题里的 loading。
    turnStatusNeedsKick = true;
    if (switchingComposer) showComposerDraft(id);
    const cached = sessionCache.get(id);
    if (!cached) $('messages').replaceChildren();
    if (!created && !cached) armChatMotion();
    renderModeRow();
    refreshCountedOutbox();
    if (!lingerMobileHighlightRequested) {
      lingerMobileHighlightRequested = true;
    }
    refreshSessionModel(false);
    renderChat();
    restoreCachedMirror();
    ensureMirror();
    if (switchingComposer) {
      window.lingerInteractions?.view?.($('messages'), id, { force: true, distance: 14, duration: 190, startOpacity: .82 });
    }
    // 全量帧回来再松开贴底。缓存里往往还没有刚写完的那条，先松开的话它会落在视口下面。
    pending.finally(() => {
      if (openFrameWait !== openToken) return;
      openFrameWait = 0;
      if (view === id) renderChat();
      if (view === id && chatSnapSessionId === id) {
        const box = $('messages');
        if (box) {
          anchorLatestMessage(box);
          bindSnapImages(id, box);
          releaseChatSnap(id, box);
        }
      }
      if (view === id) maybeRefetchTranscript();
    });
  }

  function leaveSession(animate = true) {
    chatJumps?.reset();
    resetSwipe();
    window.lingerInteractions?.cancelView?.($('messages'));
    rememberMirror();
    const leavingId = view;
    pendingOpen = null;
    replyListReturn = null;
    viewGen += 1;
    turnStopFeedback = null;
    if (viewRequest) viewRequest.controller.abort();
    viewRequest = null;
    clearTimeout(transcriptGapTimer);
    transcriptGapTimer = null;
    transcriptGapFor = '';
    transcriptGapTries = 0;
    transcriptGapRounds = 0;
    transcriptErrorFor = '';
    $('chat-load-error').hidden = true;
    cancelChatPaint(view);
    chatSnapSessionId = '';
    chatReplySeen = null;
    chatReplyPending = '';
    chatReadingAnchor = null;
    chatResizeObserver?.disconnect();
    resetChatScrollSlack($('messages'));
    snapReleaseFor = '';
    snapReleaseToken += 1;
    anchorEpoch += 1;
    cancelChatMotion();
    unsubscribeMirror();
    closeBusySheet({ fromHistory: true });
    hideImageLightbox();
    rememberComposerDraft(view);
    view = null;
    createdChat = null;
    stopSessionModelRecheck();
    showComposerDraft(null);
    closeSessionModelSheet();
    if (cmdTrigger === $('cmd-btn')) closeCmdSheet();
    sessionModelChip = '';
    sessionModelLoading = false;
    pendingSessionModel = null;
    renderModeRow();
    // 点返回键时按钮本身会把焦点从输入框抢走，侧滑 / 系统返回不会：键盘得跟着收。
    $('input').blur();
    $('chat-screen').hidden = true;
    $('list-screen').hidden = false;
    if (leavingId) revealTurnSessions([leavingId]);
    if (animate) animateSessionList('list', { direction: -1, distance: 14, duration: 190, startOpacity: .82 });
    const row = leavingId && !viewOpenedFromClientPicker
      ? $('session-list').querySelector('.session-item[data-session-id="' + CSS.escape(leavingId) + '"]') : null;
    viewOpenedFromClientPicker = false;
    (row?.getClientRects().length ? row : $('engine-more'))?.focus({ preventScroll: true });
    // 卡片回列表不收起（列表正是处理它的地方），只重新贴到列表顶栏下。
    if ($('turn-notice').classList.contains('show')) positionTurnNotice();
    api('/api/view', { sessionId: null }).catch(() => {});
  }

  $('chat-load-retry').addEventListener('click', () => {
    if (view) showSession(view, $('chat-title').textContent);
  });

  function openCreatedSession(id, title, field, { workspace, chatgptTransport, text = '', images = [] } = {}) {
    const firstMessageSent = !!(text || images.length);
    if (firstMessageSent) {
      const body = pendingImageBody(text, images);
      const known = frame?.activeSession?.id === id ? frame.activeSession : sessionCache.get(id);
      if (!known?.messages?.some(message => message.role === 'user' && pendingBodyMatches(message.body, body))) {
        const item = pendingSends.find(p => p.sessionId === id && p.text === body) || beginPendingSend(id, body);
        item.firstPreview = firstReplyPreview(text, images);
      }
    }
    const heading = title || id;
    closeComposeSheet({ force: true });
    openSession(id, heading, {
      id, title: heading, workspace, chatgptTransport, platform: sessionPlatform(id), messages: [], firstMessageSent,
    });
    $(field).value = '';
    clearComposeImages();
  }

  function openWorkflowConversation(id) {
    const run = frame?.sessionWorkflowRuns?.find(run => run.id === id);
    if (!run) return false;
    if (closePanelsForNavigation(() => openWorkflowConversation(id))) return true;
    const open = () => {
      const entry = { workflowChat: id };
      if (view || workflowView) history.replaceState(entry, '', location.href);
      else history.pushState(entry, '', location.href);
      if (run.listEngine && run.listEngine !== clientEngine) setClientEngine(run.listEngine, { animateList: false });
      showWorkflowConversation(id);
    };
    return window.lingerWorkflows?.handlesHistory ? window.lingerWorkflows.closeForNavigation(open) : (open(), true);
  }

  function showWorkflowConversation(id) {
    if (view) leaveSession(false);
    if (!workflowConversation) {
      workflowConversation = sessionListUi.createWorkflowConversation($('workflow-conversation-screen'), {
        back: () => {
          if (!workflowView) return;
          leaveWorkflowConversation();
          if (history.state?.workflowChat) history.back();
        },
        openDetails: runId => openWorkflowRun(runId, true),
      });
    }
    if (id !== workflowView) {
      ++workflowOpenRequest;
      if (!workflowView) workflowListScroll = $('session-list').scrollTop;
      workflowView = id;
      finishStatusSwipe(true);
      clearStatusListMotion();
      cancelSessionListView();
      $('list-screen').hidden = true;
      $('workflow-conversation-screen').hidden = false;
    }
    updateWorkflowConversation();
    workflowConversation.focus();
    renderList({ preserveScroll: true });
  }

  function updateWorkflowConversation() {
    if (!workflowView) return;
    const run = frame?.sessionWorkflowRuns?.find(run => run.id === workflowView);
    if (!run) {
      leaveWorkflowConversation();
      return;
    }
    if (!document.hidden) {
      let read = workflowRead?.see(run);
      const unread = new Set(unreadIds());
      for (const id of run.dedicatedSessionIds || []) {
        if (unread.has(id)) read = markSeen(id) || read;
      }
      if (read) renderBadge();
    }
    workflowConversation.update(run);
  }

  function leaveWorkflowConversation({ focus = true } = {}) {
    const id = workflowView;
    ++workflowOpenRequest;
    workflowView = null;
    workflowConversation?.dispose();
    $('workflow-conversation-screen').hidden = true;
    $('list-screen').hidden = false;
    $('session-list').scrollTop = workflowListScroll;
    if (focus && id) {
      const row = $('session-list').querySelector('[data-workflow-run="' + CSS.escape(id) + '"]');
      (row || $('engine-more'))?.focus({ preventScroll: true });
    }
  }

  context.life.signal.addEventListener('abort', () => {
    if (workflowView) leaveWorkflowConversation({ focus: false });
  }, { once: true });

  function openSession(id, title, created, options) {
    const notification = options?.notification;
    const reopen = notification?.retry || (() => openSession(id, title, created, options));
    if (closePanelsForNavigation(reopen)) return null;
    if (context.chatAutomation?.isOpen()) {
      context.chatAutomation.close({ afterClose: reopen });
      return null;
    }
    if (typeof id === 'string' && id.startsWith('workflow:')) {
      return openWorkflowConversation(id.slice('workflow:'.length));
    }
    if (pendingOpen && pendingOpen !== id) pendingOpen = null;
    if (notification && window.lingerWorkflows?.handlesHistory) {
      return window.lingerWorkflows.closeForNavigation(reopen) === false ? false : null;
    }
    if (window.lingerDevTeams?.handlesHistory) {
      return window.lingerDevTeams.closeForNavigation(reopen) ? null : false;
    }
    if (window.lingerCreateModes?.handlesHistory) {
      window.lingerCreateModes.close(reopen);
      return null;
    }
    // 通知切会话前先摘掉设置页的历史层，返回仍只回列表。
    if (history.state?.busySheet || busySheetClosing) {
      closeBusySheet({ afterClose: reopen });
      return null;
    }
    if (notification) {
      if (history.state?.lightbox) {
        if (!lbClosing) {
          lbClosing = true;
          window.addEventListener('popstate', reopen, { once: true });
          history.back();
        }
        return null;
      }
      if (!$('compose-sheet').hidden) {
        if (composeBusy || composeImageJobs > 0) return null;
        if (composeImages.length && !confirm('新会话还附有图片。打开通知中的会话后，这些图片需要重新添加。继续吗？')) return false;
        closeComposeSheet({ force: true });
      }
      closeSessionModelSheet();
      closeCmdSheet();
      const workflow = frame?.sessions?.find(row => row.id === id)?.sessionList?.workflowOrigin;
      if (workflow && !lingerMobileHasPendingDecision(frame, id)
        && frame.sessionWorkflowRuns?.some(run => run.id === workflow)) {
        return openWorkflowConversation(workflow);
      }
      notification.beforeOpen?.();
      if (id === view && !$('chat-screen').hidden) {
        history.replaceState({ ...history.state, fromNotification: true }, '', location.href);
        if (!$('chat-screen').contains(document.activeElement) || document.activeElement.closest('[hidden]')) {
          $('chat-title').focus({ preventScroll: true });
        }
        if (markSeen(id)) { renderBadge(); renderEngineFilter(); }
        requestViewFrame(id);
        return true;
      }
    }
    // 列表 → 会话压一条；会话 → 另一个会话（toast「查看」/ 通知）原地替换：返回永远只回列表，不在会话间倒退。
    const entry = { view: id };
    if (options?.fromClientPicker) entry.fromClientPicker = true;
    if (notification) entry.fromNotification = true;
    if (view === null && !workflowView) history.pushState(entry, '', location.href);
    else history.replaceState(entry, '', location.href);
    if (workflowView) leaveWorkflowConversation({ focus: false });
    viewOpenedFromClientPicker = !!entry.fromClientPicker;
    showSession(id, title, created);
    if (notification) $('chat-title').focus({ preventScroll: true });
    return true;
  }

  function backToList({ fromGesture = false } = {}) {
    if (returningFromPanel) return;
    if (chatPanels.length) {
      chatPanels.at(-1).dismiss();
      return;
    }
    // Closing the dialog hides it immediately but its history entry remains
    // until popstate. Do not consume the same entry a second time.
    if (context.chatAutomation?.isOpen() || context.chatAutomation?.isClosing?.()) {
      context.chatAutomation.close({ afterClose: () => backToList({ fromGesture }) });
      return;
    }
    pendingOpen = null;
    // 连点两次返回不能 back 两级把页面退出去。灯箱自己压过一档时一次退两级，免得误开回会话。
    if (view === null) return;
    if (busySheetClosing) { busySheetAfterClose = () => backToList({ fromGesture }); return; }
    const dropLightbox = !!(history.state && (history.state.lightbox || history.state.busySheet));
    leaveSession(!fromGesture);
    if (dropLightbox) history.go(-2);
    else if (history.state && history.state.view) history.back();
  }

  window.addEventListener('popstate', (e) => {
    if (handlePanelHistory(e.state)) return;
    if (closingListSheet) {
      closingListSheet = false;
      const next = afterListSheet;
      afterListSheet = null;
      next?.();
      return;
    }
    if (listSheet?.open && e.state?.sessionListSheet !== listSheet.id) {
      const closing = listSheet;
      listSheet = null;
      closing.close();
      if (!e.state?.view && !e.state?.workflowChat) return;
    }
    if(context.chatAutomation?.handleHistory(e))return;
    if (window.lingerWorkflows?.handlesHistory || window.lingerDevTeams?.handlesHistory) return;
    const lightboxOpen = $('image-lightbox') && !$('image-lightbox').hidden;
    if (lightboxOpen && !(e.state && e.state.lightbox)) hideImageLightbox();
    if (!e.state?.busySheet) closeBusySheet({ fromHistory: true });
    if (e.state?.workflowChat && frame?.sessionWorkflowRuns?.some(run => run.id === e.state.workflowChat)) {
      showWorkflowConversation(e.state.workflowChat);
      return;
    }
    if (workflowView) leaveWorkflowConversation();
    const target = e.state && e.state.view;
    if (!target) {
      // 系统返回 / Safari 边缘返回 / 我们自己的 back()——后者画面已经切过，这里就没事做。
      if (view !== null) leaveSession();
      return;
    }
    if (target !== view) {
      viewOpenedFromClientPicker = !!e.state.fromClientPicker;
      showSession(target, sessionTitleOf(target));
    }
    if (e.state?.busySheet) {
      openBusySheet();
    }
  });

  // ---- 边缘右滑返回 -------------------------------------------------------
  // 手指落在屏幕左缘向右拖，聊天页跟手滑开露出下面的列表，松手过半（或甩得够快）就回列表。
  // 只覆盖触摸真能到页面的场合（iOS 主屏幕版、Android 三键导航）；Android 手势导航与 Safari
  // 浏览器内的边缘手势被系统 / 浏览器先吃掉，走上面的 popstate。
  const SWIPE_EDGE_PX = 32;        // 起手区：屏幕左缘这么宽以内落指才算
  const SWIPE_LOCK_PX = 8;         // 位移超过这个才判方向；竖多于横或向左 → 交还浏览器滚动
  const SWIPE_COMMIT_RATIO = 0.3;  // 松手时拖过屏宽 30% 就返回
  const SWIPE_FLING_V = 0.4;       // 或松手瞬时速度 > 0.4 px/ms 且已拖过 48px
  const SWIPE_SETTLE_MS = 180;     // 松手后归位 / 滑出的过渡时长（与 CSS 同值）
  const chatScreen = $('chat-screen');
  const listScreen = $('list-screen');
  const appEl = $('app');
  let swipe = null;      // 进行中的手势
  let swipeSettle = 0;   // 收尾 token：transitionend 与兜底定时器只许一个收
  let swipeSettleSequence = 0; // 跨导航递增，旧回调不能撞上下一场会话的 token

  /** 起点到聊天页之间有谁横向滚过：代码块 / 表格 / followup 芯片行让它自己滚回去。 */
  function insideScrolledX(el) {
    for (let node = el; node && node !== chatScreen; node = node.parentElement) {
      if (node.scrollLeft > 0) return true;
    }
    return false;
  }

  function applySwipe(dx, width) {
    chatScreen.style.transform = 'translateX(' + dx + 'px)';
    listScreen.style.setProperty('--swipe-p', String(Math.min(1, dx / width)));
  }

  /** 清掉视觉态与内联样式；列表页是否留着由调用方决定（提交时 leaveSession 会把它露出来）。 */
  function clearSwipeVisual() {
    chatScreen.classList.remove('swiping', 'swipe-settle');
    listScreen.classList.remove('under-swipe', 'swipe-settle');
    if (appEl) appEl.classList.remove('is-swiping');
    chatScreen.style.transform = '';
    listScreen.style.removeProperty('--swipe-p');
  }

  /** 手势中途被别的导航打断（通知 / toast 进别的会话）：无动画地复原，调用方随后自己摆画面。 */
  function resetSwipe() {
    if (swipe) detachSwipe();
    swipeSettle = 0;
    clearSwipeVisual();
  }

  function settleSwipe(commit) {
    if (lingerMobileMotionReduced()) {
      clearSwipeVisual();
      if (commit) backToList({ fromGesture: true });
      else listScreen.hidden = true;
      return;
    }
    const token = ++swipeSettleSequence;
    swipeSettle = token;
    const width = chatScreen.offsetWidth || window.innerWidth;
    chatScreen.classList.add('swipe-settle');
    listScreen.classList.add('swipe-settle');
    const finish = (e) => {
      // 聊天页里别的过渡（.scroll 的 opacity 等）结束也会冒泡上来，只认自己这一下。
      if (e && (e.target !== chatScreen || e.propertyName !== 'transform')) return;
      chatScreen.removeEventListener('transitionend', finish);
      chatScreen.removeEventListener('transitioncancel', finish);
      clearTimeout(timer);
      if (swipeSettle !== token) return;
      swipeSettle = 0;
      clearSwipeVisual();
      if (commit) backToList({fromGesture:true});
      else listScreen.hidden = true;
    };
    chatScreen.addEventListener('transitionend', finish);
    chatScreen.addEventListener('transitioncancel', finish);
    // 位移已经是目标值时 transition 不会触发，定时器兜底。
    const timer = setTimeout(finish, SWIPE_SETTLE_MS + 60);
    applySwipe(commit ? width : 0, width);
  }

  function onSwipeMove(e) {
    if (!swipe) return;
    if (e.touches.length !== 1) { cancelSwipe(); return; }
    const t = e.touches[0];
    const dx = t.clientX - swipe.x0;
    const dy = t.clientY - swipe.y0;
    if (!swipe.locked) {
      if (Math.abs(dx) < SWIPE_LOCK_PX && Math.abs(dy) < SWIPE_LOCK_PX) return;
      if (dx <= 0 || Math.abs(dy) > Math.abs(dx)) { detachSwipe(); return; }
      swipe.locked = true;
      window.lingerInteractions?.cancelView?.($('messages'));
      cancelSessionListView();
      listScreen.hidden = false;
      chatScreen.classList.add('swiping');
      listScreen.classList.add('under-swipe');
      if (appEl) appEl.classList.add('is-swiping');
    }
    if (e.cancelable) e.preventDefault();
    const now = e.timeStamp;
    if (now > swipe.lastT) swipe.vx = (t.clientX - swipe.lastX) / (now - swipe.lastT);
    swipe.lastX = t.clientX;
    swipe.lastT = now;
    swipe.dx = Math.max(0, dx);
    applySwipe(swipe.dx, swipe.width);
  }

  function onSwipeEnd(event) {
    if (!swipe) return;
    const s = swipe;
    detachSwipe();
    if (!s.locked) return;
    const elapsed = event.timeStamp - s.lastT;
    const fling = elapsed >= 0 && elapsed < 100 && s.vx > SWIPE_FLING_V && s.dx > 48;
    settleSwipe(s.dx > s.width * SWIPE_COMMIT_RATIO || fling);
  }

  function cancelSwipe() {
    if (!swipe) return;
    const locked = swipe.locked;
    detachSwipe();
    if (locked) settleSwipe(false);
  }

  function detachSwipe() {
    swipe = null;
    chatScreen.removeEventListener('touchmove', onSwipeMove);
    chatScreen.removeEventListener('touchend', onSwipeEnd);
    chatScreen.removeEventListener('touchcancel', cancelSwipe);
  }

  // 边缘这一下不能是 passive：不 preventDefault 时，iOS 会把上一次 pushState 的列表快照
  // 从左边推出来，和页面自己露出的列表叠成两层。其余触摸仍不拦，竖滑照常。
  chatScreen.addEventListener('touchstart', (e) => {
    if (view === null || chatPanels.length || returningFromPanel || swipe || swipeSettle || e.touches.length !== 1) return;
    if ($('image-lightbox') && !$('image-lightbox').hidden) return;
    if (e.target.closest && e.target.closest('#mode-row, .composer, button, a, textarea, input')) return;
    const t = e.touches[0];
    if (t.clientX - chatScreen.getBoundingClientRect().left > SWIPE_EDGE_PX || insideScrolledX(e.target)) return;
    if (e.cancelable) e.preventDefault();
    swipe = {
      x0: t.clientX, y0: t.clientY, dx: 0, locked: false,
      width: (appEl && appEl.offsetWidth) || window.innerWidth,
      lastX: t.clientX, lastT: e.timeStamp, vx: 0,
    };
    chatScreen.addEventListener('touchmove', onSwipeMove, { passive: false });
    chatScreen.addEventListener('touchend', onSwipeEnd);
    chatScreen.addEventListener('touchcancel', cancelSwipe);
  }, { passive: false });

  // ---- 统一渲染入口 -------------------------------------------------------
  let quotaOpen = false;
  let quotaEngine = null;
  const clientAccounts = window.lingerClientAccounts?.create({
    request: request => api('/api/client-accounts', request, { background: true }),
    focus() {
      const bar = $('quota-bar');
      (bar?.querySelector('.linger-client-accounts-entry') || bar?.querySelector('button'))?.focus({ preventScroll: true });
    }
  });
  context.life.signal.addEventListener('abort', () => clientAccounts?.close(), { once: true });
  const resetCards = window.lingerChatgptReset?.create({
    request(action, args) {
      const base = '/api/chatgpt/reset-credits/';
      if (action === 'status') {
        const path = args.requestId ? 'requests/' + encodeURIComponent(args.requestId) : 'requests';
        return api(base + path, undefined, { background: true });
      }
      return api(base + (action === 'confirm' ? 'consume' : action), args, { background: true });
    },
    focus() { $('quota-bar')?.querySelector('button')?.focus({ preventScroll: true }); },
  });
  context.life.signal.addEventListener('abort', () => resetCards?.update(null), { once: true });
  const chatgptQuotaResize = window.ResizeObserver ? new ResizeObserver(repositionChatgptQuota) : null;
  (window.visualViewport || window).addEventListener('resize', repositionChatgptQuota);
  window.visualViewport?.addEventListener('scroll', repositionChatgptQuota);

  function quotaRing(percent, broken) {
    const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    svg.setAttribute('viewBox', '0 0 22 22');
    svg.setAttribute('width', '22');
    svg.setAttribute('height', '22');
    svg.setAttribute('aria-hidden', 'true');
    const track = document.createElementNS(svg.namespaceURI, 'circle');
    track.setAttribute('class', 'quota-ring-track');
    track.setAttribute('cx', '11');
    track.setAttribute('cy', '11');
    track.setAttribute('r', '8');
    svg.appendChild(track);
    if (broken || percent == null) {
      const dash = document.createElementNS(svg.namespaceURI, 'line');
      dash.setAttribute('class', 'quota-ring-dash');
      dash.setAttribute('x1', '7');
      dash.setAttribute('y1', '11');
      dash.setAttribute('x2', '15');
      dash.setAttribute('y2', '11');
      svg.appendChild(dash);
      return svg;
    }
    const arc = document.createElementNS(svg.namespaceURI, 'circle');
    arc.setAttribute('class', 'quota-ring-arc');
    arc.setAttribute('cx', '11');
    arc.setAttribute('cy', '11');
    arc.setAttribute('r', '8');
    const ring = 2 * Math.PI * 8;
    const p = Math.max(0, Math.min(100, percent));
    arc.setAttribute('stroke-dasharray', ring.toFixed(2));
    arc.setAttribute('stroke-dashoffset', (ring * (1 - p / 100)).toFixed(2));
    svg.appendChild(arc);
    return svg;
  }

  function quotaRemaining(usedPercent) {
    return typeof usedPercent === 'number' && Number.isFinite(usedPercent)
      ? 100 - Math.max(0, Math.min(100, usedPercent)) : null;
  }

  function quotaRemainingText(usedPercent) {
    const remaining = quotaRemaining(usedPercent);
    return remaining == null ? '—' : Math.round(remaining * 10) / 10 + '%';
  }

  function appendRemainingQuota(btn, usedPercent, broken) {
    const remaining = quotaRemaining(usedPercent);
    btn.setAttribute('aria-label', btn.getAttribute('aria-label') + '，剩余 ' + quotaRemainingText(usedPercent));
    btn.appendChild(quotaRing(remaining, broken || remaining == null));
    const summary = document.createElement('span');
    summary.className = 'quota-summary';
    const label = document.createElement('span');
    label.className = 'quota-summary-label';
    label.textContent = '剩余';
    const value = document.createElement('span');
    value.className = 'quota-summary-value';
    value.textContent = quotaRemainingText(usedPercent);
    summary.append(label, value);
    btn.appendChild(summary);
  }

  function quotaPad(n) {
    return (n < 10 ? '0' : '') + n;
  }

  // Grok 周期带 6 位小数秒，多出来的位会让 Date 解析失败。
  function quotaParse(iso) {
    if (iso == null || iso === '') return null;
    const text = String(iso).trim().replace(/(\d{2}:\d{2}:\d{2})\.(\d{3})\d+/, '$1.$2');
    const date = new Date(text);
    if (Number.isNaN(date.getTime())) return null;
    return date;
  }

  function quotaMinute(date) {
    return date.getFullYear() + '-' + quotaPad(date.getMonth() + 1) + '-' + quotaPad(date.getDate())
      + ' ' + quotaPad(date.getHours()) + ':' + quotaPad(date.getMinutes());
  }

  function quotaStamp(iso) {
    const date = quotaParse(iso);
    if (!date) return iso ? String(iso) : '';
    return quotaMinute(date);
  }

  function quotaClock(ms) {
    if (!ms) return '';
    const date = new Date(ms);
    if (Number.isNaN(date.getTime())) return '';
    return quotaMinute(date);
  }

  function grokPeriodLabel(token) {
    if (!token) return '';
    const t = String(token).toUpperCase();
    if (t.indexOf('WEEK') >= 0) return '每周';
    if (t.indexOf('MONTH') >= 0) return '每月';
    if (t.indexOf('DAY') >= 0 || t.indexOf('DAI') >= 0) return '每日';
    return '';
  }

  function grokPlanLabel(plan) {
    if (!plan) return '';
    if (plan === 'GrokBuild') return 'Grok Build';
    return plan;
  }

  function grokOverageText(used, cap) {
    const usedOn = used != null && used !== 0;
    const capOn = cap != null && cap !== 0;
    if (!usedOn && !capOn) return '';
    if (cap == null) return String(used);
    return (used == null ? 0 : used) + ' / ' + cap;
  }

  // Presentation only: keep the original model IDs for selection and the ring.
  function antigravityQuotaModels(models) {
    var groups = new Map();
    (models || []).forEach(function (model) {
      var label = String(model.label || model.id || "");
      var base = label.replace(/\s*\((?:low|medium|high)\)\s*$/i, "").trim();
      var group = groups.get(base);
      if (group) group.push(model);
      else groups.set(base, [model]);
    });
    var rows = [];
    groups.forEach(function (group, label) {
      var first = group[0];
      var same = group.length === 1 || group.every(function (model) {
        return Number.isFinite(first.usedPercent) && first.resetsAt > 0 &&
          model.usedPercent === first.usedPercent && model.resetsAt === first.resetsAt;
      });
      if (same) rows.push(Object.assign({}, first, { label: label }));
      else rows.push.apply(rows, group);
    });
    return rows;
  }

  function antigravityResetIn(resetsAt) {
    if (!Number.isFinite(resetsAt)) return '';
    const minutes = Math.floor((resetsAt * 1000 - Date.now()) / 60000);
    if (minutes < 0) return '重置后等待刷新';
    if (!minutes) return '即将重置';
    const days = Math.floor(minutes / 1440);
    const hours = Math.floor(minutes / 60) % 24;
    const rest = minutes % 60;
    return (days ? days + ' 天 ' + hours + ' 小时' : (hours ? hours + ' 小时 ' : '') + rest + ' 分钟') + '后重置';
  }

  function pickNearestQuotaWindow(windows) {
    let best = null;
    (windows || []).forEach((w, index) => {
      if (!w || typeof w.usedPercent !== 'number' || !Number.isFinite(w.usedPercent)) return;
      const mins = typeof w.windowDurationMins === 'number' && Number.isFinite(w.windowDurationMins) && w.windowDurationMins > 0
        ? w.windowDurationMins : Infinity;
      const reset = typeof w.resetsAt === 'number' && Number.isFinite(w.resetsAt) && w.resetsAt > 0
        ? w.resetsAt : Infinity;
      const candidate = {
        window: w,
        percent: Math.max(0, Math.min(100, w.usedPercent)),
        mins,
        reset,
        index,
      };
      if (!best
        || candidate.mins < best.mins
        || (candidate.mins === best.mins && candidate.reset < best.reset)
        || (candidate.mins === best.mins && candidate.reset === best.reset && candidate.index < best.index)) {
        best = candidate;
      }
    });
    return best;
  }

  function pickAntigravityQuotaPercent(a, usageGroups) {
    const gemini = [];
    const all = [];
    (usageGroups || []).forEach(group => {
      const inGemini = /\bgemini\b/i.test(String(group?.label || ''));
      (group?.buckets || []).forEach(bucket => {
        if (!bucket || typeof bucket.usedPercent !== 'number' || !Number.isFinite(bucket.usedPercent)) return;
        all.push(bucket);
        if (inGemini || /^gemini(?:[-_]|$)/i.test(String(bucket.id || ''))) gemini.push(bucket);
      });
    });
    let nearest = pickNearestQuotaWindow(gemini);
    if (nearest) return nearest.percent;
    if (Number.isFinite(a?.usedPercent)) return a.usedPercent;
    nearest = pickNearestQuotaWindow(all);
    return nearest ? nearest.percent : null;
  }

  function renderQuota() {
    const el = $('quota-bar');
    if (!el || !frame) return;
    const engine = typeof clientEngine !== 'undefined' ? clientEngine : 'cursor';
    const q = frame.accountQuota || (['chatgpt','grok','cursor','antigravity'].includes(engine) && clientAccounts ? {} : null);
    if (engine !== quotaEngine) { quotaEngine = engine; quotaOpen = false; clientAccounts?.close(); }
    const binding = context.metadata;
    resetCards?.update(engine === 'chatgpt' ? q?.chatgpt : null,
      JSON.stringify([binding?.workspaceId, binding?.generation]));
    const focus = el.contains(document.activeElement) ? document.activeElement : null;
    const scrollTop = quotaOpen
      ? el.querySelector('.linger-chatgpt-usage-popover')?.scrollTop : 0;
    chatgptQuotaResize?.disconnect();
    el.replaceChildren();
    if (!q) {
      el.hidden = true;
      return;
    }
    // 圆环跟当前客户端：Cursor 套餐、Grok CLI 账户额度，或 Grok Bot 周额度。
    const botMode = engine === 'grok-bot';
    const grokCli = engine === 'grok';
    el.hidden = false;
    el.className = 'quota-bar';
    if (engine === 'kiro' || engine === 'antigravity') {
      const a = q[engine] || {};
      const rows = [];
      const usageGroups = engine === 'antigravity' && Array.isArray(a.usageGroups) ? a.usageGroups : null;
      let percent = null;
      if (engine === 'kiro') {
        percent = typeof a.usedPercent === 'number' ? a.usedPercent : null;
        rows.push(['Credits 剩余', quotaRemainingText(percent)]);
        rows.push(['Credits 已用', a.used != null && a.limit != null ? a.used + ' / ' + a.limit : '—']);
        if (a.resetsAtLabel) rows.push(['重置', a.resetsAtLabel]);
      } else if (usageGroups) {
        percent = pickAntigravityQuotaPercent(a, usageGroups);
      } else {
        antigravityQuotaModels(a.models).forEach(m => {
          rows.push([m.label + ' 剩余', quotaRemainingText(m.usedPercent)]);
          if (m.resetsAt) rows.push([m.label + ' 重置', quotaClock(m.resetsAt * 1000)]);
        });
        (a.models || []).forEach(m => {
          if (m.id === a.model && typeof m.usedPercent === 'number') percent = m.usedPercent;
        });
      }
      const label = engine === 'kiro' ? 'Kiro CLI' : 'Antigravity';
      if (a.error || percent == null) el.classList.add('error');
      else if (percent >= 100) el.classList.add('full');
      else if (percent >= 80) el.classList.add('high');
      const btn = document.createElement('button');
      btn.type = 'button'; btn.className = 'quota-icon';
      btn.setAttribute('aria-label', label + ' 额度');
      btn.setAttribute('aria-expanded', String(quotaOpen));
      appendRemainingQuota(btn, percent, percent == null);
      btn.addEventListener('click', ev => { ev.stopPropagation(); setEnvironmentIssuesOpen(false); quotaOpen = !quotaOpen; renderQuota(); });
      el.appendChild(btn);
      if (!quotaOpen) {
        if (focus) btn.focus({ preventScroll: true });
        return;
      }
      const pop = document.createElement('div'); pop.className = 'quota-pop';
      if (window.lingerChatgptReset?.renderProviderUsage) {
        const spec = engine === 'kiro'
          ? {
              title: 'Kiro CLI 额度',
              plan: a.plan || '',
              windows: [{
                label: 'Credits',
                usedPercent: typeof a.usedPercent === 'number' ? a.usedPercent : null,
                detailLeft: a.used != null && a.limit != null ? '已用 ' + a.used + ' / ' + a.limit : undefined,
                resetText: a.resetsAtLabel ? '重置于 ' + a.resetsAtLabel : '暂无重置时间',
              }],
              updatedAt: a.updatedAt,
              stale: !!(a.error && a.updatedAt),
              error: a.error || '',
            }
          : {
              title: 'Antigravity 额度',
              plan: a.plan || '',
              account: a.email || '',
              groups: usageGroups?.length ? usageGroups.map(group => ({
                label: group.label,
                windows: (group.buckets || []).map(bucket => ({
                  label: bucket.label,
                  usedPercent: bucket.usedPercent,
                  resetsAtMs: Number.isFinite(bucket.resetsAt) && bucket.resetsAt > 0 ? bucket.resetsAt * 1000 : null,
                })),
              })) : null,
              windows: !usageGroups?.length && Array.isArray(a.models) && a.models.length
                ? antigravityQuotaModels(a.models).map(m => ({
                    label: m.label,
                    usedPercent: m.usedPercent,
                    resetsAtMs: Number.isFinite(m.resetsAt) && m.resetsAt > 0 ? m.resetsAt * 1000 : null,
                  }))
                : null,
              emptyMessage: '暂无可读取数据',
              updatedAt: a.updatedAt,
              stale: !!(a.error && a.updatedAt),
              notes: a.quotaNote ? [a.quotaNote] : [],
              error: a.error || '',
            };
        window.lingerChatgptReset.renderProviderUsage(pop, spec);
      } else {
        const who = document.createElement('div'); who.className = 'quota-who'; who.textContent = a.plan || label; pop.appendChild(who);
        const appendRow = (parent, name, value) => {
          const row=document.createElement('div');row.className='quota-row';
          const key=document.createElement('span'),val=document.createElement('span');
          key.textContent=name;val.textContent=value;row.append(key,val);parent.appendChild(row);
        };
        if (usageGroups?.length) {
          for (const group of usageGroups) {
            const section = document.createElement('div'); section.className = 'quota-usage-group';
            const heading = document.createElement('div'); heading.className = 'quota-who'; heading.textContent = group.label;
            section.appendChild(heading);
            for (const bucket of group.buckets) {
              const remaining = Number.isFinite(bucket.usedPercent) ? '剩余 ' + quotaRemainingText(bucket.usedPercent) : '—';
              appendRow(section, bucket.label, remaining);
              const countdown = antigravityResetIn(bucket.resetsAt);
              if (countdown) {
                const reset = document.createElement('div'); reset.className = 'quota-usage-reset'; reset.textContent = countdown;
                section.appendChild(reset);
              }
            }
            pop.appendChild(section);
          }
        } else {
          for (const [name, value] of rows.length ? rows : [['额度','暂无可读取数据']]) appendRow(pop, name, value);
        }
        for (const text of [a.updatedAt ? '刷新 ' + quotaClock(a.updatedAt) : '尚未刷新', a.error && a.updatedAt ? '上次成功读取的数据' : '', a.quotaNote || '', a.error || ''].filter(Boolean)) {
          const note=document.createElement('div');note.className='quota-time';note.textContent=text;pop.appendChild(note);
        }
      }
      if (engine === 'antigravity') clientAccounts?.appendButton(pop, engine);
      el.appendChild(pop); placeQuotaPop(pop, btn);
      if (scrollTop) pop.scrollTop = scrollTop;
      if (focus) (focus.isConnected ? focus : btn).focus({ preventScroll: true });
      if (pop.classList.contains('linger-chatgpt-usage-popover')) chatgptQuotaResize?.observe(pop);
      return;
    }
    if (engine === 'chatgpt') {
      const c = q.chatgpt || {};
      const apiKey = c.authMode === 'apiKey';
      const periods = apiKey ? [] : [c.primary, c.secondary];
      const nearest = pickNearestQuotaWindow(periods);
      const percent = nearest ? nearest.percent : null;
      const notice = window.lingerChatgptReset?.usageNotice?.(c);
      if (c.error || !apiKey && percent == null && !notice) el.classList.add('error');
      else if (notice) el.classList.add(notice.blocked ? 'full' : 'high');
      else if (percent >= 100) el.classList.add('full');
      else if (percent >= 80) el.classList.add('high');
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'quota-icon';
      btn.setAttribute('aria-label', 'ChatGPT Work 额度');
      btn.setAttribute('aria-expanded', quotaOpen ? 'true' : 'false');
      if (quotaOpen) btn.setAttribute('aria-controls', 'chatgpt-quota-panel');
      if (notice) {
        btn.appendChild(window.lingerChatgptReset.usageAlertIcon());
        const summary = document.createElement('span');
        summary.className = 'quota-summary';
        const label = document.createElement('span');
        label.className = 'quota-summary-value';
        label.textContent = notice.summary;
        summary.appendChild(label); btn.appendChild(summary);
        btn.setAttribute('aria-label', 'ChatGPT Work 额度，' + notice.description);
        btn.title = notice.description;
      } else appendRemainingQuota(btn, percent, percent == null);
      if (apiKey) {
        btn.setAttribute('aria-label', 'ChatGPT API Key · 按量计费');
        btn.querySelector('.quota-summary').textContent = 'API Key';
      }
      btn.addEventListener('click', ev => {
        ev.stopPropagation();
        setEnvironmentIssuesOpen(false); quotaOpen = !quotaOpen;
        renderQuota();
      });
      el.appendChild(btn);
      if (!quotaOpen) {
        if (focus) btn.focus({ preventScroll: true });
        return;
      }
      const pop = document.createElement('div');
      pop.className = 'quota-pop';
      pop.id = 'chatgpt-quota-panel';
      pop.setAttribute('role', 'region');
      pop.setAttribute('aria-label', apiKey ? 'ChatGPT API Key 计费与账号' : 'ChatGPT 额度与账号');
      if (window.lingerChatgptReset?.renderUsage) {
        window.lingerChatgptReset.renderUsage(pop, c);
      } else {
        // Keep quota details readable if the shared asset is unavailable.
        const who = document.createElement('div');
        who.className = 'quota-who';
        who.textContent = apiKey ? 'ChatGPT · API Key' : [c.email, c.plan].filter(Boolean).join(' · ') || 'ChatGPT Work';
        pop.appendChild(who);
        const rows = apiKey ? [['计费', '按量计费'], ['额度', '客户端未提供']] : [];
        periods.forEach((period, index) => {
          if (!period) return;
          const mins = period.windowDurationMins;
          const label = mins === 10080 ? '每周' : mins === 300 ? '5 小时'
            : mins >= 60 && mins % 60 === 0 ? (mins / 60) + ' 小时'
            : mins > 0 ? mins + ' 分钟' : index === 0 ? '当前周期' : '长期周期';
          rows.push([label + '剩余', quotaRemainingText(period.usedPercent)]);
          if (period.resetsAt) rows.push([label + '重置', quotaClock(period.resetsAt * 1000)]);
        });
        for (const [label, value] of rows.length ? rows : [['额度', '暂无']]) {
          const row = document.createElement('div');
          row.className = 'quota-row';
          const key = document.createElement('span');
          const val = document.createElement('span');
          key.textContent = label;
          val.textContent = value;
          row.append(key, val);
          pop.appendChild(row);
        }
        const times = c.updatedAt ? ['刷新 ' + quotaClock(c.updatedAt)] : ['尚未刷新'];
        if (apiKey) times.unshift(c.quotaNote || 'API 余额与用量请在服务商控制台查看');
        if (c.error && percent != null) times.push('上次成功读取的数据');
        for (const text of times) {
          const line = document.createElement('div');
          line.className = 'quota-time';
          line.textContent = text;
          pop.appendChild(line);
        }
        if (c.error) {
          const error = document.createElement('div');
          error.className = 'quota-err';
          error.textContent = c.error;
          pop.appendChild(error);
        }
      }
      if (c.authMode === 'chatgpt') resetCards?.show(pop);
      clientAccounts?.appendButton(pop);
      el.appendChild(pop);
      placeQuotaPop(pop, btn);
      if (scrollTop) pop.scrollTop = scrollTop;
      if (focus) (focus.isConnected ? focus : btn).focus({ preventScroll: true });
      if (pop.classList.contains('linger-chatgpt-usage-popover')) chatgptQuotaResize?.observe(pop);
      return;
    }
    if (grokCli) {
      const ringPercent = q.grokPercent;
      const ringBroken = ringPercent == null;
      if (ringBroken) el.classList.add('error');
      else if (ringPercent >= 100) el.classList.add('full');
      else if (ringPercent >= 80) el.classList.add('high');
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'quota-icon';
      btn.setAttribute('aria-label', 'Grok CLI 额度');
      btn.setAttribute('aria-expanded', quotaOpen ? 'true' : 'false');
      appendRemainingQuota(btn, ringPercent, ringBroken);
      btn.addEventListener('click', (ev) => {
        ev.stopPropagation();
        setEnvironmentIssuesOpen(false); quotaOpen = !quotaOpen;
        renderQuota();
      });
      el.appendChild(btn);
      if (!quotaOpen) {
        if (focus) btn.focus({ preventScroll: true });
        return;
      }
      const pop = document.createElement('div');
      pop.className = 'quota-pop';
      if (window.lingerChatgptReset?.renderProviderUsage) {
        const periodToken = String(q.grokPeriod || '').toUpperCase();
        const periodZh = periodToken.includes('WEEK') ? '每周' : periodToken.includes('MONTH') ? '每月'
          : (periodToken.includes('DAY') || periodToken.includes('DAI')) ? '每日' : '套餐额度';
        const over = grokOverageText(q.grokOnDemandUsed, q.grokOnDemandCap);
        const cycle = quotaStamp(q.grokCycleStart) && quotaStamp(q.grokCycleEnd)
          ? quotaStamp(q.grokCycleStart) + ' – ' + quotaStamp(q.grokCycleEnd) : '';
        const details = [];
        if (over) details.push(['超额', over]);
        if (cycle) details.push(['账单周期', cycle]);
        const endDate = quotaParse(q.grokCycleEnd);
        window.lingerChatgptReset.renderProviderUsage(pop, {
          title: 'Grok CLI 额度',
          plan: grokPlanLabel(q.grokPlan),
          account: q.grokEmail || '',
          windows: [{
            label: periodZh,
            usedPercent: typeof q.grokPercent === 'number' ? q.grokPercent : null,
            detailLeft: q.grokUsed != null && q.grokLimit != null ? '已用 ' + q.grokUsed + ' / ' + q.grokLimit : undefined,
            resetsAtMs: endDate ? endDate.getTime() : null,
          }],
          details,
          updatedAt: q.grokUpdatedAt,
          stale: !!(q.grokError && q.grokPercent != null),
          staleText: '上次成功读取的数据，当前登录需核验',
          error: q.grokError || '',
        });
      } else {
        const who = document.createElement('div');
        who.className = 'quota-who';
        const bits = [];
        if (q.grokEmail) bits.push(q.grokEmail);
        const planLabel = grokPlanLabel(q.grokPlan);
        if (planLabel) bits.push(planLabel);
        who.textContent = bits.join(' · ') || 'Grok CLI';
        pop.appendChild(who);
        const lines = [];
        lines.push(['剩余', quotaRemainingText(q.grokPercent)]);
        if (q.grokUsed != null && q.grokLimit != null) lines.push(['已用量', q.grokUsed + '/' + q.grokLimit]);
        const period = grokPeriodLabel(q.grokPeriod);
        if (period) lines.push(['周期', period]);
        const over = grokOverageText(q.grokOnDemandUsed, q.grokOnDemandCap);
        if (over) lines.push(['超额', over]);
        lines.forEach(([label, value]) => {
          const row = document.createElement('div');
          row.className = 'quota-row';
          const a = document.createElement('span');
          a.textContent = label;
          const b = document.createElement('span');
          b.textContent = value;
          row.appendChild(a);
          row.appendChild(b);
          pop.appendChild(row);
        });
        const cycle = quotaStamp(q.grokCycleStart) && quotaStamp(q.grokCycleEnd)
          ? quotaStamp(q.grokCycleStart) + ' – ' + quotaStamp(q.grokCycleEnd)
          : '';
        const refreshed = quotaClock(q.grokUpdatedAt);
        const timeBits = [];
        if (cycle) timeBits.push('账单周期 ' + cycle);
        if (refreshed) timeBits.push('刷新 ' + refreshed);
        (timeBits.length ? timeBits : ['尚未刷新']).forEach((line) => {
          const time = document.createElement('div');
          time.className = 'quota-time';
          time.textContent = line;
          pop.appendChild(time);
        });
        if (q.grokError) {
          const err = document.createElement('div');
          err.className = 'quota-err';
          err.textContent = q.grokError;
          pop.appendChild(err);
        }
      }
      clientAccounts?.appendButton(pop, engine);
      el.appendChild(pop);
      placeQuotaPop(pop, btn);
      if (scrollTop) pop.scrollTop = scrollTop;
      if (focus) (focus.isConnected ? focus : btn).focus({ preventScroll: true });
      if (pop.classList.contains('linger-chatgpt-usage-popover')) chatgptQuotaResize?.observe(pop);
      return;
    }
    if (engine === 'cursor') {
      // Legacy Cursor credentials/usage do not establish a Grok Build plan.
      el.classList.add('error');
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'quota-icon';
      btn.setAttribute('aria-label', 'Grok Build 账户额度');
      btn.setAttribute('aria-expanded', String(quotaOpen));
      appendRemainingQuota(btn, null, true);
      btn.addEventListener('click', ev => {
        ev.stopPropagation();
        setEnvironmentIssuesOpen(false); quotaOpen = !quotaOpen; renderQuota();
      });
      el.appendChild(btn);
      if (!quotaOpen) {
        if (focus) btn.focus({ preventScroll: true });
        return;
      }
      const pop = document.createElement('div');
      pop.className = 'quota-pop';
      const reason = q.grokBuild?.reason || 'Grok Build 与旧 Cursor 套餐独立；请在客户端原生 Usage 或官方 Dashboard 查看。';
      if (window.lingerChatgptReset?.renderProviderUsage) {
        window.lingerChatgptReset.renderProviderUsage(pop, {
          title: 'Grok Build 额度',
          plan: '暂无可核验额度',
          emptyMessage: reason,
          hideUpdatedAt: true,
        });
      } else {
        const who = document.createElement('div');
        who.className = 'quota-who';
        who.textContent = 'Grok Build · 暂无可核验额度';
        const note = document.createElement('div');
        note.className = 'quota-time';
        note.textContent = reason;
        pop.append(who, note);
      }
      const link = document.createElement('a');
      link.className = 'linger-client-accounts-entry';
      link.href = 'https://grok.com/dashboard/usage';
      link.target = '_blank';
      link.rel = 'noopener noreferrer';
      link.textContent = '打开 Grok 官方 Usage';
      pop.append(link);
      clientAccounts?.appendButton(pop, engine);
      el.appendChild(pop);
      placeQuotaPop(pop, btn);
      if (scrollTop) pop.scrollTop = scrollTop;
      if (focus) (focus.isConnected ? focus : btn).focus({ preventScroll: true });
      if (pop.classList.contains('linger-chatgpt-usage-popover')) chatgptQuotaResize?.observe(pop);
      return;
    }
    let ringPercent = botMode ? q.botPercent : q.percent;
    let ringBroken = ringPercent == null;
    const channelError = botMode ? q.botError : q.error;
    if (ringBroken || (channelError && ringPercent == null)) el.classList.add('error');
    else if (ringPercent >= 100) el.classList.add('full');
    else if (ringPercent >= 80) el.classList.add('high');

    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'quota-icon';
    btn.setAttribute('aria-label', botMode ? 'Grok Bot 额度' : 'Grok Build 账户额度');
    btn.setAttribute('aria-expanded', quotaOpen ? 'true' : 'false');
    appendRemainingQuota(btn, ringPercent, ringBroken);
    btn.addEventListener('click', (ev) => {
      ev.stopPropagation();
      setEnvironmentIssuesOpen(false); quotaOpen = !quotaOpen;
      renderQuota();
    });
    el.appendChild(btn);
    if (!quotaOpen) {
      if (focus) btn.focus({ preventScroll: true });
      return;
    }
    const pop = document.createElement('div');
    pop.className = 'quota-pop';
    if (botMode && window.lingerChatgptReset?.renderProviderUsage) {
      const resetDate = quotaParse(q.botResetAt);
      const hasQuota = q.botPercent != null || !!resetDate;
      window.lingerChatgptReset.renderProviderUsage(pop, {
        title: 'Grok Bot 额度',
        account: [q.botEmail || q.email, q.botAccountId].filter(Boolean).join(' · '),
        windows: hasQuota ? [{
          label: '每周',
          usedPercent: typeof q.botPercent === 'number' ? q.botPercent : null,
          resetsAtMs: resetDate ? resetDate.getTime() : null,
          resetText: q.botPeriodStart ? '周期起 ' + quotaStamp(q.botPeriodStart) : '暂无重置时间',
        }] : null,
        emptyMessage: channelError ? '暂未取得额度数据' : '未查到 Bot 包含额度（可能未开通或接口未返回）',
        updatedAt: q.updatedAt,
        error: channelError || '',
      });
      el.appendChild(pop);
      placeQuotaPop(pop, btn);
      if (scrollTop) pop.scrollTop = scrollTop;
      if (focus) (focus.isConnected ? focus : btn).focus({ preventScroll: true });
      if (pop.classList.contains('linger-chatgpt-usage-popover')) chatgptQuotaResize?.observe(pop);
      return;
    }
    const who = document.createElement('div');
    who.className = 'quota-who';
    const bits = [];
    if (botMode) {
      if (q.botEmail) bits.push(q.botEmail);
      else if (q.email) bits.push(q.email);
      if (q.botAccountId) bits.push(q.botAccountId);
      who.textContent = bits.join(' · ') || 'Grok Bot 周额度';
    } else {
      if (q.email) bits.push(q.email);
      if (q.plan) bits.push(q.plan);
      who.textContent = bits.join(' · ') || '当前账户';
    }
    pop.appendChild(who);
    const lines = [];
    if (botMode) {
      lines.push(['Bot 剩余', quotaRemainingText(q.botPercent)]);
      if (q.botResetAt) lines.push(['重置', quotaStamp(q.botResetAt)]);
      else if (q.botPeriodStart) lines.push(['周期起', quotaStamp(q.botPeriodStart)]);
      if (q.botPercent == null && !channelError) {
        lines.push(['说明', '未查到 Bot 包含额度（可能未开通或接口未返回）']);
      }
    } else {
      lines.push(['套餐剩余', quotaRemainingText(q.percent)]);
      lines.push(['Auto 剩余', quotaRemainingText(q.autoPercent)]);
      lines.push(['API 剩余', quotaRemainingText(q.apiPercent)]);
      if (q.used != null && q.limit != null) lines.push(['已用量', q.used + '/' + q.limit]);
      if (q.onDemandUsed) lines.push(['超额', String(q.onDemandUsed)]);
    }
    lines.forEach(([label, value]) => {
      const row = document.createElement('div');
      row.className = 'quota-row';
      const a = document.createElement('span');
      a.textContent = label;
      const b = document.createElement('span');
      b.textContent = value;
      row.appendChild(a);
      row.appendChild(b);
      pop.appendChild(row);
    });
    if (q.botPercent != null && !q.botResetAt && q.botPeriodStart && botMode) {
      const botStart = document.createElement('div');
      botStart.className = 'quota-time';
      botStart.textContent = 'Bot 周期起 ' + quotaStamp(q.botPeriodStart) + '（重置时间未返回）';
      pop.appendChild(botStart);
    }
    const cycle = quotaStamp(q.cycleStart) && quotaStamp(q.cycleEnd)
      ? quotaStamp(q.cycleStart) + ' – ' + quotaStamp(q.cycleEnd)
      : '';
    const refreshed = quotaClock(q.updatedAt);
    const timeBits = [];
    if (cycle && !botMode) timeBits.push('账单周期 ' + cycle);
    if (refreshed) timeBits.push('刷新 ' + refreshed);
    (timeBits.length ? timeBits : ['尚未刷新']).forEach((line) => {
      const time = document.createElement('div');
      time.className = 'quota-time';
      time.textContent = line;
      pop.appendChild(time);
    });
    if (channelError) {
      const err = document.createElement('div');
      err.className = 'quota-err';
      err.textContent = channelError;
      pop.appendChild(err);
    }
    if (!botMode) clientAccounts?.appendButton(pop, engine);
    el.appendChild(pop);
    placeQuotaPop(pop, btn);
  }

  function repositionChatgptQuota() {
    const bar = $('quota-bar');
    const pop = bar?.querySelector('.linger-chatgpt-usage-popover');
    if (pop?.offsetWidth) placeQuotaPop(pop, bar.querySelector('.quota-icon'));
    if (environmentIssuesOpen) placeQuotaPop($('environment-issues-panel'), $('environment-issues-trigger'));
  }

  function placeQuotaPop(pop, btn) {
    const rect = btn.getBoundingClientRect();
    let width = pop.offsetWidth;
    let height = pop.offsetHeight;
    let left = rect.right - width;
    let top = rect.bottom + 8;
    const safe = getComputedStyle($('app'));
    const minLeft = (parseFloat(safe.paddingLeft) || 0) + 8;
    const maxRight = window.innerWidth - (parseFloat(safe.paddingRight) || 0) - 8;
    const vv = window.visualViewport;
    const minTop = (vv ? vv.offsetTop : 0) + 8;
    const maxBottom = minTop + (vv ? vv.height : window.innerHeight) - 16;
    const below = Math.max(0, maxBottom - rect.bottom - 8);
    const above = Math.max(0, rect.top - 8 - minTop);
    const contentHeight = pop.classList.contains('linger-chatgpt-usage-popover')
      ? pop.scrollHeight + height - pop.clientHeight : height;
    const showAbove = contentHeight > below && above > below;
    // 长详情在按钮一侧滚动，不能盖住用于再次关闭详情的额度按钮。
    pop.style.maxHeight = Math.floor(showAbove ? above : below) + 'px';
    height = pop.offsetHeight;
    width = pop.offsetWidth;
    left = Math.max(minLeft, Math.min(rect.right - width, maxRight - width));
    top = showAbove ? rect.top - 8 - height : rect.bottom + 8;
    top = Math.max(minTop, Math.min(top, maxBottom - height));
    pop.style.top = Math.round(top) + 'px';
    pop.style.left = Math.round(left) + 'px';
  }

  function canRepairBridge() {
    return clientEngine === 'antigravity' && frame?.antigravityPortUp === false
      && frame.antigravityRepairSupported === true && !!$('bridge-repair');
  }

  function confirmBridgeRepair(restart, client = 'Antigravity', after = '', purpose = 'connection') {
    const dialog = $('bridge-repair-dialog');
    if (dialog.open) return Promise.resolve(false);
    dialog.dataset.client = client;
    dialog.dataset.purpose = purpose;
    $('bridge-repair-title').textContent = (restart ? '重启' : '启动') + ' ' + client + '？';
    const impact = restart
      ? '将重启电脑上的 ' + client + '。若无法正常退出，会强制结束主进程。对话可能中断，未发送的内容可能丢失，请先保存。'
      : '将打开电脑上的 ' + client + ' 并启用调试连接。';
    $('bridge-repair-description').textContent = impact + after;
    $('bridge-repair-confirm').textContent = restart ? '修复并重启' : '启动并修复';
    dialog.returnValue = 'cancel';
    return new Promise(resolve => {
      dialog.addEventListener('close', () => resolve(dialog.returnValue === 'confirm'), { once: true });
      dialog.showModal();
    });
  }

  async function bridgeRequest(path, body) {
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), 12000);
    try { return await api(path, body, { background: true, cache: 'no-store', signal: controller.signal }); }
    finally { clearTimeout(timer); }
  }

  async function runBridgeRepair(repairId, confirmRestart, client = 'antigravity') {
    const path = '/api/' + client + '/repair';
    const deadline = Date.now() + 90000;
    // A lost POST response may mean the desktop already started. Only read
    // this repair's status from here on, even if the phone briefly went offline.
    const uncertain = error => {
      if (error.name === 'AbortError' || error instanceof TypeError || error.status === 504 || error.message === 'offline') {
        return { pending: true };
      }
      throw error;
    };
    let result = await bridgeRequest(path, { repairId, confirmRestart }).catch(uncertain);
    while (result?.pending === true) {
      if (Date.now() >= deadline) throw Error('暂时无法确认修复结果，请稍后重新检查连接。');
      await new Promise(resolve => setTimeout(resolve, 1000));
      if (context.stopped || context.frozen) return;
      result = await bridgeRequest(path + '?repairId=' + encodeURIComponent(repairId)).catch(uncertain);
    }
    if (result?.connected !== true) throw Error(result?.error || '客户端连接尚未恢复，请重试。');
  }

  async function refreshAntigravityQuota(current) {
    const path = '/api/antigravity/quota-refresh';
    const requestId = crypto.randomUUID?.() || Array.from(crypto.getRandomValues(new Uint8Array(16)),
      byte => byte.toString(16).padStart(2, '0')).join('');
    const deadline = Date.now() + 90000;
    const uncertain = error => {
      if (error.name === 'AbortError' || error instanceof TypeError || error.status === 504 || error.message === 'offline')
        return { pending: true };
      throw error;
    };
    let result = await bridgeRequest(path, { requestId }).catch(uncertain);
    while (result?.pending === true && current()) {
      if (Date.now() >= deadline) throw Error('未能确认额度刷新结果，请稍后重试。');
      await new Promise(resolve => setTimeout(resolve, 1000));
      if (!current()) return null;
      result = await bridgeRequest(path + '?requestId=' + encodeURIComponent(requestId)).catch(uncertain);
    }
    if (!current()) return null;
    const quota = result?.antigravity;
    if (!quota || (!quota.error && (quota.ok !== true || !Number.isFinite(quota.updatedAt))))
      throw Error('客户端未返回有效额度，请重试。');
    // Do not let a slower response replace a newer successful pushed reading.
    if ((frame.accountQuota?.antigravity?.updatedAt || 0) <= (quota.updatedAt || 0) ||
        !frame.accountQuota?.antigravity?.ok) {
      frame.accountQuota = { ...frame.accountQuota, antigravity: quota };
    }
    return frame.accountQuota.antigravity;
  }

  async function repairAntigravityQuota() {
    if (antigravityQuotaRepair || bridgeRepair || clientEngine !== 'antigravity' ||
        frame?.antigravityQuotaRepairSupported !== true || $('app').classList.contains('is-offline')) return;
    const attempt = { label: '正在刷新额度…', selectedAt: engineUserSelectedAt, scope: context.scope,
      epoch: context.identityEpoch, generation: context.metadata?.generation };
    const current = () => antigravityQuotaRepair === attempt && clientEngine === 'antigravity' &&
      attempt.selectedAt === engineUserSelectedAt && !context.stopped && !context.frozen &&
      context.scope === attempt.scope && context.identityEpoch === attempt.epoch &&
      context.metadata?.generation === attempt.generation && !$('app').classList.contains('is-offline');
    const progress = label => { if (current()) { attempt.label = label; renderEnvironmentIssues(); } };
    antigravityQuotaRepair = attempt;
    antigravityQuotaRepairError = '';
    renderQuota(); renderBridgeChip();
    try {
      let quota = await refreshAntigravityQuota(current);
      if (!quota || !current()) return;
      if (quota.error && (/本机连接不可用|本机端口.*不可用|主页面不可用|调试端口|未连接|传输已关闭|DevToolsActivePort|CDP/i.test(quota.error)
          || frame.antigravityPortUp === false)) {
        progress('正在检查连接…');
        const status = await bridgeRequest('/api/antigravity/environment');
        if (!current()) return;
        if (status?.connected !== true) {
          if (status?.connected !== false || status.canRepair !== true ||
              typeof status.restartRequired !== 'boolean' || !status.repairId)
            throw Error(status?.message || quota.error);
          progress('等待确认');
          if (!await confirmBridgeRepair(status.restartRequired, 'Antigravity',
              '连接恢复后重新读取额度，不会重发消息。', 'quota') || !current()) return;
          progress('正在修复连接…');
          await runBridgeRepair(status.repairId, status.restartRequired);
          if (!current()) return;
          progress('正在验证额度…');
          quota = await refreshAntigravityQuota(current);
          if (!quota || !current()) return;
        }
      }
      if (quota.error || quota.ok !== true) throw Error(quota.error || '尚未读取到有效额度');
      if (current()) showSuccess('Antigravity 额度已恢复');
    } catch (error) {
      if (current()) {
        const message = error.name === 'AbortError' || error instanceof TypeError || error.message === 'offline'
          ? '暂时无法连接电脑，请重新连接后重试。' : error.message;
        antigravityQuotaRepairError = '额度修复未完成：' + message;
        showToast(antigravityQuotaRepairError, 'error');
      }
    } finally {
      if (antigravityQuotaRepair === attempt) {
        antigravityQuotaRepair = null;
        if (!context.stopped && !context.frozen) {
          renderQuota(); renderBridgeChip(); probeState(true);
        }
      }
    }
  }

  async function repairChatgptConnection(sessionId, stillCurrent, progress, after = '连接恢复后，原任务会自动重试。') {
    const active = () => !context.stopped && !context.frozen && view === sessionId
      && !$('app').classList.contains('is-offline') && stillCurrent();
    if (!active()) return false;
    const status = await bridgeRequest('/api/chatgpt/environment');
    if (!active()) return false;
    if (status?.connected === true) return true;
    if (status?.connected !== false || !status.canRepair || typeof status.restartRequired !== 'boolean' || !status.repairId) {
      throw Error(status?.message || '暂时无法修复 ChatGPT 连接，请稍后重试。');
    }
    progress('等待确认');
    if (!await confirmBridgeRepair(status.restartRequired, 'ChatGPT', after) || !active()) return false;
    progress('正在修复 ChatGPT 连接…');
    await runBridgeRepair(status.repairId, status.restartRequired, 'chatgpt');
    return active();
  }

  $('bridge-repair')?.addEventListener('click', async () => {
    if (bridgeRepair || antigravityQuotaRepair || !canRepairBridge()) return;
    const attempt = { label: '检查中…', submitted: false };
    const current = () => bridgeRepair === attempt && !context.stopped && !context.frozen
      && clientEngine === 'antigravity' && !view && !$('list-screen').hidden;
    bridgeRepair = attempt;
    bridgeRepairError = '';
    renderBridgeChip();
    try {
      const status = await bridgeRequest('/api/antigravity/environment');
      if (!current() || !canRepairBridge()) return;
      if (status?.connected === true) {
        showSuccess('Antigravity 已连接，无需修复');
        probeState(true);
        return;
      }
      if (status?.connected !== false || status.canRepair !== true || typeof status.restartRequired !== 'boolean' || !status.repairId) {
        throw Error(status?.message || '暂时无法修复，请重新检查连接。');
      }
      attempt.label = '等待确认';
      renderBridgeChip();
      if (!await confirmBridgeRepair(status.restartRequired) || !current() || !canRepairBridge()
          || $('app').classList.contains('is-offline')) return;
      attempt.submitted = true;
      attempt.label = '修复中…';
      renderBridgeChip();
      await runBridgeRepair(status.repairId, status.restartRequired);
      if (current()) showSuccess('Antigravity 已连接');
    } catch (error) {
      if (!current()) return;
      const message = error.name === 'AbortError' || error instanceof TypeError || error.message === 'offline'
        ? '暂时连不上电脑端 Linger，请检查连接后重试。'
        : /^auth /.test(error.message) ? '手机连接已失效，请重新连接电脑端 Linger。' : error.message;
      if (canRepairBridge()) {
        bridgeRepairError = message;
        $('bridge-help').open = true;
      } else showToast(message, 'error');
    } finally {
      if (bridgeRepair === attempt) {
        bridgeRepair = null;
        if (!context.stopped) {
          renderBridgeChip();
          if (attempt.submitted && !context.frozen) probeState(true);
          else if (canRepairBridge() && !view) $('bridge-repair').focus({ preventScroll: true });
        }
      }
    }
  });

  function renderBridgeChip() {
    const chip = $('bridge-chip');
    if (!chip) return;
    const button = $('bridge-repair');
    const available = canRepairBridge();
    const offline = $('app').classList.contains('is-offline');
    if (!available || view || offline) {
      if (!bridgeRepair?.submitted) bridgeRepair = null;
      const dialog = $('bridge-repair-dialog');
      if (dialog?.open && dialog.dataset.client === 'Antigravity'
          && (dialog.dataset.purpose !== 'quota' || offline || clientEngine !== 'antigravity')) dialog.close('cancel');
      if (!available || view) bridgeRepairError = '';
    }
    if (button) {
      button.hidden = !available;
      button.disabled = !!bridgeRepair || !!antigravityQuotaRepair || offline;
      button.setAttribute('aria-busy', String(!!bridgeRepair));
      button.firstElementChild.textContent = bridgeRepair?.label || '修复并重启';
    }
    if (!frame) {
      chip.hidden = true;
      $('bridge-help').hidden = true;
      renderEnvironmentIssues();
      return;
    }
    const meta = view && frame && frame.sessions && frame.sessions.find((s) => s && s.id === view);
    const session = view ? Object.assign({}, meta || {}, sessionForView() || {}) : null;
    const state = lingerMobileBridgeChipState(clientEngine, frame, grokBotStatus, session);
    chip.textContent = state.text;
    chip.hidden = state.hidden;
    const help = $('bridge-help');
    help.hidden = state.hidden;
    if (state.hidden || help.dataset.engine !== clientEngine) help.open = false;
    help.dataset.engine = clientEngine;
    const explanations = {
      antigravity: available ? bridgeRepairError || (bridgeRepair?.submitted
        ? '正在恢复电脑上的 Antigravity 连接，请稍候。'
        : '电脑上的 Antigravity 未开启调试连接。你可以在这里修复，重启前会请你确认。')
        : '电脑端 Antigravity 的调试连接暂不可用。请确认客户端主窗口已打开，并在电脑端 Linger 顶部的环境检测中修复连接。',
      'grok-bot': '电脑端 Grok Bot 的调试连接暂不可用。请在电脑端检查 Grok Bot 连接设置；本页仍可尝试发送，由发送流程建立连接。',
    };
    const explanation = explanations[clientEngine] || '当前客户端的 Linger MCP 尚未连接。请在电脑端检查该客户端的 Linger MCP 配置；调用 wait_for_user_input 后，会话等待会同步到这里。';
    if ($('bridge-explanation').textContent !== explanation) $('bridge-explanation').textContent = explanation;
    renderEnvironmentIssues();
  }

  // Every client uses the same topbar slot. Render only real errors and
  // existing, supported repair actions; unsupported clients get explanations.
  function currentQuotaIssue() {
    const quota = frame?.accountQuota;
    if (!quota) return '';
    switch (clientEngine) {
      case 'antigravity': return quota.antigravity?.error || antigravityQuotaRepairError || '';
      case 'chatgpt': return quota.chatgpt?.error || '';
      case 'kiro': return quota.kiro?.error === '尚未刷新' ? '' : quota.kiro?.error || '';
      case 'grok': return quota.grokError || '';
      case 'grok-bot': return quota.botError || '';
      case 'cursor': return quota.error || '';
      default: return '';
    }
  }

  function setEnvironmentIssuesOpen(open) {
    environmentIssuesOpen = !!open && !$('environment-issues')?.hidden;
    const trigger = $('environment-issues-trigger');
    const panel = $('environment-issues-panel');
    if (!trigger || !panel) return;
    trigger.setAttribute('aria-expanded', String(environmentIssuesOpen));
    panel.hidden = !environmentIssuesOpen;
    if (environmentIssuesOpen) placeQuotaPop(panel, trigger);
  }

  function renderEnvironmentIssues() {
    const root = $('environment-issues');
    if (!root) return;
    const connection = $('environment-connection-row');
    const quotaRow = $('environment-quota-row');
    const action = $('antigravity-quota-repair');
    const detail = currentQuotaIssue();
    const antigravity = clientEngine === 'antigravity';
    const quotaSupported = antigravity && frame?.antigravityQuotaRepairSupported === true;
    const quotaBusy = quotaSupported && !!antigravityQuotaRepair;
    const connectionIssue = !!frame && !$('bridge-help').hidden;
    const quotaIssue = !!frame && (!!detail || quotaBusy);
    // A quota failure caused by the lost connection is one problem, not two.
    // The quota action already checks the connection and validates quota again.
    const sameConnection = connectionIssue && quotaSupported && quotaIssue && !bridgeRepair &&
      /本机连接不可用|本机端口.*不可用|主页面不可用|调试端口|未连接|传输已关闭|DevToolsActivePort|CDP/i.test(detail);
    connection.hidden = !connectionIssue || sameConnection;
    quotaRow.hidden = !quotaIssue;
    $('environment-quota-title').textContent = antigravity ? 'Antigravity 额度' : '额度读取失败';
    $('environment-quota-detail').textContent = quotaBusy ? antigravityQuotaRepair.label :
      detail || '尚未读取到有效额度';
    if (quotaIssue && !quotaSupported) {
      $('environment-quota-detail').textContent += '。请在对应客户端或电脑端 Linger 检查额度。';
    }
    action.hidden = !quotaSupported || !quotaIssue;
    action.disabled = !!antigravityQuotaRepair || !!bridgeRepair || $('app').classList.contains('is-offline');
    action.textContent = antigravityQuotaRepair?.label || (antigravityQuotaRepairError ? '重试额度修复' : '修复额度');
    action.setAttribute('aria-busy', String(quotaBusy));
    const error = $('environment-quota-error');
    error.hidden = !antigravity || !antigravityQuotaRepairError || detail === antigravityQuotaRepairError || !quotaIssue;
    error.textContent = error.hidden ? '' : antigravityQuotaRepairError;
    const count = Number(connectionIssue && !sameConnection) + Number(quotaIssue);
    root.hidden = count === 0;
    $('environment-issues-label').textContent = '需处理 · ' + count;
    $('environment-issues-title').textContent = '当前客户端 · 需处理 ' + count + ' 项';
    if (!count) setEnvironmentIssuesOpen(false);
    else if (environmentIssuesOpen) placeQuotaPop($('environment-issues-panel'), $('environment-issues-trigger'));
  }

  $('environment-issues-trigger')?.addEventListener('click', event => {
    event.stopPropagation();
    if (quotaOpen) { quotaOpen = false; renderQuota(); }
    setEnvironmentIssuesOpen(!environmentIssuesOpen);
  });
  $('antigravity-quota-repair')?.addEventListener('click', event => {
    event.stopPropagation(); void repairAntigravityQuota();
  });
  $('environment-issues')?.addEventListener('keydown', event => {
    if (event.key !== 'Escape' || !environmentIssuesOpen) return;
    event.preventDefault(); setEnvironmentIssuesOpen(false); $('environment-issues-trigger').focus({preventScroll:true});
  });
  document.addEventListener('click', event => {
    if (environmentIssuesOpen && !event.composedPath().includes($('environment-issues')) &&
        !event.target.closest?.('#bridge-repair-dialog')) setEnvironmentIssuesOpen(false);
  });

  function decisionInboxData() {
    const upgrades=(frame?.sessions||[]).filter(s=>(frame?.waitSnapshot?.decisionUpgradeSessionIds||[]).includes(s.id));
    const entries=(frame?.sessions||[]).flatMap(session=>{
      const row=lingerMobileComposerLiveOf(frame,session.id);
      return (row.decisions||(row.pendingDecision?[row.pendingDecision]:[])).map(card=>({session,card}));
    });
    return { entries, upgrades };
  }
  function createDecisionInbox(entries, upgrades) {
    const box=document.createElement('details');box.className='linger-global-decisions';
    box.hidden=!entries.length&&!upgrades.length;
    const title=document.createElement('summary');
    title.textContent=[entries.length?`${entries.length} 项待决策`:'',upgrades.length?`${upgrades.length} 个连接需升级`:''].filter(Boolean).join(' · ');
    box.appendChild(title);
    if(upgrades.length){const hint=document.createElement('p');hint.textContent='旧 MCP 连接尚未启用结构化决策。当前请求结束后重新连接原客户端 MCP；普通文字等待仍可使用。';box.appendChild(hint);}
    for(const {session,card} of entries){const button=document.createElement('button');button.type='button';button.textContent=`${session.title||'会话'} · ${card.title||'需要决策'}`;
      button.addEventListener('click',()=>{deferredDecisions.delete(card.bubbleId);$('decision-card').dataset.selectedDecision=card.bubbleId;box.open=false;if(view===session.id){renderDecision();renderDecisionInbox();}else openSession(session.id,session.title);});box.appendChild(button);
    }
    return box;
  }
  function renderDecisionInbox() {
    const parent=$('chat-screen');if(!parent)return;
    const inbox=decisionInboxData();
    const entries=inbox.entries.filter(({session,card})=>session.id!==view||deferredDecisions.has(card.bubbleId));
    const previous=parent.querySelector(':scope > .linger-global-decisions');
    const box=createDecisionInbox(entries,inbox.upgrades);
    box.open=previous?.open||false;
    // The navigation bar owns the iOS top safe area.
    if(previous)previous.replaceWith(box);else parent.querySelector(':scope > .topbar').after(box);
  }
  function syncDecisionSelector(root, choices, selected) {
    let selector = root.querySelector('.decision-queue-select');
    if (!selected || choices.length < 2) {
      selector?.remove();
      return;
    }
    if (!selector) {
      selector = document.createElement('select');
      selector.className = 'decision-queue-select';
      selector.setAttribute('aria-label', '选择待处理决策');
      selector.addEventListener('change', () => {
        root.dataset.selectedDecision = selector.value;
        deferredDecisions.delete(selector.value);
        renderDecision();
      });
      root.prepend(selector);
    }
    const signature = JSON.stringify(choices.map(card => [card.bubbleId, card.title]));
    if (selector.dataset.signature !== signature) {
      selector.replaceChildren(...choices.map((card, index) =>
        new Option(`${index + 1}/${choices.length} · ${card.title || '需要决策'}`, card.bubbleId)));
      selector.dataset.signature = signature;
    }
    if (selector.value !== selected.bubbleId) selector.value = selected.bubbleId;
  }
  function renderDecision() {
    const root = $('decision-card');
    if (!root) return;
    const liveDecision = view && lingerMobileComposerLiveOf(frame, view);
    const decisionChoices = liveDecision?.decisions || (liveDecision?.pendingDecision ? [liveDecision.pendingDecision] : []);
    const decision = decisionChoices.find(c=>c.bubbleId===root.dataset.selectedDecision&&!deferredDecisions.has(c.bubbleId)) || decisionChoices.find(c=>!deferredDecisions.has(c.bubbleId));
    const blocked = !!decision || decisionChoices.some(c=>c.blocking!==false&&c.chatIndependent===false);
    const signature = JSON.stringify([view, decision || null, blocked]);
    if (root.dataset.signature === signature) {
      syncDecisionSelector(root, decisionChoices, decision);
      return;
    }
    root.dataset.signature = signature;
    root.replaceChildren();
    root.hidden = !decision;
    root.removeAttribute('aria-busy');
    root.closest('.composer-box').classList.toggle('has-decision', blocked);
    const input = $('input');
    if (input.disabled !== blocked) {
      input.disabled = blocked;
      syncSendEnabled();
    }
    if (!decision) return;
    syncDecisionSelector(root, decisionChoices, decision);
    const sessionId = view;
    const draftKey=JSON.stringify([context.metadata.workspaceId,context.metadata.generation,sessionId,decision.bubbleId,decision.revision]);
    let draft=decisionDrafts.get(draftKey);if(!draft){draft=new Map();decisionDrafts.set(draftKey,draft);if(decisionDrafts.size>128)decisionDrafts.delete(decisionDrafts.keys().next().value);}
    const nativeFile = lingerMobileNativeFileDecision(decision);
    const labels = lingerMobileApprovalLabels(decision);
    const previewBlocked = lingerMobileFileDecisionIncomplete(decision);
    const previewIdentity = lingerMobileFileDecisionIdentity(decision);
    const node = (tag, text) => { const el = document.createElement(tag); if (text) el.textContent = text; return el; };
    const questionCount = (decision.questions || []).length;
    const header = node('div'); header.className = 'decision-header';
    const icon = node('span'); icon.className = 'decision-icon'; icon.setAttribute('aria-hidden', 'true');
    const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    svg.setAttribute('viewBox', '0 0 24 24'); svg.setAttribute('fill', 'none');
    svg.setAttribute('stroke', 'currentColor'); svg.setAttribute('stroke-width', '1.7');
    svg.setAttribute('stroke-linecap', 'round'); svg.setAttribute('stroke-linejoin', 'round');
    const path = document.createElementNS('http://www.w3.org/2000/svg', 'path');
    path.setAttribute('d', decision.kind === 'run_terminal' ? 'm8 7 5 5-5 5m7 0h4' : 'M8 4H5a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2v-3M8 3h8v4H8zM8 14l3 3 10-10');
    svg.appendChild(path); icon.appendChild(svg);
    const heading = node('div'); heading.className = 'decision-heading';
    const eyebrow = node('div', labels.title); eyebrow.className = 'decision-eyebrow';
    const title = node('h2', decision.title || '需要你的决策'); title.id = 'decision-title';
    heading.append(eyebrow, title); header.append(icon, heading);
    root.setAttribute('aria-labelledby', title.id);
    root.appendChild(header);
    const body = node('div'); body.className = 'decision-body';
    if (decision.command || nativeFile) {
      const command = node('div'); command.className = 'decision-command';
      command.append(node('div', labels.detail), node('pre', decision.command || '尚未获取文件修改详情')); body.appendChild(command);
    }
    let previewWarning = null;
    if (previewBlocked) {
      previewWarning = node('p', lingerMobileFileDecisionWarning(decision));
      previewWarning.className = 'decision-error'; previewWarning.setAttribute('role', 'alert');
    }
    const answers = [];
    for (const [index, q] of (decision.questions || []).entries()) {
      const group = node('fieldset'); group.className = 'decision-question';
      const legend = node('legend');
      if (questionCount > 1) {
        const number = node('span', String(index + 1).padStart(2, '0')); number.className = 'decision-number';
        legend.appendChild(number);
      }
      legend.appendChild(node('span', q.prompt)); group.appendChild(legend);
      const answer = draft.get(q.id) || { questionId: q.id, selectedOptionIds: [], text: '' };
      draft.set(q.id,answer);
      answers.push(answer);
      for (const option of q.options || []) {
        const label = node('label'), radio = node('input'); label.className = 'decision-option';
        radio.type = q.selectionMode === 'multiple' ? 'checkbox' : 'radio'; radio.name = 'decision-' + q.id;
        radio.checked=answer.selectedOptionIds.includes(option.id);
        radio.addEventListener('change', () => { answer.selectedOptionIds = q.selectionMode === 'multiple' ? (radio.checked ? [...answer.selectedOptionIds.filter(id=>id!==option.id),option.id] : answer.selectedOptionIds.filter(id=>id!==option.id)) : [option.id]; });
        const copy = node('span'); copy.className = 'decision-option-copy';
        copy.appendChild(node('span', option.label));
        if (option.description) copy.appendChild(node('small', option.description));
        label.append(radio, copy);
        group.appendChild(label);
      }
      if (q.allowCustomText !== false) {
        const input = node(q.secret ? 'input' : 'textarea');
        if (q.secret) input.type = 'password';
        else input.rows = 2;
        input.id = 'decision-answer-' + index;
        input.value=answer.text||'';
        const customLabel = node('label', (q.options || []).length ? '补充说明或自定义答案' : '你的答案');
        customLabel.className = 'decision-custom-label'; customLabel.htmlFor = input.id;
        input.placeholder = q.secret ? '输入私密答案' : '写下你的想法…'; input.setAttribute('aria-label', q.prompt);
        input.addEventListener('input', () => { answer.text = input.value; answer.freeformText = input.value; });
        group.append(customLabel, input);
      }
      body.appendChild(group);
    }
    root.appendChild(body);
    if (previewWarning) root.appendChild(previewWarning);
    const errorMessage = node('p'); errorMessage.className = 'decision-error';
    errorMessage.setAttribute('role', 'alert'); errorMessage.hidden = true;
    root.appendChild(errorMessage);
    const actions = node('div'); actions.className = 'decision-actions';
    if (decision.deliveryState==='delivery_unknown'||decision.connected===false) {
      const check=node('button','重新核对');check.type='button';check.className='decision-button';
      check.addEventListener('click',async()=>{
        if(check.disabled||decisionNeedsRefresh)return;
        check.disabled=true;
        try {const result=await api('/api/decision',{sessionId,bubbleId:decision.bubbleId,kind:decision.kind,action:'reconcile'});
          if(!result.ok)throw Error(result.error||'核对失败');
          const message=result.message||(result.status==='accepted'?'原端已接受决策':'已核对原端决策状态');
          if(result.requiresOriginal)showToast(message);else showSuccess(message,{target:check});
          if(view===sessionId)await requestViewFrame(sessionId);
        }catch(error){errorMessage.textContent=error.message||'核对失败';errorMessage.hidden=false;}
        finally{check.disabled=false;}
      });actions.appendChild(check);
    }
    if ((decision.blocking===false&&decision.chatIndependent===true)||decision.deliveryState==='delivery_unknown') {
      const later=node('button','稍后处理');later.type='button';later.className='decision-button';later.addEventListener('click',()=>{deferredDecisions.add(decision.bubbleId);renderDecision();renderDecisionInbox();});actions.appendChild(later);
    }
    if (decision.recoveryHint) {const hint=node('p',decision.recoveryHint);hint.className='decision-error';root.appendChild(hint);}
    for (const [action, label] of [['reject', decision.kind === 'ask_question' ? '跳过' : '拒绝'], ['accept', labels.accept]]) {
      if (action === 'reject' && decision.allowReject === false) continue;
      if (action === 'accept' && decision.allowAccept === false && !nativeFile) continue;
      const button = node('button', label); button.type = 'button';
      button.className = 'decision-button decision-button--' + action;
      button.dataset.previewBlocked = action === 'accept' && (previewBlocked || decision.allowAccept === false) ? '1' : '0';
      button.dataset.sourceDisconnected = decision.connected===false?'1':'0';
      button.disabled = decisionNeedsRefresh || decision.connected===false || button.dataset.previewBlocked === '1';
      button.addEventListener('click', async () => {
        if (root.dataset.signature !== signature) return;
        if (decisionNeedsRefresh) {errorMessage.textContent='正在核对电脑端最新决策，请稍候';errorMessage.hidden=false;return;}
        if (nativeFile && (view !== sessionId || previewIdentity !== lingerMobileFileDecisionIdentity(lingerMobileComposerLiveOf(frame, sessionId).decisions.find(c=>c.bubbleId===decision.bubbleId)))) {
          renderDecision(); showToast('文件修改详情已更新，请核对当前卡片后再操作'); return;
        }
        if (action === 'accept' && previewBlocked) {
          errorMessage.textContent = lingerMobileFileDecisionWarning(decision); errorMessage.hidden = false; return;
        }
        const buttons = [...actions.querySelectorAll('button')];
        if (button.disabled || root.getAttribute('aria-busy') === 'true') return;
        errorMessage.hidden = true;
        root.setAttribute('aria-busy', 'true');
        button.textContent = '提交中…';
        buttons.forEach(b => { b.disabled = true; });
        try {
          const result = await api('/api/decision', { sessionId, bubbleId: decision.bubbleId, kind: decision.kind, action, answers, previewRevision: nativeFile ? decision.previewRevision : undefined });
          if (!result.ok) throw Error(result.error || '决策提交失败');
          if(result.status){const message=result.status==='accepted'?'原端已接受决策':'决策已写出，等待原端处理';if(result.requiresOriginal)showToast(message);else showSuccess(message,{target:button});}
          decisionDrafts.delete(draftKey);deferredDecisions.delete(decision.bubbleId);
          if (view === sessionId) await requestViewFrame(sessionId);
        } catch (error) {
          errorMessage.textContent = error.message || '决策提交失败，请重试'; errorMessage.hidden = false;
        } finally {
          button.textContent = label;
          buttons.forEach(b => { b.disabled = decisionNeedsRefresh || decision.connected===false || b.dataset.previewBlocked === '1'; });
          if (root.dataset.signature === signature) root.removeAttribute('aria-busy');
        }
      });
      actions.appendChild(button);
    }
    root.appendChild(actions);
  }

  function render() {
    if (!frame) return;
    rememberComposers();
    renderBridgeChip();
    renderQuota();
    updateWorkflowConversation();
    renderList();
    renderModeRow();
    renderBusyChrome();
    renderDecision();
    renderTaskResume();
    if (view) {
      renderChat();
      // composerId 可能这一帧才出现（等待刚到）：出现即自动订阅。
      ensureMirror();
      maybeRefreshGrokModel();
    }
  }

  let grokModelWatch = { id: '', count: -1 };

  function viewedGrokMessageCount() {
    const meta = frame && frame.sessions && frame.sessions.find((item) => item && item.id === view);
    const cached = sessionCache.get(view);
    const fromCache = cached && Array.isArray(cached.messages) ? cached.messages.length : -1;
    const fromMeta = meta && typeof meta.messageCount === 'number' ? meta.messageCount : -1;
    return Math.max(fromCache, fromMeta);
  }

  function maybeRefreshGrokModel() {
    if (!view || sessionPlatform(view) !== 'grok') {
      grokModelWatch.id = '';
      grokModelWatch.count = -1;
      return;
    }
    const count = viewedGrokMessageCount();
    if (grokModelWatch.id === view && grokModelWatch.count === count) return;
    const switched = grokModelWatch.id !== view;
    grokModelWatch.id = view;
    grokModelWatch.count = count;
    if (switched) return;
    refreshSessionModel(false);
  }

  const LINGER_MODE_ROW_OPEN_KEY = 'linger.mobile.modeRowOpen.v2';
  let modeRowOpen = false;
  try {
    const saved = localStorage.getItem(LINGER_MODE_ROW_OPEN_KEY);
    if (saved === '0') modeRowOpen = false;
    if (saved === '1') modeRowOpen = true;
  } catch (e) { /* 隐私模式 */ }

  function setModeRowOpen(open) {
    modeRowOpen = !!open;
    try { localStorage.setItem(LINGER_MODE_ROW_OPEN_KEY, modeRowOpen ? '1' : '0'); } catch (e) { /* 隐私模式 */ }
    renderModeRow();
  }

  function composerModeLabel(mode) {
    const normalized = lingerMobileNormalizeComposerMode(mode);
    if (normalized === 'chat') return 'Ask';
    if (normalized === 'plan') return 'Plan';
    return 'Agent';
  }

  const GROK_MODE_CHIPS = [
    ['default', '正常'],
    ['plan', '计划'],
    ['auto', '自动'],
    ['bypassPermissions', '始终批准'],
  ];
  const CURSOR_MODE_CHIPS = [
    ['agent', 'Agent'],
    ['plan', 'Plan'],
    ['chat', 'Ask'],
  ];

  function grokModeLabel(mode) {
    const hit = GROK_MODE_CHIPS.find((row) => row[0] === mode);
    return hit ? hit[1] : '始终批准';
  }

  /** ACP CLI 会话（Claude / Kiro）的目录字段前缀，跟后端 `AcpEngineSpec.catalog_key` 一致。 */
  function acpCatalogKey(id) {
    const platform = sessionPlatform(id);
    return isAcpPlatform(platform) ? platform : 'claude';
  }

  function isAcpPlatform(plat) {
    return ['claude', 'kiro', 'kiro-ide'].includes(plat);
  }

  function acpLabel(plat) {
    return { kiro: 'Kiro', 'kiro-ide': 'Kiro IDE', claude: 'Claude' }[plat] || '';
  }

  function claudeModelList(id) {
    const list = (frame && frame.sessions) || [];
    const row = list.find((item) => item && item.id === id);
    const extra = row && (row.extra || row.payload) || {};
    const active = frame && frame.activeSession;
    const activeExtra = active && active.id === id ? (active.extra || active.payload || {}) : {};
    const key = acpCatalogKey(id) + 'Models';
    const rows = (row && row[key]) || extra[key] || activeExtra[key];
    return Array.isArray(rows) ? rows.filter((item) => item && (item.id || item.name)) : [];
  }

  function claudeModeRows(id) {
    if (['kiro', 'kiro-ide'].includes(sessionPlatform(id))) return [];
    const list = (frame && frame.sessions) || [];
    const row = list.find((item) => item && item.id === id);
    const extra = row && (row.extra || row.payload) || {};
    const active = frame && frame.activeSession;
    const activeExtra = active && active.id === id ? (active.extra || active.payload || {}) : {};
    const key = acpCatalogKey(id) + 'Modes';
    const rows = (row && row[key]) || extra[key] || activeExtra[key];
    return Array.isArray(rows) ? rows.filter((item) => item && (item.id || item.modeId)) : [];
  }

  function claudeModeOf(id) {
    const list = (frame && frame.sessions) || [];
    const row = list.find((item) => item && item.id === id);
    if (row && typeof row.grokMode === 'string') return row.grokMode.trim();
    const active = frame && frame.activeSession;
    if (active && active.id === id && active.extra && typeof active.extra.preferredMode === 'string') {
      return active.extra.preferredMode.trim();
    }
    return '';
  }

  function claudeModeLabel(id, mode) {
    const hit = claudeModeRows(id).find((row) => (row.id || row.modeId) === mode);
    if (hit && hit.name) return hit.name;
    const known = GROK_MODE_CHIPS.find((row) => row[0] === mode);
    return known ? known[1] : (mode || '');
  }

  function ensureClaudeModeChips(id) {
    const chips = $('mode-chips');
    const rows = claudeModeRows(id);
    const kind = acpCatalogKey(id) + ':' + rows.map((row) => row.id || row.modeId).join(',');
    if (!chips || chips.dataset.kind === kind) return;
    chips.dataset.kind = kind;
    chips.replaceChildren();
    rows.forEach((item) => {
      const mode = item.id || item.modeId;
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'status-chip';
      btn.dataset.mode = mode;
      btn.textContent = item.name || mode;
      chips.append(btn);
    });
  }

  function grokModeOf(id) {
    const list = (frame && frame.sessions) || [];
    const row = list.find((item) => item && item.id === id);
    if (row && typeof row.grokMode === 'string' && row.grokMode) return row.grokMode;
    const active = frame && frame.activeSession;
    if (active && active.id === id && active.extra && typeof active.extra.preferredMode === 'string' && active.extra.preferredMode) {
      return active.extra.preferredMode;
    }
    return 'bypassPermissions';
  }

  function ensureModeChips(kind) {
    const chips = $('mode-chips');
    if (!chips || chips.dataset.kind === kind) return;
    chips.dataset.kind = kind;
    chips.replaceChildren();
    const rows = kind === 'grok' ? GROK_MODE_CHIPS : CURSOR_MODE_CHIPS;
    rows.forEach((pair) => {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'status-chip';
      btn.dataset.mode = pair[0];
      btn.textContent = pair[1];
      chips.append(btn);
    });
  }

  function renderModeRow() {
    const row = $('mode-row');
    const peek = $('mode-peek');
    if (!row) return;
    const platNow = sessionPlatform(view);
    const claudeRows = isAcpPlatform(platNow) ? claudeModeRows(view) : [];
    if (!view || ['grok-bot', 'chatgpt', 'antigravity', 'kiro', 'kiro-ide'].includes(platNow) || (isAcpPlatform(platNow) && !claudeRows.length)) {
      row.hidden = true;
      if (peek) peek.hidden = true;
      renderModelPeek();
      return;
    }
    const grok = platNow === 'grok';
    const claude = isAcpPlatform(platNow);
    if (claude) ensureClaudeModeChips(view);
    else ensureModeChips(grok ? 'grok' : 'cursor');
    const live = lingerMobileComposerLiveOf(frame, view);
    const current = claude ? claudeModeOf(view) : grok ? grokModeOf(view) : live.unifiedMode;
    const label = claude ? claudeModeLabel(view, current) : grok ? grokModeLabel(current) : composerModeLabel(live.unifiedMode);
    const busy = !grok && !claude && !!live.generating;
    row.hidden = !modeRowOpen;
    const chips = $('mode-chips');
    const collapse = $('mode-collapse');
    if (chips) chips.hidden = false;
    if (collapse) collapse.hidden = false;
    if (peek) {
      peek.hidden = modeRowOpen;
      peek.textContent = label;
      peek.classList.toggle('is-busy', busy);
      peek.title = claude ? '展开 ' + acpLabel(platNow) + ' 模式' : grok ? '展开 Grok 模式' : (busy ? '生成中不能改模式' : '展开模式');
    }
    row.querySelectorAll('[data-mode]').forEach((btn) => {
      const mode = btn.getAttribute('data-mode');
      btn.classList.toggle('on', mode === current);
      btn.setAttribute('aria-pressed', String(mode === current));
      btn.classList.toggle('is-busy', busy);
      btn.disabled = busy;
      btn.setAttribute('aria-disabled', busy ? 'true' : 'false');
      btn.title = claude ? acpLabel(platNow) + ' 模式' : grok ? 'Grok 模式' : (busy ? '生成中不能改模式' : '会话模式');
    });
    renderModelPeek();
  }

  let sessionModelCache = null;
  let sessionModelChip = '';
  let sessionModelToken = 0;
  let sessionModelBusy = false;
  let sessionModelOpen = false;
  let sessionModelReadError = '';
  const pendingModelWrites = new Map();
  let sessionModelId = '';
  let sessionModelSavingId = '';
  const chatgptModelSnapshots = new Map();
  const sessionModelRequests = new Map();
  const chatgptModelSaves = new Map();
  const CHATGPT_MODEL_CACHE_MS = 5 * 60 * 1000;
  let sessionModelRecheckTimer = null;
  let sessionModelRecheckDelay = 1500;

  function stopSessionModelRecheck() {
    clearTimeout(sessionModelRecheckTimer);
    sessionModelRecheckTimer = null;
  }

  function sessionModelNeedsRecheck() {
    return view && sessionModelId === view && sessionModelCache?.engine === 'chatgpt'
      && sessionModelCache.pending === true;
  }

  function scheduleSessionModelRecheck() {
    stopSessionModelRecheck();
    if (!sessionModelNeedsRecheck()) {
      sessionModelRecheckDelay = 1500;
      return;
    }
    if (document.hidden || chatgptModelSaves.has(view)) return;
    const sid = view;
    sessionModelRecheckTimer = setTimeout(() => {
      sessionModelRecheckTimer = null;
      if (view !== sid || document.hidden || !sessionModelNeedsRecheck()) return;
      sessionModelRecheckDelay = Math.min(30000, sessionModelRecheckDelay * 2);
      // Read confirmation only. Reposting a choice could overwrite a newer
      // desktop edit or interfere with the current turn.
      refreshSessionModel(false, true);
    }, sessionModelRecheckDelay);
  }

  function sessionModelStamp(id) {
    const row = ((frame && frame.sessions) || []).find(item => item && item.id === id) || {};
    return JSON.stringify([row.preferredModel || '', row.preferredEffort || '', row.preferredServiceTier || '']);
  }

  // Share capabilities across new session IDs, never another thread's selection.
  function lingerRememberChatgptCatalog(res) {
    if (res?.engine !== "chatgpt" || !Array.isArray(res.models) || !res.models.length) return;
    try {
      localStorage.setItem("linger.chatgpt.modelCatalog.v1", JSON.stringify({ at: Date.now(), models: res.models }));
    } catch {}
  }
  function lingerSeedChatgptCatalog(session) {
    try {
      const cached = JSON.parse(localStorage.getItem("linger.chatgpt.modelCatalog.v1") || "null");
      const age = Date.now() - cached?.at;
      if (!Number.isFinite(age) || age < 0 || age >= 5 * 60 * 1000 || !Array.isArray(cached.models) || !cached.models.length || !cached.models.every(row => row && typeof (row.id || row.name) === "string")) return null;
      const extra = session?.extra || {};
      const model = session?.preferredModel || extra.preferredModel || "";
      const effort = session?.preferredEffort || extra.preferredEffort || "";
      const tier = session?.preferredServiceTier || extra.preferredServiceTier || "";
      return { ok: true, engine: "chatgpt", models: cached.models, model, effort,
        modelLabel: session?.preferredModelLabel || extra.preferredModelLabel || model,
        effortLabel: session?.preferredEffortLabel || extra.preferredEffortLabel || effort,
        params: tier ? [{ id: "serviceTier", value: tier }] : [],
        source: "cached", applied: false, pending: false,
        note: "已显示缓存模型列表，正在核对当前会话设置" };
    } catch { return null; }
  }

  function rememberSessionModel(id, res) {
    if (res.engine !== 'chatgpt' || !modelRows(res).length) return;
    lingerRememberChatgptCatalog(res);
    const row = ((frame && frame.sessions) || []).find(item => item && item.id === id);
    if (row) {
      row.preferredModel = res.model || '';
      row.preferredEffort = res.effort || '';
      row.preferredServiceTier = res.serviceTier || currentParam(res, 'serviceTier');
    }
    chatgptModelSnapshots.delete(id);
    if (res.pending === true || res.applied === false) return;
    chatgptModelSnapshots.set(id, { res, at: Date.now(), stamp: JSON.stringify([
      res.model || '', res.effort || '', res.serviceTier || currentParam(res, 'serviceTier'),
    ]) });
    if (chatgptModelSnapshots.size > 100) chatgptModelSnapshots.delete(chatgptModelSnapshots.keys().next().value);
  }

  function sessionPlatform(id) {
    const text = String(id || '');
    if (/^grokbot-/i.test(text)) return 'grok-bot';
    const list = (frame && frame.sessions) || [];
    const row = list.find((item) => item && item.id === id);
    const plat = row && row.platform;
    if (plat === 'grok-bot') return 'grok-bot';
    if (/^antigravity-/i.test(text) || plat === 'antigravity') return 'antigravity';
    if (/^chatgpt-/i.test(text) || plat === 'chatgpt') return 'chatgpt';
    if (/^claude-/i.test(text) || plat === 'claude') return 'claude';
    if (/^kiro-ide-/i.test(text) || plat === 'kiro-ide') return 'kiro-ide';
    if (/^kiro-/i.test(text) || plat === 'kiro') return 'kiro';
    if (/^grok-/i.test(text) || plat === 'grok') return 'grok';
    const extra = row && (row.extra || row.payload);
    const extraPlat = extra && (extra.platform || extra.Platform);
    if (['antigravity', 'chatgpt', 'claude', 'kiro', 'kiro-ide', 'grok', 'grok-bot'].includes(extraPlat)) {
      return extraPlat;
    }
    return 'cursor';
  }

  function liveModelName(sessionId) {
    const live = lingerMobileComposerLiveOf(frame, sessionId);
    return live && live.modelName ? String(live.modelName) : '';
  }

  let pendingSessionModel = null;
  let sessionModelLoading = false;

  function sessionModelStatusText(res) {
    if (!res) return '';
    if (res.note) return res.note;
    if (res.engine !== 'chatgpt') return '';
    if (res.pending === true) return '已保存，等待同步到 ChatGPT 客户端';
    return res.applied === true ? '已在 ChatGPT 客户端生效' : '显示已保存的设置，生效状态尚未确认';
  }

  function modelChipText(res) {
    if (!res || res.ok === false) return '';
    const name = res.modelLabel || res.model || liveModelName(view) || '';
    if (!name || name === '模型') return '';
    const cursorEffort = res.engine === 'cursor' && (res.params || [])
      .find(row => /^(effort|reasoning|reasoning_effort)$/i.test(row?.id));
    const effort = cursorEffort?.value && cursorEffort.value !== res.effort
      ? cursorEffort.value : res.effortLabel || res.effort || '';
    const tierDef = res.engine === 'chatgpt' && selectedModelRow(res)
      ? (selectedModelRow(res).params || []).find((def) => def.id === 'serviceTier') : null;
    const current = currentParam(res, 'serviceTier') || res.serviceTier || '';
    const tierValue = current === 'default' ? 'standard' : current;
    const tier = tierDef && (tierDef.values || []).find((item) => tierValue && item.value === tierValue);
    const speed = res.model === 'default' ? '' : tier ? tier.label || tier.value : res.serviceTierLabel
      || ({ standard: '标准速度', priority: 'Fast' })[tierValue] || tierValue
      || (res.engine === 'chatgpt' && res.model && res.model !== 'default' ? '速度未确认' : '');
    const pending = res.engine === 'chatgpt' && res.source !== 'recorded' && res.pending === true;
    return [name, effort, speed, pending && '待同步'].filter(Boolean).join(' · ');
  }

  function sessionPrefChip(id) {
    if (pendingSessionModel && pendingSessionModel.id === id && pendingSessionModel.text
        && pendingSessionModel.text !== '模型') {
      return pendingSessionModel.text;
    }
    const list = (frame && frame.sessions) || [];
    const row = list.find((item) => item && item.id === id);
    const model = row && typeof row.preferredModel === 'string' ? row.preferredModel.trim() : '';
    if (!model || model === '模型') return '';
    const effort = row && typeof row.preferredEffort === 'string' ? row.preferredEffort.trim() : '';
    const engine = sessionPlatform(id);
    if (engine === 'antigravity') return row.preferredModelLabel || row.extra?.preferredModelLabel || '';
    if (engine === 'chatgpt') return modelChipText({ engine: 'chatgpt', model, effort,
      modelLabel: row.preferredModelLabel || model, effortLabel: row.preferredEffortLabel || effort,
      serviceTier: row.preferredServiceTier || '' });
    return effort ? model + ' · ' + effort : model;
  }

  function renderModelPeek() {
    const peek = $('model-peek');
    if (!peek) return;
    const modelPlat = sessionPlatform(view);
    const claudeModelRows = isAcpPlatform(modelPlat) ? claudeModelList(view) : [];
    if (!view || modelPlat === 'grok-bot' || (isAcpPlatform(modelPlat) && !sessionPrefChip(view) && !claudeModelRows.length)) {
      peek.hidden = true;
      syncComposerTools();
      return;
    }
    peek.hidden = false;
    const liveName = liveModelName(view);
    const prefText = sessionPrefChip(view);
    const chip = sessionModelChip && sessionModelChip !== '模型' ? sessionModelChip : '';
    const loading = sessionModelLoading && !chip && !prefText;
    const saving = modelSavingInView();
    peek.classList.toggle('is-loading', loading);
    peek.setAttribute('aria-busy', String(loading || saving));
    peek.textContent = chip || prefText || (sessionModelLoading ? '正在读取…' : (liveName || '选择模型'));
    peek.classList.toggle('is-busy', saving);
    syncComposerTools();
  }

  function syncComposerTools() {
    const row = $('composer-tools');
    if (!row) return;
    const shown = ['mode-peek', 'model-peek'].some((id) => {
      const el = $(id);
      return el && !el.hidden;
    });
    row.hidden = !shown;
  }

  function closeSessionModelSheet(restoreFocus = false) {
    if (!sessionModelOpen) return;
    sessionModelOpen = false;
    hideChatPanel('session-model');
    const opener = $('model-peek');
    opener?.setAttribute('aria-expanded', 'false');
    const sheet = $('session-model-sheet');
    lingerMobileSetPanel(sheet, false);
    // Back has already consumed this entry. Do not leave a visible panel
    // over the chat while waiting for a throttled exit animation.
    if (sheet) sheet.hidden = true;
    if (restoreFocus && view && opener && !opener.hidden) opener.focus({ preventScroll: true });
  }

  function placeComposerPopover(sheet, minRoom = 160) {
    if (!sheet || sheet.hidden || !sheet.parentElement) return;
    const top = sheet.parentElement.getBoundingClientRect().top;
    const viewportTop = window.visualViewport ? window.visualViewport.offsetTop : 0;
    const available = Math.max(0, Math.floor(top - viewportTop - 16));
    sheet.style.setProperty('--composer-pop-available', available + 'px');
    sheet.classList.toggle('is-viewport-pop', available < minRoom);
  }
  function placeSessionModelSheet() {
    const sheet = $('session-model-sheet');
    // Keep the controls above the keyboard even with a tall draft.
    placeComposerPopover(sheet, sheet?.classList.contains('is-chatgpt') ? 460 : 280);
  }
  function placeComposerPopovers() {
    placeComposerPopover($('cmd-sheet'));
    placeSessionModelSheet();
  }
  window.addEventListener('resize', placeComposerPopovers);
  if (window.visualViewport) {
    window.visualViewport.addEventListener('resize', placeComposerPopovers);
    window.visualViewport.addEventListener('scroll', placeComposerPopovers);
  }
  if (window.ResizeObserver) {
    new ResizeObserver(placeComposerPopovers).observe($('cmd-sheet').parentElement);
  }

  function modelRows(res) {
    return res && Array.isArray(res.models) ? res.models : [];
  }

  // Some clients acknowledge the selected values without resending the
  // catalog. Reuse only this session's options, never its previous values.
  function modelSaveReceipt(sid, previous, next) {
    if (!next || next.ok === false) throw new Error(next?.error || '切换失败');
    if ((next.sessionId && next.sessionId !== sid) || (next.engine && next.engine !== previous.engine)) {
      throw new Error('模型设置回执与当前会话不符，请重新读取');
    }
    return modelRows(next).length ? next : { ...next, models: modelRows(previous) };
  }

  function selectedModelRow(res) {
    const rows = modelRows(res);
    return rows.find((row) => (row.id || row.name) === res.model) || null;
  }

  function currentParam(res, id) {
    const rows = Array.isArray(res.params) ? res.params : [];
    const hit = rows.find((row) => row && row.id === id);
    return hit ? hit.value : isAcpPlatform(res?.engine)
      ? (selectedModelRow(res)?.params||[]).find(def=>def.id===id)?.values?.find(value=>value.default)?.value || '' : '';
  }

  function paramsPayload(res, patch) {
    const hit = selectedModelRow(res) || {};
    const defs = Array.isArray(hit.params) ? hit.params : [];
    const cur = {};
    (res.params || []).forEach((row) => {
      if (row && row.id) cur[row.id] = row.value;
    });
    if (patch) cur[patch.id] = patch.value;
    return defs.flatMap(def=>{
      const value=(def.values||[]).find(value=>value.value===cur[def.id])
        ||(def.values||[]).find(value=>value.default)||def.values?.[0];
      return value ? [{id:def.id,value:value.value}] : [];
    });
  }

  let renderedModelCatalog = '';

  function updateModelSelection(body, res) {
    for (const button of body.querySelectorAll('.status-chip')) {
      const data = button.dataset;
      const pressed = data.model != null ? data.model === res.model
        : data.effort != null ? data.effort === res.effort
        : data.max != null ? !!res.maxMode : data.value === currentParam(res, data.param);
      button.classList.toggle('on', pressed);
      button.setAttribute('aria-pressed', String(pressed));
      if (data.max != null) {
        button.dataset.max = pressed ? '0' : '1';
        button.textContent = pressed ? 'Max 已开启' : 'Max 已关闭';
      }
      if (sessionModelBusy) button.setAttribute('aria-disabled', 'true');
      else button.removeAttribute('aria-disabled');
    }
  }

  function renderSessionModelSheet() {
    const body = $('session-model-body');
    const note = $('session-model-note');
    if (!body || !sessionModelOpen) return;
    const res = sessionModelCache;
    const sheet = $('session-model-sheet');
    const focused = body.contains(document.activeElement) ? document.activeElement.dataset : null;
    const scrollTop = body.scrollTop;
    const previousList = body.querySelector('.session-model-options');
    const modelScroll = previousList?.scrollTop || 0;
    const chatgpt = res ? res.engine === 'chatgpt' : sessionPlatform(view) === 'chatgpt';
    const antigravity = res ? res.engine === 'antigravity' : sessionPlatform(view) === 'antigravity';
    if (sheet) {
      sheet.classList.toggle('is-chatgpt', chatgpt);
      sheet.classList.toggle('is-antigravity', antigravity);
      sheet.querySelector('.sheet-title').textContent = chatgpt ? '模型、推理强度和速度' : antigravity ? '模型和推理强度' : '模型和档位';
    }
    placeSessionModelSheet();
    if (note) {
      const text = sessionModelReadError ? '' : sessionModelBusy ? '正在保存设置…' : sessionModelStatusText(res);
      note.hidden = !text;
      note.textContent = text;
      note.setAttribute('role', 'status');
      note.setAttribute('aria-live', 'polite');
    }
    body.setAttribute('aria-busy', String(modelSavingInView() || (!res && !sessionModelReadError)));
    // Keep the actual controls under a finger while a save or a background
    // refresh completes. Rebuild only when the available choices change.
    const row = res && selectedModelRow(res);
    const catalog = res && !sessionModelReadError && modelRows(res).length
      ? JSON.stringify([sessionModelId, res.engine, res.models, res.modelSelectionDisabled, res.efforts,
          row?.efforts, row?.effortHeading, row?.supportsMaxMode, row?.params]) : '';
    if (catalog && catalog === renderedModelCatalog && previousList) {
      updateModelSelection(body, res);
      return;
    }
    renderedModelCatalog = catalog;
    body.replaceChildren();
    if (sessionModelReadError) {
      const recovery = document.createElement('div');
      recovery.className = 'session-model-recovery';
      const error = document.createElement('div');
      error.setAttribute('role', 'alert');
      error.textContent = sessionModelReadError + (res ? '。下方显示上次读取的设置。' : '');
      const retry = document.createElement('button');
      retry.type = 'button';
      retry.className = 'cmd-retry';
      retry.dataset.modelRetry = '';
      retry.textContent = '重试';
      recovery.append(error, retry);
      body.append(recovery);
      if (!res) return;
    } else if (!res) {
      const loading = document.createElement('div');
      loading.className = 'pick-empty';
      loading.setAttribute('role', 'status');
      loading.textContent = '正在读取模型和档位…';
      body.append(loading);
      return;
    }
    const modelBlock = document.createElement('div');
    modelBlock.className = 'session-model-block session-model-block--models';
    const modelLabel = document.createElement('div');
    modelLabel.className = 'field-label';
    modelLabel.textContent = '模型';
    modelBlock.append(modelLabel);
    const modelOptions = document.createElement('div');
    modelOptions.className = 'session-model-options';
    modelOptions.setAttribute('role', 'group');
    modelOptions.setAttribute('aria-label', '模型');
    modelBlock.append(modelOptions);
    const models = modelRows(res);
    if (!models.length) {
      modelBlock.append(Object.assign(document.createElement('div'), {
        className: 'field-note',
        textContent: res.modelLabel || res.model || '暂时没有可选模型',
      }));
    }
    models.forEach((row) => {
      const id = row.id || row.name || '';
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'status-chip';
      btn.dataset.model = id;
      btn.textContent = row.label || row.name || id || '不指定';
      btn.disabled = !id || (chatgpt && !!res.modelSelectionDisabled) || row.disabled === true;
      modelOptions.append(btn);
    });
    body.append(modelBlock);
    const settings = document.createElement('div');
    settings.className = 'session-model-settings';
    if (['grok', 'chatgpt', 'claude', 'kiro', 'kiro-ide', 'antigravity'].includes(res.engine)) {
      const hit = selectedModelRow(res);
      const efforts = hit && Array.isArray(hit.efforts) && hit.efforts.length
        ? hit.efforts
        : (res.efforts || []);
      if (efforts.length) {
        const block = document.createElement('div');
        block.className = 'session-model-block';
        const label = document.createElement('div');
        label.className = 'field-label';
        label.textContent = hit?.effortHeading || (chatgpt || antigravity ? '推理强度' : '推理档位');
        block.append(label);
        const options = antigravity ? document.createElement('div') : block;
        if (antigravity) {
          options.className = 'antigravity-effort-options';
          options.setAttribute('role', 'group');
          options.setAttribute('aria-label', label.textContent);
          block.append(options);
        }
        efforts.forEach((item) => {
          const btn = document.createElement('button');
          btn.type = 'button';
          btn.className = 'status-chip';
          btn.dataset.effort = item.id;
          btn.textContent = item.label || item.id;
          btn.disabled = antigravity && (item.disabled === true || efforts.length === 1);
          options.append(btn);
        });
        settings.append(block);
      }
    }
    const hit = res.engine === 'grok' ? null : selectedModelRow(res);
    if (hit?.supportsMaxMode) {
      const block = document.createElement('div');
      block.className = 'session-model-block';
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'status-chip';
      btn.dataset.max = '';
      block.append(btn);
      settings.append(block);
    }
    const defs = hit && Array.isArray(hit.params) ? hit.params : [];
    defs.forEach((def) => {
      if (!def || !def.id || !Array.isArray(def.values) || !def.values.length) return;
      const block = document.createElement('div');
      block.className = 'session-model-block';
      const label = document.createElement('div');
      label.className = 'field-label';
      label.textContent = /^effort$/i.test(def.name || def.id) ? '推理强度' : def.name || def.id;
      block.append(label);
      def.values.forEach((item) => {
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'status-chip';
        btn.dataset.param = def.id;
        btn.dataset.value = item.value;
        btn.textContent = item.label || item.value;
        block.append(btn);
      });
      settings.append(block);
    });
    if (settings.childElementCount) body.append(settings);
    for (const group of settings.children) {
      const label = group.querySelector('.field-label');
      if (label && !group.querySelector('[role=group]')) {
        group.setAttribute('role', 'group');
        group.setAttribute('aria-label', label.textContent);
      }
    }
    // Replacing options must not return someone reading a long catalog to its first row.
    updateModelSelection(body, res);
    if (previousList) {
      modelOptions.scrollTop = modelScroll;
    } else if (modelOptions.scrollHeight > modelOptions.clientHeight) {
      const selected = modelOptions.querySelector('[aria-pressed=true]');
      if (selected) modelOptions.scrollTop = selected.offsetTop - (modelOptions.clientHeight - selected.offsetHeight) / 2;
    }
    body.scrollTop = scrollTop;
    for (const button of body.querySelectorAll('button')) {
      if (focused && !button.disabled && (
          focused.model != null && button.dataset.model === focused.model ||
          focused.effort != null && button.dataset.effort === focused.effort ||
          focused.max != null && button.dataset.max != null ||
          focused.param != null && button.dataset.param === focused.param && button.dataset.value === focused.value)) {
        button.focus({ preventScroll: true });
      }
    }
  }

  async function refreshSessionModel(openSheet, forceRefresh = false) {
    const modelPlat = sessionPlatform(view);
    if (!view || modelPlat === 'grok-bot') {
      sessionModelCache = null;
      sessionModelChip = '';
      sessionModelLoading = false;
      renderModelPeek();
      closeSessionModelSheet();
      return;
    }
    const sid = view;
    const token = ++sessionModelToken;
    if (sessionModelId !== sid) {
      stopSessionModelRecheck();
      sessionModelRecheckDelay = 1500;
      sessionModelId = sid;
      sessionModelCache = null;
      sessionModelChip = '';
    }
    sessionModelReadError = '';
    // Re-entering a conversation during its save restores its own snapshot.
    // Another session's write must not lock this one or replace its options.
    const pending = pendingModelWrites.get(sid);
    sessionModelBusy = !!pending;
    sessionModelSavingId = pending ? sid : '';
    const saving = chatgptModelSaves.get(sid)?.shown || pending;
    if (saving) {
      sessionModelCache = saving;
      sessionModelChip = modelChipText(saving);
      sessionModelLoading = false;
      renderModelPeek();
      if (sessionModelOpen) renderSessionModelSheet();
      return;
    }
    const forceLive = (openSheet || forceRefresh) && modelPlat === 'chatgpt';
    const cached = modelPlat === 'chatgpt' && chatgptModelSnapshots.get(sid);
    // Show the last options immediately while refreshing desktop state.
    // A click invalidates this GET before it can replace the new choice.
    if (!sessionModelCache && modelPlat === 'chatgpt') {
      const session = ((frame && frame.sessions) || []).find(item => item.id === sid);
      sessionModelCache = cached ? cached.res : lingerSeedChatgptCatalog(session);
    }
    if (sessionModelOpen) renderSessionModelSheet();
    if (!forceLive && cached && Date.now() - cached.at < CHATGPT_MODEL_CACHE_MS && cached.stamp === sessionModelStamp(sid)) {
      sessionModelCache = cached.res;
      sessionModelChip = modelChipText(cached.res);
      sessionModelLoading = false;
      renderModelPeek();
      if (sessionModelOpen) renderSessionModelSheet();
      return;
    }
    const known = sessionPrefChip(sid);
    if (known && (modelPlat === 'chatgpt' || !sessionModelCache)) {
      sessionModelChip = modelChipText(sessionModelCache) || known;
    }
    sessionModelLoading = !known && !sessionModelCache;
    renderModelPeek();
    try {
      let request = sessionModelRequests.get(sid);
      if (!request) {
        request = api('/api/session-model?sessionId=' + encodeURIComponent(sid), undefined, { background: !openSheet });
        sessionModelRequests.set(sid, request);
        request.finally(() => {
          if (sessionModelRequests.get(sid) === request) sessionModelRequests.delete(sid);
        }).catch(() => {});
      }
      const res = antigravityPickerState(await request);
      if (token !== sessionModelToken || view !== sid) return;
      if (!res || res.ok === false || res.sessionId && res.sessionId !== sid) {
        throw new Error(res?.error || '模型读取失败');
      }
      sessionModelCache = res;
      rememberSessionModel(sid, res);
      const shown = modelChipText(res);
      sessionModelChip = shown || known || '';
      if (pendingSessionModel && pendingSessionModel.id === sid) pendingSessionModel = null;
      renderModelPeek();
      if (sessionModelOpen) renderSessionModelSheet();
    } catch (e) {
      if (token !== sessionModelToken || view !== sid || !sessionModelOpen) return;
      const message = String(e?.message || '').trim();
      sessionModelReadError = !message || message.includes('auth') || message === '模型读取失败'
        ? '模型读取失败' : '模型读取失败 · ' + message;
      renderSessionModelSheet();
    } finally {
      if (token === sessionModelToken) {
        sessionModelLoading = false;
        renderModelPeek();
        scheduleSessionModelRecheck();
      }
    }
  }

  async function commitChatgptModel(patch) {
    const sid = view;
    stopSessionModelRecheck();
    sessionModelRecheckDelay = 1500;
    const state = sessionModelCache;
    const model = patch.model ?? state.model;
    const changedModel = model !== state.model;
    const row = modelRows(state).find(item => (item.id || item.name) === model);
    const efforts = row?.efforts || [];
    let effort = patch.effort ?? (changedModel ? '' : state.effort);
    if (!efforts.some(item => item.id === effort)) effort = (efforts.find(item => item.default) || efforts[0])?.id || '';
    const modelParams = (row?.params || []).flatMap(def => {
      const wanted = patch.param?.id === def.id ? patch.param.value : !changedModel && currentParam(state, def.id);
      const value = (def.values || []).find(item => item.value === wanted) || def.values?.[0];
      return value ? [{ id: def.id, value: value.value }] : [];
    });
    const shown = { ...state, model, modelLabel: row?.label || model, effort,
      effortLabel: efforts.find(item => item.id === effort)?.label || effort,
      params: modelParams, serviceTier: modelParams.find(item => item.id === 'serviceTier')?.value || '',
      applied: false, pending: true, note: '正在保存最后选择…' };
    ++sessionModelToken;
    sessionModelRequests.delete(sid);
    sessionModelCache = shown;
    sessionModelChip = modelChipText(shown);
    sessionModelLoading = false;
    const choice = { sessionId: sid, model, effort, maxMode: false, modelParams };
    const queued = chatgptModelSaves.get(sid);
    if (queued) {
      queued.next = choice;
      queued.shown = shown;
      renderModelPeek();
      renderSessionModelSheet();
      return;
    }
    const job = { next: choice, shown, confirmed: state };
    chatgptModelSaves.set(sid, job);
    renderModelPeek();
    renderSessionModelSheet();
    syncSendEnabled();
    try {
      while (job.next) {
        const current = job.next;
        job.next = null;
        try {
          const next = await api('/api/session-model', current);
          job.confirmed = modelSaveReceipt(sid, job.confirmed, next);
        } catch (error) {
          if (!job.next && view === sid && !String(error).includes('auth')) showToast(String(error.message || error));
        }
        if (!job.next) {
          rememberSessionModel(sid, job.confirmed);
          if (view === sid) {
            sessionModelCache = job.confirmed;
            sessionModelChip = modelChipText(job.confirmed);
          }
        }
      }
    } finally {
      chatgptModelSaves.delete(sid);
      renderModelPeek();
      if (view === sid) renderSessionModelSheet();
      syncSendEnabled();
      scheduleSessionModelRecheck();
    }
  }

  async function commitSessionModel(patch) {
    if (!view || sessionModelId !== view || !sessionModelCache || pendingModelWrites.has(view)) return;
    sessionModelReadError = '';
    if (sessionModelCache.engine === 'chatgpt') return commitChatgptModel(patch);
    const sid = view;
    // A GET started before this save must never restore the old selection.
    ++sessionModelToken;
    sessionModelRequests.delete(sid);
    const res = sessionModelCache;
    const model = patch.model != null ? patch.model : (res.model || '');
    const modelChanged = model !== res.model;
    const nextModel = modelRows(res).find(row => (row.id || row.name) === model);
    const defaultEffort = nextModel?.efforts?.find(item => item.default)?.id || '';
    let effort = patch.effort ?? (modelChanged ? defaultEffort : res.effort || '');
    if (res.engine === 'antigravity' && model === res.model && effort === (res.effort || '')) return;
    const maxMode = patch.maxMode != null ? !!patch.maxMode
      : model === res.model && !!res.maxMode;
    let modelParams = [];
    if (res.engine !== 'grok') {
      const basis = patch.model && patch.model !== res.model
        ? Object.assign({}, res, { model: patch.model, params: [] })
        : res;
      modelParams = paramsPayload(basis, patch.param || null);
      if (res.engine === 'cursor') {
        const parameter = modelParams.find(row => /^(effort|reasoning|reasoning_effort)$/i.test(row.id));
        if (parameter) effort = parameter.value;
      }
    }
    pendingModelWrites.set(sid, res);
    sessionModelBusy = true;
    sessionModelSavingId = sid;
    sessionModelLoading = false;
    renderModelPeek();
    renderSessionModelSheet();
    syncSendEnabled();
    try {
      const next = modelSaveReceipt(sid, res, antigravityPickerState(await api('/api/session-model', {
        sessionId: sid,
        model,
        effort,
        maxMode,
        modelParams,
      })));
      if (view !== sid) return;
      rememberSessionModel(sid, next);
      sessionModelCache = next;
      sessionModelChip = modelChipText(next);
      if (next.engine === 'grok' && next.note) showSuccess(next.note);
      if (next.engine === 'chatgpt' && next.applied === true && !next.pending) {
        showSuccess(sessionModelStatusText(next) || '模型设置已应用');
      }
    } catch (e) {
      if (view === sid && !String(e).includes('auth')) showToast(String(e.message || e));
    } finally {
      pendingModelWrites.delete(sid);
      if (sessionModelSavingId === sid) {
        sessionModelBusy = false;
        sessionModelSavingId = '';
      }
      if (view === sid) {
        renderModelPeek();
        renderSessionModelSheet();
        syncSendEnabled();
      }
    }
  }

  function onSessionModelClick(ev) {
    const btn = ev.target && ev.target.closest && ev.target.closest('button');
    if (!btn || btn.disabled || !sessionModelOpen || !view || view !== sessionModelId || sessionModelBusy) return;
    if (btn.dataset.modelRetry != null) {
      btn.disabled = true;
      refreshSessionModel(true, true);
      return;
    }
    if (!sessionModelCache) return;
    if (btn.dataset.model != null && btn.dataset.model !== '') {
      commitSessionModel({ model: btn.dataset.model });
      return;
    }
    if (btn.dataset.effort != null) {
      commitSessionModel({ effort: btn.dataset.effort });
      return;
    }
    if (btn.dataset.max != null) {
      commitSessionModel({ maxMode: btn.dataset.max === '1' });
      return;
    }
    if (btn.dataset.param) {
      commitSessionModel({ param: { id: btn.dataset.param, value: btn.dataset.value || '' } });
    }
  }

  function writeLocalComposerLive(sessionId, patch) {
    if (!frame) frame = {};
    if (!frame.composerLive || typeof frame.composerLive !== 'object') frame.composerLive = {};
    const key = lingerMobileComposerIdOf(sessionId) || sessionId;
    const cur = lingerMobileComposerLiveOf(frame, sessionId);
    frame.composerLive[key] = {
      unifiedMode: lingerMobileNormalizeComposerMode(patch.unifiedMode || cur.unifiedMode),
      generating: patch.generating != null ? !!patch.generating : cur.generating,
    };
  }

  function rememberGrokMode(sid, mode) {
    const list = (frame && frame.sessions) || [];
    const row = list.find((item) => item && item.id === sid);
    if (row) row.grokMode = mode;
    const active = frame && frame.activeSession;
    if (active && active.id === sid) {
      if (!active.extra || typeof active.extra !== 'object') active.extra = {};
      active.extra.preferredMode = mode;
    }
  }

  async function pickComposerMode(mode) {
    if (!view) return;
    if (['grok-bot', 'chatgpt', 'antigravity', 'kiro', 'kiro-ide'].includes(sessionPlatform(view))) return;
    const sid = view;
    if (sessionPlatform(sid) === 'grok') {
      const next = GROK_MODE_CHIPS.some((row) => row[0] === mode) ? mode : '';
      if (!next) {
        showToast('没有这个 Grok 模式');
        return;
      }
      if (next === grokModeOf(sid)) {
        setModeRowOpen(false);
        return;
      }
      setModeRowOpen(false);
      try {
        const res = await api('/api/mode', { sessionId: sid, mode: next });
        if (!res || res.ok === false) {
          showToast((res && res.error) || '切换失败');
          return;
        }
        rememberGrokMode(sid, res.mode || next);
        if (view === sid) renderModeRow();
        showSuccess(res.note || '已记下，下次从 Linger 发送时生效');
      } catch (e) {
        if (!String(e).includes('auth')) showToast(String(e.message || e));
      }
      return;
    }
    if (isAcpPlatform(sessionPlatform(sid))) {
      const next = claudeModeRows(sid).some((row) => (row.id || row.modeId) === mode) ? mode : '';
      if (!next) {
        showToast('没有这个 ' + acpLabel(sessionPlatform(sid)) + ' 模式');
        return;
      }
      if (next === claudeModeOf(sid)) {
        setModeRowOpen(false);
        return;
      }
      setModeRowOpen(false);
      try {
        const res = await api('/api/mode', { sessionId: sid, mode: next });
        if (!res || res.ok === false) {
          showToast((res && res.error) || '切换失败');
          return;
        }
        rememberGrokMode(sid, res.mode || next);
        if (view === sid) renderModeRow();
        showSuccess(res.note || '已记下，下次从 Linger 发送时生效');
      } catch (e) {
        if (!String(e).includes('auth')) showToast(String(e.message || e));
      }
      return;
    }
    const next = lingerMobileNormalizeComposerMode(mode);
    const live = lingerMobileComposerLiveOf(frame, sid);
    if (live.generating) return;
    if (next === live.unifiedMode) {
      setModeRowOpen(false);
      return;
    }
    const prev = live.unifiedMode;
    const token = ((pendingModes[sid] && pendingModes[sid].token) || 0) + 1;
    pendingModes[sid] = { next, prev, token, at: Date.now() };
    writeLocalComposerLive(sid, { unifiedMode: next, generating: false });
    setModeRowOpen(false);
    const mine = () => pendingModes[sid] && pendingModes[sid].token === token;
    const revert = () => {
      if (!mine()) return;
      delete pendingModes[sid];
      if (lingerMobileComposerLiveOf(frame, sid).unifiedMode !== next) return;
      writeLocalComposerLive(sid, { unifiedMode: prev });
      if (view === sid) setModeRowOpen(true);
    };
    try {
      const res = await api('/api/mode', { sessionId: sid, mode: next });
      if (res && res.ok) {
        if (mine()) pendingModes[sid].at = Date.now();
        return;
      }
      if (!mine()) return;
      const msg = (res && res.error) || '切换失败';
      if (/unknown cmd|setMode not available|no linger composer/i.test(msg)) {
        showToast('请重装补丁并重启 Cursor');
      } else if (/no handle|未挂上|找不到承载|补丁未报到/i.test(msg)) {
        showToast(/未挂上/.test(msg) ? '会话未挂上 Cursor 对话' : '补丁未报到这条对话');
      } else {
        showToast(msg);
      }
      revert();
    } catch (e) {
      if (!String(e).includes('auth')) showToast(String(e.message || e));
      revert();
    }
  }

  // ---- SSE ----------------------------------------------------------------
  // Sync can stay healthy through HTTP while SSE reconnects. Verify that path
  // before dimming an established page; a confirmed outage still shows after
  // 600ms. Successful data from either transport clears the notice.
  let connBannerTimer = null;
  let connHideTimer = null;
  let everConnected = false;
  let connShownAt = 0;
  let lastConnectionContactAt = 0;
  const CONNECTION_VERIFY_GRACE_MS = 3000;
  function revealConn(label, dim) {
    document.querySelectorAll('.conn-inline').forEach((el) => {
      const text = el.querySelector('.conn-text');
      if (text) text.textContent = label;
      el.classList.add('show');
    });
    if (!connShownAt) connShownAt = Date.now();
    const app = $('app');
    if (app) app.classList.toggle('is-offline', !!dim);
    if (frame) renderBridgeChip();
    if (dim) window.lingerSessionAutonomy?.setConnected(false);
    connBusy = true;
    paintNet();
    paintTurnLiveStatus();
    flightOn('conn');
  }
  function hideConn() {
    clearTimeout(connHideTimer);
    document.querySelectorAll('.conn-inline').forEach((el) => el.classList.remove('show'));
    const app = $('app');
    if (app?.classList.contains('is-offline')) {
      app.classList.remove('is-offline');
      if (frame) renderBridgeChip();
    }
    connShownAt = 0;
    connBusy = false;
    paintNet();
    paintTurnLiveStatus();
    flightOff('conn');
  }
  function setConn(ok, confirmedFailure = false) {
    clearTimeout(connBannerTimer);
    clearTimeout(connHideTimer);
    if (ok) {
      window.lingerSessionAutonomy?.setConnected(true);
      lastConnectionContactAt = Date.now();
      everConnected = true;
      // The inline chip may linger for the minimum. The full-screen loader
      // must not: the socket is already up.
      delete flightWhy.conn;
      connBusy = false;
      paintNet();
      paintFlight();
      const elapsed = connShownAt ? Date.now() - connShownAt : CONNECTION_NOTICE_MIN_MS;
      if (connShownAt && elapsed < CONNECTION_NOTICE_MIN_MS) {
        clearTimeout(connHideTimer);
        connHideTimer = setTimeout(hideConn, CONNECTION_NOTICE_MIN_MS - elapsed);
      } else {
        hideConn();
      }
      return;
    }
    const label = everConnected ? '\u6b63\u5728\u91cd\u8fde\u2026' : '\u6b63\u5728\u8fde\u63a5\u2026';
    if (!everConnected) {
      revealConn(label, false);
      return;
    }
    const delay = confirmedFailure ? 600
      : Math.max(600, CONNECTION_VERIFY_GRACE_MS - (Date.now() - lastConnectionContactAt));
    connBannerTimer = setTimeout(() => revealConn(label, true), delay);
  }

  // Reconnect is owned by the page, not only by EventSource. The browser
  // retries network drops, but a non-200 (relay 503, desktop restart) puts
  // EventSource straight into CLOSED and it never retries. CLOSED rebuilds
  // with backoff. These bindings were dropped in the loading change, so
  // connect() threw and the full-screen loader never got a chance to hide.
  let es = null;
  let lastSseContactAt = 0;
  let reconnectTimer = null;
  let reconnectDelay = 1000;
  const RECONNECT_MAX_MS = 15000;

  function scheduleReconnect() {
    clearTimeout(reconnectTimer);
    reconnectTimer = setTimeout(connect, reconnectDelay);
    reconnectDelay = Math.min(reconnectDelay * 2, RECONNECT_MAX_MS);
  }

  // 事件流没开起来时，快照接口照样能画出列表。401/403 停掉重试，回到登录，
  // 不再把失效配对一直显示成「正在连接」。
  let statePollTimer = null;
  let authDead = false;
  let probeFails = 0;
  function showAuthDead(status) {
    if (authDead) return;
    authDead = true;
    clearTimeout(reconnectTimer);
    clearInterval(statePollTimer);
    statePollTimer = null;
    if (es) {
      es.onopen = null;
      es.onerror = null;
      es.close();
      es = null;
    }
    const hadToken = !!token;
    try {
      if (hadToken) localStorage.removeItem('linger.mobile.token');
      else localStorage.removeItem('linger.mobile.accountSession');
    } catch (e) {}
    hideConn();
    flightOff('conn');
    const list = $('list-screen');
    const gate = $('pair-screen');
    if (list) list.hidden = true;
    if (gate) gate.hidden = false;
    startAccountGate($);
    const err = $('account-err');
    if (err) {
      err.textContent = status === 403
        ? '桌面端已关闭手机同步'
        : (hadToken ? '配对已失效，请重新扫上面的局域网码' : '登录已失效，请重新登录');
    }
  }
  let stateProbeInFlight = null;
  let lastStateSnapshotAt = 0;
  async function probeState(force = false) {
    if (authDead || context.stopped) return;
    // A request suspended by the lock screen must not block the foreground
    // refresh until its timeout. Retire it even if abort arrives too late.
    if (stateProbeInFlight) {
      if (!force) return;
      stateProbeInFlight.controller?.abort();
    }
    if (!force && frame && document.hidden) return;
    // OPEN describes the socket, not whether state is still arriving. Check
    // freshness each foreground second; tolerate short state gaps while replying.
    const statuses = frame?.waitSnapshot?.sessionRuntimeStatuses || {};
    const maxAge = Object.values(statuses).some(status => status?.status === 'replying') ? 1500 : 15000;
    if (!force && !decisionNeedsRefresh && es && es.readyState === EventSource.OPEN && frame
      && Date.now() - lastStateSnapshotAt < maxAge
      && !(view && transcriptErrorFor === view && !viewRequest)) return;
    const ctrl = typeof AbortController === 'function' ? new AbortController() : null;
    const probe = { controller: ctrl, outboxView: view };
    stateProbeInFlight = probe;
    const isCurrent = () => stateProbeInFlight === probe && !context.stopped;
    const measurement = context.syncDiagnostics?.begin(force);
    const killer = ctrl ? setTimeout(() => ctrl.abort(), 8000) : 0;
    try {
      // Status must not wait for a multi-megabyte transcript (including images).
      // Existing cache/tail merging paints immediately; history has its own read.
      const path = probe.outboxView ? '/api/state?outboxView=' + encodeURIComponent(probe.outboxView) : '/api/state';
      const res = await fetch(withAuth(path), { cache: 'no-store', signal: ctrl ? ctrl.signal : undefined });
      if (measurement) {
        measurement.requestAndTransferMs = performance.now() - measurement.started;
        measurement.status = res.status; measurement.outcome = res.ok ? 'decoding' : 'http-error';
      }
      if (!isCurrent()) return;
      if (res.status === 401 || res.status === 403) {
        showAuthDead(res.status);
        return;
      }
      if (!res.ok) {
        probeFails += 1;
        if (!es || es.readyState !== EventSource.OPEN) setConn(false, true);
        return;
      }
      const parseStarted = measurement ? performance.now() : 0;
      const data = await res.json();
      if (measurement) {
        measurement.parseMs = performance.now() - parseStarted;
        context.syncDiagnostics?.decoded(measurement, data);
      }
      if (!isCurrent()) return;
      probeFails = 0;
      decisionNeedsRefresh=false;
      const applyStarted = measurement ? performance.now() : 0;
      if (measurement) measurement.outcome = 'applying';
      applyStateFrame(data);
      if (measurement) { measurement.applyMs = performance.now() - applyStarted; measurement.outcome = frame === data ? 'applied' : 'discarded'; }
      if (view && transcriptErrorFor === view && !viewRequest) requestViewFrame(view, { keepError: true });
      $('decision-card')?.querySelectorAll('.decision-actions button').forEach(b=>{b.disabled=b.dataset.previewBlocked==='1'||b.dataset.sourceDisconnected==='1';});
      setConn(true);
      return true;
    } catch (e) {
      if (measurement && measurement.outcome === 'decoding') measurement.outcome = 'parse-error';
      else if (measurement && measurement.outcome === 'applying') measurement.outcome = 'apply-error';
      if (!isCurrent()) return;
      probeFails += 1;
      if (!es || es.readyState !== EventSource.OPEN) setConn(false, true);
      if (probeFails >= 2 && !everConnected) {
        revealConn('连不上电脑。同一 Wi-Fi 请重扫局域网码', false);
      }
    } finally {
      if (killer) clearTimeout(killer);
      if (measurement) {
        if (!isCurrent()) measurement.outcome = 'superseded';
        else if (ctrl?.signal.aborted) measurement.outcome = 'aborted';
        context.syncDiagnostics?.end(measurement);
      }
      if (stateProbeInFlight === probe) stateProbeInFlight = null;
    }
  }
  function ensureStatePoll() {
    if (statePollTimer || authDead) return;
    probeState();
    statePollTimer = setInterval(probeState, 1000);
  }

  function connect() {
    clearTimeout(reconnectTimer);
    reconnectTimer = null;
    if (authDead) return;
    if (!everConnected) revealConn('\u6b63\u5728\u8fde\u63a5\u2026', false);
    else if (Date.now() - lastConnectionContactAt >= CONNECTION_VERIFY_GRACE_MS) {
      connBusy = true; paintNet(); flightOn('conn');
    }
    ensureStatePoll();
    if (es) {
      es.onopen = null;
      es.onerror = null;
      es.close();
    }
    // 每次都用当前视角建连接：断线期间用户可能已经换了会话。
    const url = withAuth('/api/events') + (view ? '&view=' + encodeURIComponent(view) : '');
    const source = new EventSource(url);
    es = source;
    source.addEventListener('state', (ev) => {
      if (context.stopped || es !== source) return;
      applyStateFrame(JSON.parse(ev.data));
      lastSseContactAt = Date.now();
      setConn(true);
      context.syncDiagnostics?.event('sse-state');
      window.dispatchEvent(new CustomEvent('linger-autonomy-frame',{detail:frame}));
    });
    source.addEventListener('mirror', (ev) => {
      if (context.stopped || es !== source) return;
      mergeMirror(JSON.parse(ev.data));
      lastSseContactAt = Date.now();
      setConn(true);
    });
    source.addEventListener('ping', () => {
      if (context.stopped || es !== source) return;
      lastSseContactAt = Date.now();
      setConn(true);
    });
    source.onopen = () => {
      if (context.stopped || es !== source) return;
      context.syncDiagnostics?.event('sse-open');
      lastSseContactAt = Date.now();
      reconnectDelay = 1000;
      setConn(true);
      // 重连后的首帧是全量快照，不当事件：断线期间谁回来了，列表徽标会如实显示。
      prevStatuses = null;
      // 浏览器自己重连时用的是最初的 URL，视角与镜像订阅都可能已经变了——连上后各自校正。
      // 每一条新连接都报当前可见性。锁屏后服务端会沿用上一份 hidden；页面醒着时
      // 必须报回来，否则人已经在看列表，锁屏推送还会继续来。
      reportVisibility();
      // Re-register the live feed and resume archive deltas on the new stream.
      if (mirrorArchiveScope) {
        mirrorArchiveScope.subscribed = false;
        mirrorArchiveScope.resubscribe = mirrorArchiveScope.subscribing;
      }
      wakeExecutionSync();
    };
    source.onerror = () => {
      if (authDead || context.stopped || es !== source) return;
      context.syncDiagnostics?.event('sse-error');
      // 首帧后仍显示断线芯片；flightCovered 会保留已有页面，不盖整页加载。
      setConn(false);
      // A stream error alone does not mean the desktop is unreachable. Let
      // the existing state request verify connectivity without cancelling it.
      probeState();
      // CONNECTING = 浏览器正在自己重试（网络错误），别叠着再连；CLOSED = 它放弃了，自己来。
      if (source.readyState === EventSource.CLOSED) scheduleReconnect();
    };
  }

  /** Refresh immediately on resume; replace only closed or stale streams. */
  function reconnectNow() {
    decisionNeedsRefresh=true;
    $('decision-card')?.querySelectorAll('.decision-actions button').forEach(b=>{b.disabled=true;});
    reconnectDelay = 1000;
    if (!es || es.readyState !== EventSource.OPEN || Date.now() - lastSseContactAt >= 20000) {
      connect();
      mirrorArchiveFeed.chatgptComplete?.wake();
    } else wakeExecutionSync();
    probeState(true);
  }

  // ---- 事件绑定 -----------------------------------------------------------
  // 手指、滚轮或按下都算人接管了视口。全量帧还在路上时不要再把人拽回贴底。
  function releaseOpenSnap() {
    chatSnapSessionId = '';
    anchorEpoch += 1;
    snapReleaseFor = '';
    snapReleaseToken += 1;
    rememberChatPosition();
  }
  $('messages').addEventListener('touchstart', releaseOpenSnap, { passive: true });
  $('messages').addEventListener('wheel', releaseOpenSnap, { passive: true });
  $('messages').addEventListener('pointerdown', releaseOpenSnap);
  $('messages').addEventListener('focusin', releaseOpenSnap);
  $('messages').addEventListener('keydown', event => {
    if (['ArrowUp', 'ArrowDown', 'PageUp', 'PageDown', 'Home', 'End', ' '].includes(event.key)) releaseOpenSnap();
  });
  $('messages').addEventListener('scroll', () => { rememberChatPosition(); renderTurnJump(); }, { passive: true });
  $('turn-jump').addEventListener('click', () => {
    if (turnLiveHost.classList.contains('docked')) { turnFollow.resume(); return; }
    releaseOpenSnap();
    const box = $('messages');
    const target = box.scrollTop + turnLiveHost.getBoundingClientRect().bottom - box.getBoundingClientRect().bottom + 8;
    box.scrollTop = Math.max(0, target);
    rememberChatPosition();
    renderTurnJump();
  });
  if (window.ResizeObserver) {
    let chatResizeFrame = 0;
    chatResizeObserver = new ResizeObserver(() => {
      // Scroll padding and process height can resize the observed transcript.
      // Coalesce writes outside delivery so WebKit never enters a resize loop.
      if (chatResizeFrame || context.stopped) return;
      chatResizeFrame = requestAnimationFrame(() => {
        chatResizeFrame = 0;
        if (chatSnapSessionId === view && view) anchorLatestMessage($('messages'));
        else restoreChatPosition();
        chatJumps?.refresh();
        renderTurnJump();
      });
    });
    context.life.signal.addEventListener('abort', () => { chatResizeObserver.disconnect(); window.cancelAnimationFrame(chatResizeFrame); }, { once: true });
  }
  $('messages').addEventListener('click', (ev) => {
    const replyAction = ev.target.closest('button.msg-delivery-action');
    if (replyAction) {
      const row = replyDeliveries.get(replyAction.closest('[data-reply-id]')?.dataset.replyId);
      if (!replyAction.disabled && row?.sessionId === view) {
        const act = replyAction.dataset.replyAction === 'repair' ? repairFailedReply
          : replyAction.dataset.replyAction === 'retry' ? retryFailedReply : checkFailedReply;
        act(row).catch(console.warn);
      }
      return;
    }
    const copyBtn = ev.target.closest('.msg-copy');
    const resendBtn = ev.target.closest('.msg-resend');
    if (copyBtn || resendBtn) {
      ev.preventDefault();
      if ((copyBtn || resendBtn).disabled) return;
      const wrap = ev.target.closest('.msg-user');
      const id = wrap && wrap.dataset.msgId;
      if (!id) return;
      if (copyBtn) copyUserMessage(id, copyBtn);
      else if (!sendingInView() && (!resendBusyId || resendBusyId === id)) resendUserMessage(id);
      return;
    }
    const img = ev.target.closest('img.md-image');
    if (!img || !img.getAttribute('src')) return;
    ev.preventDefault();
    openImageLightbox(img.getAttribute('src'), img.getAttribute('alt') || '');
  });
  $('image-lightbox').addEventListener('click', onLightboxClick);
  $('image-lightbox').addEventListener('touchstart', onLightboxTouchStart, { passive: true });
  $('image-lightbox').addEventListener('touchmove', onLightboxTouchMove, { passive: false });
  $('image-lightbox').addEventListener('touchend', onLightboxTouchEnd);
  $('image-lightbox').addEventListener('touchcancel', () => { lbTouch = null; });
  $('image-lightbox').addEventListener('wheel', onLightboxWheel, { passive: false });
  $('image-lightbox').addEventListener('cancel', (ev) => {
    ev.preventDefault();
    requestCloseLightbox();
  });
  document.addEventListener('click', (ev) => {
    if (!quotaOpen) return;
    const bar = $('quota-bar');
    if (ev.composedPath().includes(bar) ||
        ev.target.closest?.('.linger-reset-dialog, .linger-client-accounts, #bridge-repair-dialog[data-purpose="quota"]')) return;
    quotaOpen = false;
    renderQuota();
  });
  $('quota-bar').addEventListener('keydown', (ev) => {
    if (ev.key !== 'Escape' || !['chatgpt','antigravity','grok','cursor'].includes(clientEngine) || !quotaOpen) return;
    ev.preventDefault();
    quotaOpen = false;
    renderQuota();
  });
  $('back-btn').addEventListener('click', backToList);

  const cmdSheet = $('cmd-sheet');
  const cmdReplyHost = cmdSheet.parentElement;
  let cmdTrigger = null;
  let cmdList = [];
  let cmdPending = false;
  let cmdImport = false;
  let cmdConflict = false;
  let cmdUpdatedAt = 0;
  let cmdRev = null;
  let cmdEditing = null;
  let cmdConfirmId = '';
  let cmdLoading = false;
  let cmdLoadQueued = false;
  let cmdLoaded = false;
  let cmdLoadError = false;

  function noteQuickCommandsRev(next) {
    if (!next || typeof next.quickCommandsRev !== 'number') return;
    if (next.quickCommandsRev === cmdRev) return;
    cmdRev = next.quickCommandsRev;
    if (cmdTrigger) loadQuickCommands();
  }

  function cmdActButton(act, label) {
    const button = document.createElement('button');
    button.type = 'button';
    button.dataset.act = act;
    button.textContent = label;
    return button;
  }

  function renderQuickCommands() {
    const body = $('cmd-body');
    const editor = $('cmd-editor');
    const add = $('cmd-add');
    if (!body || !editor) return;
    const inCompose = !!cmdTrigger?.dataset.composeCommand;
    cmdSheet.classList.toggle('is-editing', !!cmdEditing);
    cmdSheet.classList.toggle('is-selecting', inCompose);
    $('cmd-hint').textContent = inCompose ? '选择指令填入第一句。' : '点文字就发送，填入只放进输入框。';
    editor.hidden = !cmdEditing;
    if (add) add.hidden = inCompose || cmdPending || !!cmdEditing || !cmdLoaded || cmdLoadError;
    syncQuickCommandSave();
    $('cmd-read-status').hidden = !cmdLoadError;
    $('cmd-read-note').textContent = !cmdLoaded ? '快捷指令读取失败，请重新读取。'
      : inCompose ? '刷新失败，仍可使用上次读取的指令。' : '快捷指令刷新失败，保留上次内容。重新读取后可编辑。';
    const editorLabel = $('cmd-editor-label');
    if (editorLabel && cmdEditing) editorLabel.textContent = cmdEditing.id ? '编辑指令' : '新增指令';
    if (cmdEditing) {
      const area = $('cmd-text');
      if (area && document.activeElement !== area) area.value = cmdEditing.text || '';
    }
    body.replaceChildren();
    if (cmdLoadError) {
      if (!cmdLoaded) return;
    }
    if (cmdPending || (cmdLoading && !cmdLoaded)) {
      const pending = document.createElement('p');
      pending.className = 'cmd-pending';
      pending.textContent = '正在读取';
      body.appendChild(pending);
      return;
    }
    if (!cmdLoaded) return;
    if (!cmdList.length && !cmdLoadError) {
      const wrap = document.createElement('div');
      wrap.className = 'cmd-empty-wrap';
      const empty = document.createElement('p');
      empty.className = 'cmd-empty';
      empty.textContent = '还没有快捷指令';
      const note = document.createElement('p');
      note.className = 'cmd-empty-note';
      note.textContent = inCompose ? '可以在会话的快捷指令面板中添加。' : cmdImport
        ? '电脑上正在问要不要导入原来的指令。也可以在这里直接新增。'
        : '写一条常发的话。之后点文字就发出去。';
      wrap.append(empty, note);
      body.appendChild(wrap);
    }
    cmdList.forEach((item, index) => {
      const row = document.createElement('div');
      row.className = 'cmd-row';
      row.dataset.id = item.id;
      if (inCompose) {
        const fill = cmdActButton('fill-first', item.text);
        fill.className = 'cmd-send';
        row.appendChild(fill);
        body.appendChild(row);
        return;
      }
      const confirming = cmdConfirmId === item.id;
      if (confirming) row.classList.add('is-confirm');
      const send = document.createElement(confirming ? 'p' : 'button');
      if (!confirming) {
        send.type = 'button';
        send.dataset.act = 'send';
        send.disabled = sendBlockedInView();
      }
      send.className = 'cmd-send';
      send.textContent = item.text;
      const ops = document.createElement('div');
      ops.className = 'cmd-ops';
      if (confirming) {
        const copy = document.createElement('span');
        copy.className = 'cmd-confirm-copy';
        copy.textContent = '删除这条指令？';
        ops.append(copy, cmdActButton('cancel-del', '取消'), cmdActButton('confirm-del', '确认删除'));
      } else {
        const main = document.createElement('div');
        main.className = 'cmd-ops-main';
        main.append(cmdActButton('fill', '填入'), cmdActButton('edit', '编辑'));
        const move = document.createElement('div');
        move.className = 'cmd-ops-move';
        const up = cmdActButton('up', '上移');
        const down = cmdActButton('down', '下移');
        up.disabled = index === 0;
        down.disabled = index === cmdList.length - 1;
        move.append(up, down, cmdActButton('del', '删除'));
        ops.append(main, move);
      }
      row.append(send, ops);
      if (cmdLoadError) ops.querySelectorAll('[data-act="edit"], [data-act="up"], [data-act="down"], [data-act="del"], [data-act="confirm-del"]').forEach(button => { button.disabled = true; });
      body.appendChild(row);
    });
    if (cmdConflict && !inCompose) {
      const note = document.createElement('p');
      note.className = 'cmd-empty-note';
      note.textContent = '请先在电脑上选定一份。这边先别改。';
      body.prepend(note);
    }
  }

  async function loadQuickCommands() {
    if (cmdLoading) {
      cmdLoadQueued = true;
      return;
    }
    cmdLoading = true;
    cmdLoadError = false;
    if (cmdTrigger) renderQuickCommands();
    try {
      const res = await fetch(withAuth('/api/quick-commands'), { cache: 'no-store' });
      if (!res.ok) throw new Error('quick commands unavailable');
      const data = await res.json();
      if (data.ok === false) throw new Error('quick commands unavailable');
      cmdLoaded = true;
      cmdPending = !!data.pending;
      cmdImport = !!data.importOffer;
      cmdConflict = !!data.conflict;
      cmdUpdatedAt = Number(data.updatedAt) || 0;
      cmdList = Array.isArray(data.commands) ? data.commands : [];
      if (cmdPending) cmdEditing = null;
    } catch (e) {
      cmdLoadError = true;
    } finally {
      cmdLoading = false;
      if (cmdTrigger) renderQuickCommands();
      if (cmdLoadQueued) {
        cmdLoadQueued = false;
        loadQuickCommands();
      }
    }
  }

  function openCmdSheet(trigger) {
    const inCompose = !!trigger.dataset.composeCommand;
    if (inCompose && composeBusy) return;
    if (cmdTrigger === trigger) {
      closeCmdSheet();
      return;
    }
    closeCmdSheet();
    const host = inCompose ? $('compose-footer') : cmdReplyHost;
    if (cmdSheet.parentElement !== host) host.prepend(cmdSheet);
    cmdTrigger = trigger;
    trigger.setAttribute('aria-expanded', 'true');
    if (inCompose) {
      closeComposePickSelects();
      trigger.focus({ preventScroll: true });
    } else closeSessionModelSheet();
    renderQuickCommands();
    lingerMobileSetPanel(cmdSheet, true);
    if (inCompose) $('cmd-close').focus({ preventScroll: true });
    placeComposerPopover(cmdSheet);
    loadQuickCommands();
  }

  function closeCmdSheet() {
    if (!cmdTrigger) return;
    const trigger = cmdTrigger;
    const restoreFocus = trigger.dataset.composeCommand && cmdSheet.contains(document.activeElement);
    cmdTrigger = null;
    trigger.setAttribute('aria-expanded', 'false');
    cmdEditing = null;
    cmdConfirmId = '';
    lingerMobileSetPanel(cmdSheet, false);
    if (restoreFocus) trigger.focus({ preventScroll: true });
  }

  function beginCmdEdit(item) {
    cmdEditing = { id: item ? item.id : '', text: item ? item.text : '' };
    cmdConfirmId = '';
    renderQuickCommands();
    const area = $('cmd-text');
    if (!area) return;
    area.value = cmdEditing.text;
    area.focus();
  }

  function fillQuickCommand(text) {
    const input = $('input');
    if (!input) return;
    input.value = input.value ? input.value + '\n' + text : text;
    input.focus();
    fitComposerInput(input);
  }

  async function postQuickCommands(next) {
    if (!cmdLoaded || cmdLoadError) return;
    let res;
    try {
      res = await fetch(withAuth('/api/quick-commands'), {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ baseUpdatedAt: cmdUpdatedAt, commands: next }),
      });
    } catch (e) {
      showToast('没保存上');
      return;
    }
    let data = {};
    try { data = await res.json(); } catch (e) {}
    if (res.status === 409 && data.pending) {
      showToast('稍后再改');
      return;
    }
    if (res.status === 409) {
      cmdPending = false;
      cmdImport = !!data.importOffer;
      cmdConflict = !!data.conflict;
      cmdEditing = null;
      cmdConfirmId = '';
      cmdUpdatedAt = Number(data.updatedAt) || 0;
      cmdList = Array.isArray(data.commands) ? data.commands : [];
      showToast('指令已更新，请再改');
      renderQuickCommands();
      return;
    }
    if (!res.ok || data.ok === false) {
      showToast(data.error || '没保存上');
      return;
    }
    cmdPending = !!data.pending;
    cmdImport = !!data.importOffer;
    cmdConflict = !!data.conflict;
    cmdUpdatedAt = Number(data.updatedAt) || cmdUpdatedAt;
    cmdList = Array.isArray(data.commands) ? data.commands : next;
    cmdEditing = null;
    cmdConfirmId = '';
    renderQuickCommands();
  }

  function moveQuickCommand(id, dir) {
    const list = cmdList.slice();
    const index = list.findIndex((item) => item.id === id);
    const target = index + dir;
    if (index < 0 || target < 0 || target >= list.length) return;
    const swap = list[index];
    list[index] = list[target];
    list[target] = swap;
    postQuickCommands(list);
  }

  document.querySelectorAll('#cmd-btn, [data-compose-command]').forEach(trigger => {
    trigger.addEventListener('click', (ev) => {
      ev.stopPropagation();
      openCmdSheet(trigger);
    });
  });
  document.addEventListener('click', (ev) => {
    // 编辑/删除会同步重画列表，判断点击来源要用原始事件路径。
    if (cmdTrigger && !ev.composedPath().includes(cmdSheet)) closeCmdSheet();
    if (sessionModelOpen) {
      const sheet = $('session-model-sheet');
      // Saving redraws the buttons before this bubbles; the original path still contains the sheet.
      if (ev.target.closest?.('button:disabled, .linger-notice')) return;
      if (!sheet || !ev.composedPath().includes(sheet)) closeSessionModelSheet();
    }
  });
  $('cmd-add').addEventListener('click', () => beginCmdEdit(null));
  $('cmd-close').addEventListener('click', closeCmdSheet);
  $('cmd-retry').addEventListener('click', loadQuickCommands);
  $('cmd-editor').addEventListener('submit', (ev) => ev.preventDefault());
  function syncQuickCommandSave() {
    $('cmd-save').disabled = !cmdLoaded || cmdLoadError || cmdLoading || !cmdEditing?.text.trim();
  }
  $('cmd-text').addEventListener('input', () => {
    if (cmdEditing) cmdEditing.text = $('cmd-text').value;
    syncQuickCommandSave();
  });
  $('cmd-cancel').addEventListener('click', () => {
    cmdEditing = null;
    renderQuickCommands();
  });
  $('cmd-save').addEventListener('click', () => {
    const text = ($('cmd-text').value || '').trim();
    if (!text) return;
    if (Array.from(text).length > 2000) {
      showToast('指令太长');
      return;
    }
    let next;
    if (!cmdEditing || !cmdEditing.id) {
      if (cmdList.length >= 40) {
        showToast('指令太多');
        return;
      }
      next = [{ id: 'c_' + Date.now().toString(36), text }].concat(cmdList);
    } else {
      next = cmdList.map((item) => (item.id === cmdEditing.id ? { id: item.id, text } : item));
    }
    postQuickCommands(next);
  });
  $('cmd-body').addEventListener('click', (ev) => {
    const button = ev.target.closest('[data-act]');
    if (!button) return;
    const act = button.dataset.act;
    if (act === 'add') {
      beginCmdEdit(null);
      return;
    }
    const row = button.closest('.cmd-row');
    const id = row ? row.dataset.id : '';
    const item = cmdList.find((cmd) => cmd.id === id);
    if (!item) return;
    if (act === 'fill-first') {
      const input = cmdTrigger?.dataset.composeCommand && $(cmdTrigger.dataset.composeCommand);
      if (!input || composeBusy) return;
      closeCmdSheet();
      if (input.value && !input.value.endsWith('\n')) input.value += '\n';
      input.value += item.text;
      input.focus();
      input.setSelectionRange(input.value.length, input.value.length);
      input.dispatchEvent(new Event('input', { bubbles: true }));
      return;
    }
    if (act === 'send') {
      if (sendBlockedInView()) return;
      closeCmdSheet();
      sendText(item.text, { clearInput: true });
      return;
    }
    if (act === 'fill') {
      fillQuickCommand(item.text);
      return;
    }
    if (act === 'edit') {
      beginCmdEdit(item);
      return;
    }
    if (act === 'up') moveQuickCommand(id, -1);
    else if (act === 'down') moveQuickCommand(id, 1);
    else if (act === 'del') {
      cmdConfirmId = id;
      cmdEditing = null;
      renderQuickCommands();
    } else if (act === 'cancel-del') {
      cmdConfirmId = '';
      renderQuickCommands();
    } else if (act === 'confirm-del') {
      postQuickCommands(cmdList.filter((cmd) => cmd.id !== id));
    }
  });

  $('send-btn').addEventListener('click', sendReply);
  $('turn-notice').addEventListener('click', () => {
    const ids = turnNoticeIds;
    hideTurnNotice();
    if (ids.length === 1) {
      pendingOpen = ids[0];
      openPendingSession();
    } else {
      revealTurnSessions(ids);
      if (ids.length > 1 && view) backToList();
    }
  });
  $('busy-btn').addEventListener('click', openBusySheet);
  $('busy-close').addEventListener('click', closeBusySheet);
  $('busy-off').addEventListener('click', () => {
    const stop = async sessionId => {
      const res = await postBusy({ sessionId, enabled: false });
      if (res?.ok && sessionId === view) showSuccess('这场自动回复已关闭');
      return res;
    };
    if (context.chatAutomation?.stopReply) void context.chatAutomation.stopReply(stop);
    else if (view) void stop(view);
  });
  $('busy-sheet').addEventListener('click', (ev) => {
    const step = ev.target.closest('[data-step]');
    if (step) {
      const input = $('busy-delay');
      const now = input ? Number(input.value) : busyDelaySeconds();
      saveBusyDelay((Number.isFinite(now) ? now : 2) + Number(step.getAttribute('data-step')));
      return;
    }
    const unlimited = ev.target.closest('[data-unlimited]');
    if (unlimited) {
      saveBusyMax(0);
      return;
    }
    const count = ev.target.closest('[data-count]');
    if (count) {
      const now = busyMaxDraft();
      saveBusyMax(now + Number(count.getAttribute('data-count')));
      return;
    }
    const choice = ev.target.closest('[data-minutes]');
    if (!choice) return;
    chooseBusy(choice.getAttribute('data-minutes'));
  });
  $('busy-delay').addEventListener('change', () => {
    saveBusyDelay($('busy-delay').value);
  });
  $('busy-max').addEventListener('change', () => {
    saveBusyMax($('busy-max').value);
  });
  $('busy-note').addEventListener('change', () => {
    if (!view) return;
    postBusy({ note: $('busy-note').value || '' });
  });
  $('busy-arm-skip').addEventListener('click', () => { skipBusyArm(); });
  const alertEvents = { signal: context.life.signal };
  alertControl('alerts-enable').addEventListener('click', enableAlerts, alertEvents);
  alertControl('alerts-test').addEventListener('click', testAlerts, alertEvents);
  alertControl('alerts-disable').addEventListener('click', disableAlerts, alertEvents);
  alertControl('alerts-sound').addEventListener('change', toggleSound, alertEvents);
  alertControl('alerts-dnd').addEventListener('change', toggleDnd, alertEvents);
  const profileLabel = document.createElement('label');
  profileLabel.textContent = '前台提示音';
  const profileSelect = document.createElement('select');
  profileSelect.setAttribute('aria-label', '前台提示音音色');
  for (const [id, [label]] of Object.entries(lingerMobileChimeOptions)) {
    profileSelect.add(new Option(label, id, false, id === chimeProfile));
  }
  profileSelect.addEventListener('change', () => {
    if (!alertsAreCurrent() || context.frozen || !Object.hasOwn(lingerMobileChimeOptions, profileSelect.value)) return;
    chimeProfile = profileSelect.value;
    localStorage.setItem(CHIME_PROFILE_KEY, chimeProfile);
    // The choice is silent. Preview is the explicit playback gesture.
  }, alertEvents);
  profileLabel.append(profileSelect);
  const previewTone = document.createElement('button');
  previewTone.type = 'button';
  previewTone.className = 'send-btn secondary';
  previewTone.dataset.replySoundPreview = '';
  previewTone.textContent = '试听';
  previewTone.addEventListener('click', () => {
    if (!alertsAreCurrent() || context.frozen) return;
    cancelChimeUnlock();
    const audio = ensureChime();
    audio.muted = false;
    try { audio.currentTime = 0; } catch {}
    audio.play().catch(() => showToast('浏览器没放出声音，再点一次试试'));
  }, alertEvents);
  const profileRow = document.createElement('div');
  profileRow.className = 'alerts-actions alerts-sound-profile';
  profileRow.append(profileLabel, previewTone);
  alertControl('alerts-sound').closest('label').after(profileRow);
  context.life.signal.addEventListener('abort', () => {
    profileRow.remove();
    cancelChimeUnlock();
    chime?.pause();
    if (chimeUrl) URL.revokeObjectURL(chimeUrl);
  }, { once: true });
  context.renderAlerts = renderAlerts;
  alertsView.querySelector('[data-alerts-unavailable]').hidden = true;
  alertsView.querySelector('.alerts-body').hidden = false;
  document.addEventListener('visibilitychange', () => {
    // 回前台先把连接拉起来（iOS 后台会冻结定时器，退避重连等不到），再报可见性。
    // 回到前台时恢复执行标题的 loading，不重建过程内容。
    context.syncDiagnostics?.event(document.hidden ? 'hidden' : 'visible');
    if (!document.hidden) {
      reconnectNow();
      if (sessionModelNeedsRecheck()) refreshSessionModel(false, true);
      turnStatusNeedsKick = true;
      paintTurnLiveStatus();
    } else stopSessionModelRecheck();
    reportVisibility();
  });
  window.addEventListener('pagehide', () => {decisionNeedsRefresh=true;reportVisibility(true);});
  window.addEventListener('pageshow', event => {context.syncDiagnostics?.event('pageshow');if(event.persisted) reconnectNow();});
  window.addEventListener('online', reconnectNow);
  unlockChimeOnFirstGesture();
  renderAlerts();
  if (window.lingerPush) {
    window.lingerPush
      .init({
        api,
        onChange: renderAlerts,
        // 订阅体随带免打扰位：桌面那份推送门跟手机走。
        isMuted: () => dndEnabled,
      })
      .catch((e) => console.warn('[push] init failed', e));
  }
  renderBadge();
  $('search').addEventListener('input', (ev) => {
    searchQuery = ev.target.value;
    renderList();
  });
  // SSE can reorder the list beneath a finger. Preserve the pressed control
  // until the browser has dispatched its click, then apply the deferred frame.
  function finishListButtonPress(delay) {
    const press = listButtonPress;
    if (!press) return;
    clearTimeout(press.timer);
    press.timer = setTimeout(() => {
      if (listButtonPress !== press) return;
      listButtonPress = null;
      flushRowSwipeRender();
    }, delay);
  }
  function startListButtonPress(ev, input, pointerId) {
    const button = ev.target.closest('.group-add,.sl-run');
    if (!button || button.disabled || listButtonPress) return;
    listButtonPress = { input, pointerId, timer: null };
  }
  let statusSwipeSuppressClick = false;
  const statusSwipeScreen = $('list-screen');
  statusSwipeScreen.addEventListener('touchstart', ev => {
    if (ev.touches.length !== 1) { finishStatusSwipe(true); return; }
    startStatusSwipe(ev, ev.touches[0], 'touch');
  }, { passive: true, capture: true });
  statusSwipeScreen.addEventListener('touchmove', ev => {
    if (statusSwipe?.input !== 'touch') return;
    if (ev.touches.length !== 1) { finishStatusSwipe(true); return; }
    const point = [...ev.touches].find(point => point.identifier === statusSwipe.id);
    if (point) moveStatusSwipe(ev, point);
  }, { passive: false, capture: true });
  statusSwipeScreen.addEventListener('pointerdown', ev => {
    if (ev.pointerType !== 'touch' && ev.button === 0 && ev.isPrimary) startStatusSwipe(ev, ev, 'pointer');
  }, true);
  document.addEventListener('pointermove', ev => {
    if (statusSwipe?.input === 'pointer' && ev.pointerId === statusSwipe.id) moveStatusSwipe(ev, ev);
  }, true);
  for (const type of ['pointerup', 'pointercancel', 'touchend', 'touchcancel']) {
    document.addEventListener(type, ev => {
      const s = statusSwipe;
      if (!s || (s.input === 'touch' ? !type.startsWith('touch')
        || ![...ev.changedTouches].some(point => point.identifier === s.id)
        : !type.startsWith('pointer') || ev.pointerId !== s.id)) return;
      if (s.locked) {
        if (ev.cancelable) ev.preventDefault();
        ev.stopPropagation();
        statusSwipeSuppressClick = true;
        setTimeout(() => { statusSwipeSuppressClick = false; }, 0);
      }
      finishStatusSwipe(type.endsWith('cancel'));
    }, { capture: true, passive: false });
  }
  statusSwipeScreen.addEventListener('click', ev => {
    if (!statusSwipeSuppressClick) return;
    ev.preventDefault(); ev.stopPropagation();
  }, true);
  window.addEventListener('blur', () => { finishStatusSwipe(true); clearStatusListMotion(); });
  window.addEventListener('resize', () => { finishStatusSwipe(true); clearStatusListMotion(); });
  matchMedia('(prefers-reduced-motion: reduce)').addEventListener('change', () => {
    finishStatusSwipe(true); clearStatusListMotion();
  });
  document.addEventListener('visibilitychange', () => {
    if (document.hidden) { finishStatusSwipe(true); clearStatusListMotion(); }
  });
  $('session-list').addEventListener('touchstart', (ev) => {
    window.lingerInteractions?.mobileGroupCancelReveal?.($('session-list'));
    if (ev.touches.length === 1) startListButtonPress(ev, 'touch', ev.touches[0].identifier);
  }, { passive: true, capture: true });
  $('session-list').addEventListener('pointerdown', (ev) => {
    window.lingerInteractions?.mobileGroupCancelReveal?.($('session-list'));
    if (ev.pointerType !== 'touch' && ev.button === 0 && ev.isPrimary) startListButtonPress(ev, 'pointer', ev.pointerId);
  }, true);
  $('session-list').addEventListener('wheel', () => window.lingerInteractions?.mobileGroupCancelReveal?.($('session-list')), { passive: true });
  for (const type of ['pointerup', 'pointercancel', 'touchend', 'touchcancel']) {
    document.addEventListener(type, (ev) => {
      const press = listButtonPress;
      if (!press) return;
      if (press.input === 'touch') {
        if (!type.startsWith('touch') || ![...ev.changedTouches].some(t => t.identifier === press.pointerId)) return;
      } else if (!type.startsWith('pointer') || ev.pointerId !== press.pointerId) return;
      // 没有 click 的滚动/长按也要解锁；兼容仍延迟合成 click 的手机浏览器。
      finishListButtonPress(type.endsWith('cancel') ? 0 : 400);
    }, { passive: true });
  }
  document.addEventListener('click', () => finishListButtonPress(0), true);
  window.addEventListener('blur', () => finishListButtonPress(0));
  document.addEventListener('visibilitychange', () => {
    if (document.hidden) finishListButtonPress(0);
  });
  // 左滑删除：某行开着时点列表里任何地方（条目 / 组头）都只是收起，不进会话、不折叠；
  // 拖完松手紧跟的那一下 click 也不算点击。捕获阶段拦，条目 / 组头自己的 click 就不会跑。
  $('session-list').addEventListener('click', (ev) => {
    if (rowSwipeSuppressClick) {
      rowSwipeSuppressClick = false;
      ev.stopPropagation();
      ev.preventDefault();
      return;
    }
    if (rowSwipeOpenId && !ev.target.closest('.swipe-delete, .swipe-stop, .group-del')) {
      setRowSwipeOpen(null);
      ev.stopPropagation();
      ev.preventDefault();
    }
  }, true);
  $('session-list').addEventListener('scroll', () => {
    if (rowSwipeOpenId && !rowSwipeDrag) setRowSwipeOpen(null);
  }, { passive: true });
  const listTools = $('list-tools');
  listTools.addEventListener('toggle', () => {
    if (!listTools.open) {
      cancelStopAllHold?.();
      resetStopAllButton();
    }
  });
  $('select-btn').addEventListener('click', () => {
    if (listTools) listTools.open = false;
    enterSelectMode();
  });
  $('groups-toggle').addEventListener('click', () => {
    listTools.open = false;
    toggleAllGroups();
    $('list-tools-trigger').focus({ preventScroll: true });
  });
  document.addEventListener('pointerdown', (ev) => {
    if (listTools && listTools.open && !listTools.contains(ev.target)) listTools.open = false;
  });
  document.addEventListener('keydown', (ev) => {
    if (ev.key === 'Escape' && listTools && listTools.open) {
      listTools.open = false;
      $('list-tools-trigger').focus();
      ev.preventDefault();
    }
  });
  $('select-cancel').addEventListener('click', exitSelectMode);
  $('select-all').addEventListener('click', toggleSelectAll);
  $('select-delete').addEventListener('click', onBatchDeleteTap);
  $('select-stop').addEventListener('click', onSelectStopTap);
  cancelStopAllHold = window.lingerInteractions?.hold($('stop-all-btn'), {
    snapshot: () => stopBatchRequest(allBusyIds()),
    confirm: request => {
      $('stop-all-btn').classList.add('confirm');
      onStopAllTap(request);
    },
  });
  $('stop-all-btn').addEventListener('click', onStopAllTap);
  $('empty-clear').addEventListener('click', () => {
    $('search').value = ''; searchQuery = ''; renderList(); $('search').focus();
  });
  $('empty-all').addEventListener('click', () => setStatusFilter('all'));
  turnStopButton.addEventListener('click', onStopTap);
  $('wait-stop-btn').addEventListener('click', onStopTap);
  $('followup-edit').addEventListener('click', () => {
    followupFillMode = !followupFillMode;
    paintFollowupAction();
  });
  $('compose-btn').addEventListener('click', event => {
    window.lingerCreateModes.open(() => launchCompose($('compose-btn'), '', () => {}), { focusFirst: event.detail === 0 });
  });
  $('compose-close').addEventListener('click', closeComposeSheet);
  const composeClientsTrigger = $('compose-clients-trigger');
  if (composeClientsTrigger) {
    composeClientsTrigger.addEventListener('click', () => {
      composeClientsOpen = !composeClientsOpen;
      if (composeClientsOpen) composeGrokWorkspaceOpen = false;
      syncComposePickSelects();
    });
  }
  const composeGrokWorkspaceTrigger = $('compose-grok-workspace-trigger');
  if (composeGrokWorkspaceTrigger) {
    composeGrokWorkspaceTrigger.addEventListener('click', () => {
      composeGrokWorkspaceOpen = !composeGrokWorkspaceOpen;
      if (composeGrokWorkspaceOpen) composeClientsOpen = false;
      syncComposePickSelects();
    });
  }
  document.addEventListener('pointerdown', (ev) => {
    if (!composeClientsOpen && !composeGrokWorkspaceOpen) return;
    const target = ev.target;
    if (composeClientsOpen) {
      const field = $('compose-clients-field');
      const menu = $('compose-clients');
      if (!(field && field.contains(target)) && !(menu && menu.contains(target))) composeClientsOpen = false;
    }
    if (composeGrokWorkspaceOpen) {
      const field = $('compose-grok-workspace-field');
      const menu = $('compose-grok-workspaces');
      if (!(field && field.contains(target)) && !(menu && menu.contains(target))) composeGrokWorkspaceOpen = false;
    }
    syncComposePickSelects();
  });
  const composeBody = document.querySelector('#compose-sheet .compose-body');
  if (composeBody) {
    composeBody.addEventListener('scroll', () => {
      if (composeClientsOpen) placePickSelectMenu($('compose-clients-trigger'), $('compose-clients'));
      if (composeGrokWorkspaceOpen) placePickSelectMenu($('compose-grok-workspace-trigger'), $('compose-grok-workspaces'));
    }, { passive: true });
  }
  $('compose-send').addEventListener('click', submitCompose);
  $('compose-text').addEventListener('input', composeUpdateSendState);
  $('compose-text').addEventListener('paste', composePasteImages);
  const composeBotText = $('compose-bot-text');
  if (composeBotText) {
    composeBotText.addEventListener('input', composeUpdateSendState);
    composeBotText.addEventListener('paste', composePasteImages);
  }
  const composeGrokText = $('compose-grok-text');
  if (composeGrokText) {
    composeGrokText.addEventListener('input', composeUpdateSendState);
    composeGrokText.addEventListener('paste', composePasteImages);
  }
  function bindComposeAttach(buttonId) {
    const btn = $(buttonId);
    if (!btn) return;
    btn.addEventListener('click', () => {
      const picker = $('compose-attach-input');
      if (picker) picker.click();
    });
  }
  bindComposeAttach('compose-attach-btn');
  bindComposeAttach('compose-grok-attach-btn');
  bindComposeAttach('compose-bot-attach-btn');
  const composeAttachInput = $('compose-attach-input');
  if (composeAttachInput) {
    composeAttachInput.addEventListener('change', () => {
      const files = composeAttachInput.files ? Array.from(composeAttachInput.files) : [];
      composeAttachInput.value = '';
      addComposeImageFiles(files);
    });
  }
  const composeGrokModeRow = $('compose-grok-mode-row');
  if (composeGrokModeRow) {
    composeGrokModeRow.addEventListener('click', (ev) => {
      if (ev.target.closest('#compose-grok-mode-collapse')) {
        setComposeGrokModeOpen(false);
        return;
      }
      const btn = ev.target.closest('[data-mode]');
      if (!btn) return;
      composeGrokMode = btn.getAttribute('data-mode') || 'bypassPermissions';
      renderComposeGrokModeRow();
    });
  }
  const composeGrokModePeek = $('compose-grok-mode-peek');
  if (composeGrokModePeek) {
    composeGrokModePeek.addEventListener('click', () => setComposeGrokModeOpen(true));
  }
  const composeGrokModelPeek = $('compose-grok-model-peek');
  if (composeGrokModelPeek) {
    composeGrokModelPeek.addEventListener('click', openComposeGrokModelSheet);
  }
  const engineWrap = document.querySelector('.engine-filter-wrap');
  $('turn-badge').addEventListener('click', toggleUnreadPanel);
  $('unread-close').addEventListener('click', () => closeUnreadPanel(true));
  $('unread-list').addEventListener('click', ev => {
    const row = ev.target.closest('[data-unread-session]');
    const session = row && listedUnreadSessions().find(item => item.id === row.dataset.unreadSession);
    if (!session) return;
    closeUnreadPanel();
    const engine = lingerMobileEngineOptions().find(opt => lingerMobileSessionMatchesEngine(session, opt.value));
    if (engine) setClientEngine(engine.value);
    openSession(session.id, session.title);
  });
  document.addEventListener('keydown', ev => {
    if (ev.key === 'Escape' && !$('unread-panel').hidden) {
      ev.preventDefault();
      closeUnreadPanel(true);
    }
  });
  document.addEventListener('pointerdown', ev => {
    if (!$('unread-panel').hidden && !ev.target.closest('.unread-wrap')) closeUnreadPanel();
  });
  document.addEventListener('focusin', ev => {
    if (!$('unread-panel').hidden && !ev.target.closest('.unread-wrap')) closeUnreadPanel();
  });
  const repositionUnreadPanel = () => {
    if (!$('unread-panel').hidden) renderUnreadPanel();
  };
  window.addEventListener('resize', repositionUnreadPanel);
  if (window.visualViewport) {
    window.visualViewport.addEventListener('resize', repositionUnreadPanel);
    window.visualViewport.addEventListener('scroll', repositionUnreadPanel);
  }
  if (engineWrap) {
    engineWrap.addEventListener('click', (ev) => {
      if (ev.target && ev.target.closest && ev.target.closest('#engine-more-close')) {
        engineMoreOpen = false;
        renderEngineFilter();
        $('engine-more').focus();
        return;
      }
      if (ev.target && ev.target.closest && ev.target.closest('#engine-more')) {
        engineMoreOpen = !engineMoreOpen;
        renderEngineFilter();
        return;
      }
      const btn = ev.target && ev.target.closest && ev.target.closest('[data-engine]');
      if (!btn || btn.disabled) return;
      const nextEngine = lingerMobileNormalizeEngine(btn.dataset.engine);
      const target = frame?.sessions?.find(session => session.id === btn.dataset.destination
        && lingerMobileSessionMatchesEngine(session, nextEngine));
      if (target && !selecting) {
        setClientEngine(nextEngine);
        openSession(target.id, target.title, null, { fromClientPicker: true });
        return;
      }
      setClientEngine(nextEngine);
      $('engine-more').focus({ preventScroll: true });
    });
    engineWrap.addEventListener('keydown', (ev) => {
      if (ev.key === 'Escape' && engineMoreOpen) {
        ev.preventDefault();
        engineMoreOpen = false;
        renderEngineFilter();
        $('engine-more').focus();
      }
    });
    const repositionEngineMenu = () => { if (engineMoreOpen) renderEngineFilter(); };
    window.addEventListener('resize', repositionEngineMenu);
    if (window.visualViewport) {
      window.visualViewport.addEventListener('resize', repositionEngineMenu);
      window.visualViewport.addEventListener('scroll', repositionEngineMenu);
    }
  }
  document.addEventListener('pointerdown', (ev) => {
    if (!engineMoreOpen) return;
    if (engineWrap && ev.target instanceof Node && engineWrap.contains(ev.target)) return;
    engineMoreOpen = false;
    renderEngineFilter();
  });
  $('compose-model-trigger').addEventListener('click', openComposeModelSheet);
  $('compose-model-close').addEventListener('click', closeComposeModelSheet);
  $('compose-model-search').addEventListener('input', renderComposeModelList);
  $('compose-model-list').addEventListener('click', (ev) => {
    const item = ev.target.closest('.pick-item[data-model]');
    if (!item) return;
    pickComposeModel(item.getAttribute('data-model') || '');
  });
  $('mode-row').addEventListener('click', (ev) => {
    if (ev.target.closest('#mode-collapse')) {
      setModeRowOpen(false);
      return;
    }
    const btn = ev.target.closest('[data-mode]');
    if (btn) pickComposerMode(btn.getAttribute('data-mode'));
  });
  $('mode-peek').addEventListener('click', () => setModeRowOpen(true));
  $('model-peek').addEventListener('click', (ev) => {
    ev.stopPropagation();
    if (sessionModelOpen) {
      closeSessionModelSheet();
      return;
    }
    if (!view) return;
    sessionModelOpen = true;
    closeCmdSheet();
    showChatPanel('session-model', () => closeSessionModelSheet(true));
    $('model-peek').setAttribute('aria-expanded', 'true');
    const sheet = $('session-model-sheet');
    lingerMobileSetPanel(sheet, true);
    $('session-model-body').replaceChildren();
    refreshSessionModel(true);
    $('session-model-close').focus({ preventScroll: true });
  });
  $('session-model-close').addEventListener('click', () => closeSessionModelSheet(true));
  document.addEventListener('keydown', ev => {
    if (ev.key !== 'Escape' || !sessionModelOpen || ev.defaultPrevented || ev.isComposing) return;
    ev.preventDefault();
    closeSessionModelSheet(true);
  });
  $('session-model-body').addEventListener('click', onSessionModelClick);
  $('compose-mode-row').addEventListener('click', (ev) => {
    const btn = ev.target.closest('[data-mode]');
    if (!btn) return;
    composeMode = lingerMobileNormalizeComposerMode(btn.getAttribute('data-mode'));
    renderComposeModeRow();
  });
  const input = $('input');
  input.addEventListener('input', () => {
    fitComposerInput(input);
    rememberComposerDraft(view);
    // 有等待就回，没有就排队：只要有字就能发。
    syncSendEnabled();
  });
  input.addEventListener('paste', (ev) => {
    const files = lingerMobileFilesFromClipboard(ev.clipboardData);
    if (!files.length) return;
    ev.preventDefault();
    const plain = ev.clipboardData && ev.clipboardData.getData
      ? ev.clipboardData.getData('text/plain')
      : '';
    if (plain) {
      insertTextareaPlain(input, plain);
      fitComposerInput(input);
      rememberComposerDraft(view);
      syncSendEnabled();
    }
    addImageFiles(files);
  });
  $('attach-btn').addEventListener('click', () => {
    const picker = $('attach-input');
    if (picker) picker.click();
  });
  $('attach-input').addEventListener('change', () => {
    const picker = $('attach-input');
    const files = picker && picker.files ? Array.from(picker.files) : [];
    if (picker) picker.value = '';
    addImageFiles(files);
  });

  context.syncDiagnostics = lingerMobileInitSyncDiagnostics(context, () => {
    const states = Object.values(frame?.waitSnapshot?.sessionRuntimeStatuses || {});
    return { snapshotAgeMs: lastStateSnapshotAt ? Date.now() - lastStateSnapshotAt : null,
      streamReadyState: es?.readyState ?? null, activeDetail: !!view,
      statusCounts: { replying: states.filter(s => s?.status === 'replying').length,
        waiting: states.filter(s => s?.status === 'waitingUser').length } };
  }, () => probeState(true), copyText, lingerMobileLinkedFirstReplyUntil);
  context.hooks = {
    replyReceipt: settleReplyNotice,
    unreadCount: () => frame ? listedUnreadSessions().length : null,
    syncUnread: () => {
      if (!frame) return;
      persistSeenTurns();
      renderBadge();
      renderList();
    },
    async drafts() {
      if (composeBusy && context.frozen) throw Error('新建会话正在核对结果，请稍后切换');
      if (imageJobs > 0) {
        if (!globalThis.confirm('图片正在处理。取消本批未完成加图并保存已有草稿？')) throw Error('图片处理中，暂未切换');
        imageBatchGeneration++;
      }
      if (view) rememberComposerDraft(view, false);
      const all = new Map(composerDrafts);
      for (const [field, engine] of [['compose-text', 'cursor'], ['compose-grok-text', ['cursor', 'grok-bot'].includes(clientEngine) ? 'grok' : clientEngine], ['compose-bot-text', 'grok-bot']]) {
        all.set('__compose__:' + engine, { text: $(field)?.value || '', images: engine === clientEngine ? composeImages : (all.get('__compose__:' + engine)?.images || []) });
      }
      return all;
    },
    restoreDraft(sessionId, text, images) {
      const session = frame?.sessions?.find(row => row.id === sessionId);
      if (!session) return false;
      if (view) rememberComposerDraft(view);
      composerDrafts.set(sessionId, { text, images }); context.scheduleSave();
      openSession(sessionId, session.title || ''); showComposerDraft(sessionId); return true;
    },
    async openSession(sessionId, notification = {}) {
      // Notification opens can focus an already-visible PWA without a
      // visibilitychange. Refresh here too, including newly-created sessions.
      const fresh = !frame?.sessions?.some(row => row.id === sessionId) && await probeState(true);
      if (context.stopped || context.frozen || document.hidden) return null;
      const session = frame?.sessions?.find(row => row.id === sessionId);
      if (!session) {
        if (!fresh || !frame) return null;
        showToast('原会话不存在');
        return false;
      }
      const opened = openSession(sessionId, session.title || '', null, { notification });
      if (opened) probeState(true);
      return opened;
    },
  };
  for (const [field, engine] of [['compose-text', 'cursor'], ['compose-grok-text', ['cursor', 'grok-bot'].includes(clientEngine) ? 'grok' : clientEngine], ['compose-bot-text', 'grok-bot']]) {
    const saved = context.initialDrafts.get('__compose__:' + engine);
    if (saved && $(field)) $(field).value = saved.text || '';
    $(field)?.addEventListener('input', () => context.scheduleSave());
    if (saved && engine === clientEngine) composeImages = saved.images || [];
  }
  try { await restoreReplyDeliveries(); }
  catch (error) { showToast('原投递记录暂时无法恢复：' + (error.message || error)); }
  setInterval(recheckUnknownReplies, 5000);
  window.addEventListener('online', recheckUnknownReplies);
  document.addEventListener('visibilitychange', recheckUnknownReplies);
  setConn(false);
  connect();
};
// Account migration cleans the entry URL before starting the active mobile context.
const lingerMobileLinkedFirstReplyUntil = new URLSearchParams(location.search).get('measureFirstReply') === '1'
  ? Date.now() + 10 * 60000 : 0;
lingerMobileWatchAppearance();
window.LingerMobileAccounts.boot(window.lingerStartMobile);
