/**
 * 离线烟测手改的渲染函数。
 *
 * 第一步把整个 chunk 按 ESM 解析一遍（直接 `node --check` 那个 `.js` 是假绿灯，
 * 理由见下面那一段）。但解析只看语法，看不出「参数顺序写反」「patchFlag 给错位置」
 * 这类错误——而它们在界面上的表现是「这一块渲染一次就再也不更新」，最难查。
 * 所以第二步把 Vue 的运行时助手换成记录型桩件，真调一遍那几个手改进去的函数，
 * 断言出来的树形状是对的。
 *
 * 跑法：`node tools/panel-smoke.cjs`
 *
 * 放在 `frontend/` 外面是有意的：那个目录整个就是 `frontendDist`，
 * 搁进去等于把开发脚本一起打进安装包。
 *
 * 桩件的名字（`_0x2a5422` 这些）跟着 AppShell 的混淆产物走。哪天重新打包、
 * 符号换了一批，这个文件会直接报「找不到 xxx」——那不是误报，是提醒你
 * 手改的那几块得照新符号重接一遍。
 */
const fs = require("fs");
const os = require("os");
const path = require("path");
const { spawnSync } = require("child_process");

const SRC = path.join(__dirname, "..", "frontend", "assets", "AppShell-BD2qs8dX.js");
const BRIDGE_SRC = path.join(__dirname, "..", "frontend", "assets", "tauriBridge-BTqWWwpF.js");
const AVATAR_SRC = path.join(__dirname, "..", "frontend", "assets", "linger-avatar.js");
const SETTINGS_SRC = path.join(__dirname, "..", "frontend", "assets", "SettingsModal-BoaCs-wE.js");
const text = fs.readFileSync(SRC, "utf8");

/**
 * 先把整个 chunk 真解析一遍。
 *
 * **`node --check frontend/assets/AppShell-BD2qs8dX.js` 是假的绿灯。** 仓库根目录没有
 * `package.json`，`.js` 会被当成 CJS，而这个 chunk 是 ESM——node 那一路吞掉错误直接
 * 退 0，往文件末尾贴一段语法错误照样「通过」。改名成 `.mjs` 才真的按模块解析，
 * 所以这里抄一份到临时 `.mjs` 上跑 `--check`。
 *
 * 这一步比下面那些断言更基本：`extract()` 只捞得到模块级的那几个函数，而手改最多的
 * 那段渲染函数长在编译产物的组件里捞不出来，括号少一个只有整文件解析才看得见。
 */
// `tauriBridge` 也一起解析：命令的调用壳长在它那儿（`lingerListPanelConfig` 就是），
// 凡是加载荷字段或加命令的改动都绕不开它，只查 AppShell 会漏掉半边。
// `linger-avatar` 与 `SettingsModal` 同理：头像那几个纯函数在前者，选择框在后者。
{
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "linger-smoke-"));
  const STORE_SRC = path.join(__dirname, "..", "frontend", "assets", "sessionStore-CmvC1bsE.js");
  for (const [label, file] of [["AppShell", SRC], ["tauriBridge", BRIDGE_SRC], ["linger-avatar", AVATAR_SRC], ["SettingsModal", SETTINGS_SRC], ["sessionStore", STORE_SRC], ["outbox", path.join(__dirname, "../frontend/assets/linger-outbox-dispatch.js")], ["useChatManager", path.join(__dirname, "../frontend/assets/useChatManager-q6NxuCFM.js")]]) {
    const probe = path.join(dir, `${label}.mjs`);
    fs.writeFileSync(probe, fs.readFileSync(file, "utf8"));
    const parsed = spawnSync(process.execPath, ["--check", probe], { encoding: "utf8", windowsHide: true });
    if (parsed.status !== 0) {
      fs.rmSync(dir, { recursive: true, force: true });
      console.error(`烟测失败：${label} 按 ESM 解析不过\n` + (parsed.stderr || "").trim());
      process.exit(1);
    }
  }
  fs.rmSync(dir, { recursive: true, force: true });
}

// `sessionDisplay` 是顶栏与侧栏共用的显示名模块（`n / r / t`），也是个独立 ESM。
// 它不是手改产物，不必 `--check`；但顶栏那一格的断言要用**真的**三个函数而不是桩——
// 「有标题用标题、否则退回短 ID」这条规则就长在它里面，桩一抄就成了自证。
// 同步 `require()` 一个 ESM 靠的是 Node ≥ 22.12 的 require(esm)；更老的 Node 会在这儿
// 直接报错，而不是假绿。
const SESSION_DISPLAY_SRC = path.join(__dirname, "..", "frontend", "assets", "sessionDisplay-BCt9wAD1.js");
const sessionDisplay = (() => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "linger-smoke-sd-"));
  const probe = path.join(dir, "sessionDisplay.mjs");
  fs.writeFileSync(probe, fs.readFileSync(SESSION_DISPLAY_SRC, "utf8"));
  try {
    return require(probe);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
})();

function extract(name) {
  const marker = `function ${name}(`;
  let start = text.indexOf(marker);
  if (start < 0) throw new Error(`找不到 ${name}`);
  // 切在 `function` 上会把 `async` 落在外面，函数体里的 await 就成了语法错误。
  if (text.slice(start - 6, start) === "async ") start -= 6;
  let depth = 0;
  let i = text.indexOf("{", start);
  for (let j = i; j < text.length; j++) {
    if (text[j] === "{") depth++;
    else if (text[j] === "}") {
      depth--;
      if (depth === 0) return text.slice(start, j + 1);
    }
  }
  throw new Error(`${name} 的大括号没闭合`);
}

const FRAGMENT = Symbol("Fragment");
let openBlocks = 0;

const stubs = {
  // createElementVNode
  _0x2a5422: (tag, props, children, patchFlag, dynamicProps) => ({
    kind: "vnode",
    tag,
    props,
    children,
    patchFlag: patchFlag ?? 0,
    dynamicProps,
  }),
  // openBlock
  _0x36df42: () => {
    openBlocks++;
  },
  // createElementBlock
  _0x8f83dc: (tag, props, children, patchFlag, dynamicProps) => {
    openBlocks--;
    return {
      kind: "block",
      tag,
      props,
      children,
      patchFlag: patchFlag ?? 0,
      dynamicProps,
    };
  },
  _0x16d010: (v) => (v == null ? "" : String(v)),
  _0xfe3be8: (v) => {
    if (typeof v === "string") return v;
    if (Array.isArray(v)) return v.map(stubs._0xfe3be8).filter(Boolean).join(" ");
    if (v && typeof v === "object") {
      return Object.keys(v).filter((k) => v[k]).join(" ");
    }
    return "";
  },
  _0x5495b8: FRAGMENT,
  _0x1d25d8: (list, fn) => (list || []).map(fn),
  _0x5cfb4b: () => ({ kind: "comment" }),
  // ref：feed 工厂（lingerMirrorFeedMake）要用它建 openId / snap。
  _0x4467cb: (v) => ({ value: v }),
  // 聊天消息那条 Markdown 链（markdown-it → 文件 chip → DOMPurify）。真身在
  // AppShell 里，依赖 markdown-it 与 DOMPurify 两个实例，抽不进这个沙箱；
  // 桩只负责证明「镜像正文确实走了这条链、而不是自己拼 HTML」。
  // 前后加哨兵，断言就能分辨「过了链」与「原样塞进 innerHTML」。
  dl: (src) => "<md>" + String(src) + "</md>",
};

/**
 * `extract()` 只认 `function name(`；这个认 `var name = {…};`。
 * `lingerPayloadGetters` 是一张对象字面量表，抽它才能真跑 `lingerBuildExtra`。
 */
function extractVar(name) {
  const marker = `var ${name} = {`;
  const start = text.indexOf(marker);
  if (start < 0) throw new Error(`找不到 ${name}`);
  let depth = 0;
  for (let j = text.indexOf("{", start); j < text.length; j++) {
    if (text[j] === "{") depth++;
    else if (text[j] === "}") {
      depth--;
      if (depth === 0) return text.slice(start, j + 2);
    }
  }
  throw new Error(`${name} 的大括号没配平`);
}

const source = [
  extract("lingerNormalizeAppMode"),
  extract("lingerCurrentAppMode"),
  extract("lingerCursorOwnsAppModes"),
  extract("lingerEffectiveAppModeId"),
  extract("lingerBlockOn"),
  extract("lingerPayloadKeyOn"),
  extract("lingerOnAppModeChange"),
  extract("lingerAppModeSelectOptions"),
  "const lingerHostSessionClients = { value: null };",
  extract("lingerClientGroup"),
  extract("lingerNormalizeClientEngine"),
  extract("lingerHostIsMac"),
  extract("lingerSendModLabel"),
  extract("lingerMacImageType"),
  extract("lingerInputIsComposing"),
  extract("lingerClientVendorCatalog"),
  extract("lingerLegacyClientVendorCatalog"),
  extract("lingerClientEngineIsPlaceholder"),
  extract("lingerClientEngineGroupedOptions"),
  extract("lingerClientEngineSelectOptions"),
  extract("lingerClientEngineCurrentLabel"),
  extract("lingerOnClientEngineChange"),
  extract("lingerIsGrokClient"),
  extract("lingerIsChatgptClient"),
  extract("lingerIsClaudeClient"),
  extract("lingerIsAntigravityClient"),
  extract("lingerSessionIsGrokBot"),
  extract("lingerSessionIsGrok"),
  extract("lingerSessionPlatform"),
  extract("lingerSessionIsChatgpt"),
  extract("lingerSessionIsAntigravity"),
  extract("lingerSessionIsClaude"),
  extract("lingerSessionIsKiro"),
  extract("lingerSessionIsAcpCli"),
  extract("lingerAcpEngineOf"),
  extract("lingerAcpCatalogRows"),
  extract("lingerSessionSendsDirectly"),
  extract("lingerGrokMirrorStillRunning"),
  extract("lingerComposerShouldQueue"),
  extract("lingerNewDeliveryId"),
  extract("lingerDeliveryUnknown"),
  extract("lingerQueueComposerSend"),
  "var lingerBotOutboxBusy = {};",
  fs.readFileSync(path.join(__dirname, "../frontend/assets/linger-outbox-dispatch.js"), "utf8").replace(/^export /gm, ""),
  extract("lingerFlushIdleGrokBotOutbox"),
  extract("lingerSessionMatchesConcreteEngine"),
  extract("lingerSessionMatchesClientEngine"),
  extract("lingerSessionsForClient"),
  extract("lingerSessionLastActivityTs"),
  extract("lingerClientUnreadSummary"),
  extract("lingerClientUnreadOthers"),
  extract("lingerClientUnreadBadgeText"),
  extract("lingerNormalizeProductMode"),
  extract("lingerClampDelay"),
  extract("lingerPacingOf"),
  extract("lingerModelRow"),
  extract("lingerModelParamDefs"),
  extract("lingerComposerParamChip"),
  extract("lingerComposerParamTip"),
  extract("lingerComposerModelView"),
  extract("lingerSnapModelParams"),
  extract("lingerSyncModelParams"),
  extract("lingerModelParamsPayload"),
  extractVar("lingerPayloadGetters"),
  extract("lingerBuildExtra"),
  extract("lingerSyncAppMode"),
  extract("lingerPinnedTaskMode"),
  extract("lingerTaskModeOn"),
  extract("lingerTokenBadge"),
  extract("lingerBalanceText"),
  extract("lingerRefundStatusText"),
  extract("lingerRefundClampDelay"),
  extract("lingerRefundBodyError"),
  extract("lingerRefundBlock"),
  extract("lingerScreenStateOf"),
  extract("lingerScreenChip"),
  extract("lingerScreenBar"),
  extract("lingerRefundBar"),
  extract("lingerMirrorTone"),
  extract("lingerMirrorPanel"),
  extract("lingerMirrorFeedMake"),
  extract("lingerMirrorFeedMerge"),
  extract("lingerMirrorFeedRefetch"),
  extract("lingerMirrorFeedPushed"),
  extract("lingerMirrorFeedOpen"),
  extract("lingerMirrorFeedToggle"),
  extract("lingerMirrorFeedForget"),
  extract("lingerMirrorViewRender"),
  extract("lingerMirrorComposerOf"),
  extract("lingerComposerOfSession"),
  extract("lingerChatMirrorSteps"),
  extract("lingerMirrorStepBusy"),
  extract("lingerMirrorFocusSteps"),
  extract("lingerMirrorThinkPrint"),
  extract("lingerMirrorThinkChip"),
  extract("lingerMirrorJoinThinkPrints"),
  extract("lingerMirrorLiveFlow"),
  extract("lingerMirrorLiveFlowFocus"),
  extract("lingerMirrorFlowNodeId"),
  extract("lingerMirrorLiveFlowStable"),
  extract("lingerMirrorLiveFlowKept"),
  extract("lingerMirrorPinDelta"),
  extract("lingerMirrorLiveThinkStep"),
  extract("lingerMirrorSpanText"),
  extract("lingerMirrorRunSummary"),
  // 正文 Markdown 与「已经是聊天气泡了就别再画一遍」。
  "var lingerMirrorReplyCacheMax = 64;",
  "var lingerMirrorReplyCache = new Map();",
  extract("lingerMirrorReplyHtml"),
  extract("lingerMirrorUserPlain"),
  extract("lingerMirrorEchoPrint"),
  extract("lingerMirrorChatEchoes"),
  "var lingerMirrorEchoMemo = { key: \"\", set: new Set() };",
  extract("lingerMirrorEchoesFor"),
  extract("lingerMirrorDropEchoes"),
  extract("lingerMirrorDiffBadge"),
  extractVar("lingerMirrorToolNames"),
  extract("lingerMirrorToolLabel"),
  // 分形态展现：图标、展开态、按需取数、三形态展开体。
  // 状态声明抄的是真源码的字面量，下面另有断言钉住源码里的声明没被改走。
  extractVar("lingerMirrorToolIcons"),
  extract("lingerMirrorKindIcon"),
  extract("lingerMirrorSplitDetail"),
  "var lingerMirrorOpenSteps = _0x4467cb(new Set());",
  "var lingerMirrorBodyCache = new Map();",
  "var lingerMirrorBodyPending = new Set();",
  "var lingerMirrorBodyTick = _0x4467cb(0);",
  "var LINGER_MIRROR_BODY_CACHE_MAX = 32;",
  "var LINGER_MIRROR_FILE_CACHE_MAX = 480;",
  "var lingerMirrorFilePinned = new Set();",
  "var lingerMirrorPinComposer = \"\";",
  extract("lingerMirrorStepKey"),
  extract("lingerMirrorPreferThinkBody"),
  extract("lingerMirrorPinFileBody"),
  extract("lingerMirrorBodyRemember"),
  extract("lingerMirrorToggleStep"),
  extract("lingerMirrorExpandedRender"),
  extractVar("lingerMirrorTermBins"),
  extract("lingerMirrorShellFormat"),
  extract("lingerMirrorShellBlock"),
  extract("lingerMirrorTermCmdNodes"),
  extract("lingerMirrorTermRender"),
  extract("lingerMirrorOpenFile"),
  extract("lingerMirrorReplyClick"),
  extract("lingerMirrorDiffSides"),
  "var LINGER_MIRROR_PEEK_LINES = 8;",
  "var LINGER_MIRROR_SNIPPET_CAP = 80;",
  "var LINGER_MIRROR_SNIPPET_BYTES = 200 * 1024;",
  "var lingerMirrorFilePending = new Set();",
  "var lingerMirrorFileWarmTimer = 0;",
  "var lingerMirrorFileWarmKey = \"\";",
  extractVar("lingerMirrorBinaryExt"),
  extract("lingerMirrorFileExt"),
  extract("lingerMirrorFileLang"),
  extract("lingerMirrorFileLangLabel"),
  extract("lingerMirrorFileIsBinary"),
  extract("lingerMirrorEscapeHtml"),
  extract("lingerMirrorHighlightHtml"),
  extract("lingerMirrorClipPreviewLine"),
  extract("lingerMirrorCodeSpan"),
  extract("lingerMirrorTakeLines"),
  extract("lingerMirrorPeekLooksLikeCode"),
  extract("lingerMirrorPeekIsPlaceholder"),
  extract("lingerMirrorDiffView"),
  extract("lingerMirrorSnippetPre"),
  extract("lingerMirrorSnippetFromText"),
  extract("lingerMirrorInvoke"),
  extract("lingerMirrorActiveWorkspace"),
  extract("lingerMirrorResolvePath"),
  extract("lingerMirrorLoadFileSnippet"),
  extract("lingerMirrorRememberFile"),
  extract("lingerMirrorEnsureFileBody"),
  extract("lingerMirrorScheduleFileWarm"),
  extract("lingerMirrorCancelFileWarm"),
  extract("lingerMirrorFilePreview"),
  extract("lingerMirrorShortPath"),
  extract("lingerMirrorParseToolTitle"),
  extract("_0xrawLooksLikeCommand"),
  extract("lingerMirrorPeekText"),
  extract("lingerMirrorInferFacet"),
  "var lingerMirrorSeenMode = \"\";",
  extract("lingerMirrorFileIsMarkdown"),
  extract("lingerMirrorHoverKind"),
  extract("lingerMirrorClickKind"),
  extract("lingerMirrorFileRender"),
  extract("lingerMirrorSearchRender"),
  extract("lingerMirrorFacetRender"),
  extract("lingerMirrorRevealNext"),
  "var lingerMirrorRevealTick = _0x4467cb(0);",
  "var lingerMirrorReveal = { id: \"\", shown: \"\", target: \"\", raf: 0 };",
  extract("lingerMirrorRevealPump"),
  extract("lingerMirrorRevealStep"),
  extract("lingerMirrorReplyClick"),
  extract("lingerReleaseBubble"),
  extract("lingerChatMirrorStepRow"),
  extract("lingerMirrorTurnTotal"),
  extract("lingerMirrorHangTurnTime"),
  extract("lingerChatMirrorSegments"),
  extract("lingerChatMirrorLastUserAt"),
  extract("lingerChatMirrorLastTs"),
  extract("lingerMirrorStepIsUserWait"),
  extract("lingerChatMirrorClosingWait"),
  extract("lingerChatMirrorOrphanAfterAssistant"),
  extract("lingerChatMirrorHoldForWait"),
  extract("lingerChatMirrorGapBounds"),
  extract("lingerChatMirrorReplyOwnsTail"),
  extract("lingerMirrorStepDuration"),
  extract("lingerChatMirrorLiveRender"),
  extract("lingerChatMirrorGapRender"),
  // 两路 feed 实例与真源码同一句话建出来（FeedMake 是上面抽来的真函数）。
  "var lingerMirrorPanelFeed = lingerMirrorFeedMake(\"panel\");",
  "var lingerChatMirrorFeed = lingerMirrorFeedMake(\"chat\");",
  extract("lingerNormalizeGroupKey"),
  "const _0x36158c = () => ({});",
  extract("lingerProjectGroupPath"),
  extract("lingerGroupDisplayName"),
  extract("lingerLooksMintedSessionId"),
  extract("lingerWorkspaceIsAuthoritative"),
  "var lingerWorkspaceStampStorageKey = \"linger.sidebar.workspaceStamp.v1\";",
  "var lingerWorkspaceMemory = new Map();",
  extract("lingerParseWorkspaceStamps"),
  extract("lingerLoadWorkspaceMemory"),
  extract("lingerPersistWorkspaceMemory"),
  extract("lingerRememberWorkspaceStamp"),
  extract("lingerApplyRememberedWorkspace"),
  extract("lingerSessionsForGroups"),
  extract("lingerStampMapFromMemory"),
  extract("lingerApplyStampsToSessions"),
  extract("lingerApplyWorkspaceStampList"),
  extract("lingerCompareGroups"),
  extract("lingerSortGroupsByOrder"),
  extract("lingerSortSessionsByRecent"),
  extract("lingerBuildGroups"),
  extract("lingerCompareGroups"),
  extract("lingerParseGroupOrder"),
  extract("lingerSortGroupsByOrder"),
  extract("lingerReorderGroupKeys"),
  extract("lingerParseCollapsedGroups"),
  extract("lingerAllHeadedGroupsCollapsed"),
  extract("lingerKeepBusyGroups"),
  extract("lingerToggleAllCollapsedKeys"),
  extract("lingerSessionGroupKey"),
  extract("lingerCollapsedKeysRevealing"),
  extract("lingerListRevealDelta"),
  extract("lingerDismissedKeySet"),
  extract("lingerParseDismissedGroups"),
  extract("lingerRememberDismissedGroupKey"),
  extract("lingerForgetDismissedGroupKey"),
  extract("lingerGroupCanDelete"),
  extract("lingerConfirmDeleteHold"),
  extract("lingerGroupMemberIds"),
  extract("lingerGroupSelectState"),
  extract("lingerToggleGroupMembers"),
  extract("lingerMergeShellGroups"),
  // 侧栏分组那两个模块级常量。键名是**持久化契约**，不从源码里读——读了就等于
  // 「改成什么都算对」，而改掉它的后果是所有人的折叠态静默清零。下面另有一条
  // 断言把源码里的声明钉死成同一个字面量。
  "var lingerClientEngineKey = \"linger:client-engine\";",
  "var lingerClientEngine = _0x4467cb(\"cursor\");",
  "var lingerUngroupedGroupKey = \"__ungrouped__\";",
  "var lingerGroupCollapsedStorageKey = \"linger.sidebar.groupCollapsed.v1\";",
  "var lingerGroupOrderStorageKey = \"linger.sidebar.groupOrder.v1\";",
  // 侧栏未读态。同样一个持久化键，同样不从源码里读，下面另有断言钉死声明。
  "var lingerUnreadStorageKey = \"linger.sidebar.unread.v1\";",
  "var lingerUnreadSessions = _0x4467cb(new Set());",
  'var lingerUnreadInitialIds = new Set();',
  'var lingerReadReplyBootAt = Date.now();',
  'var lingerReadReplyStorageKey = "linger.sidebar.readReplies.v1";',
  'var lingerReadReplies = Object.create(null);',
  'var lingerUnreadReplyIds = new Map();',
  extract("lingerReadReplyParse"),
  extract("lingerReadReplyLoad"),
  extract("lingerUnreadLoad"),
  extract("lingerReadReplyPersist"),
  extract("lingerUnreadRestore"),
  extract("lingerReadReplyRemember"),
  extract("lingerRememberSessionReplies"),
  extract("lingerUnreadParse"),
  extract("lingerUnreadPersist"),
  extract("lingerUnreadHas"),
  extract("lingerUnreadMark"),
  extract("lingerUnreadClear"),
  extract("lingerUnreadOnRead"),
  "var lingerStatusFilterStorageKey = \"linger.sidebar.statusFilter.v1\";",
  extract("lingerSessionStatusKind"),
  extract("lingerParseStatusFilter"),
  extract("lingerSessionMatchesStatusFilter"),
  extract("lingerStatusFilterEmptyText"),
  extract("lingerSessionTitleMatches"),
  extract("lingerSessionFilterSessions"),
  extract("lingerStatusFilterCounts"),
  // 五态标签与提示是 `lingerScreenChip` 读的模块级常量，跟着一起注进来。
  "var lingerScreenLabels = { preparing: \"准备中\", probing: \"核对中\", ready: \"可用\", killed: \"已剔除\", skipped: \"未挂载\", unscreened: \"未甄别\" };",
  "var lingerScreenTitles = { preparing: \"等待逐个核对用量\", probing: \"正在核对这个会话是否还在计费\", killed: \"核对时用量增加，已停掉并移入回收站（回收站有容量上限）\", skipped: \"没挂载到 MCP，本次未核对\", unscreened: \"核对被中止，这个会话没有核对过——不代表它可用\" };",
  // 延迟秒数的上限是模块级常量，`lingerRefundClampDelay` 直接读它。
  "var lingerRefundDelayMax = 3600;",
  // 输入框上方那两个队列。
  extract("lingerWaitAgeText"),
  extract("lingerWaitIsStale"),
  extract("lingerWaitAgeTitle"),
  // 超龄阈值是用户拍板的 10 分钟。同样不从源码里读；下面另有一条断言钉死它的声明。
  "var LINGER_WAIT_STALE_MS = 10 * 60 * 1000;",
  // 两个面板的根 props。「它们长得一模一样」正是这一轮要治的病，所以抽真声明来比。
  extractVar("Sf"),
  extractVar("Of"),
  // 聊天区顶栏那一格：标题 + 弱化的短 ID。`Xp` 是标题 span 的 dynamicProps，
  // `lingerMainSessionIdProps` 是短 ID 那格的静态 props——两个都是字面量，下面另有断言
  // 钉死源码里的声明与这里一致。
  "var Xp = [\"title\"];",
  "var lingerMainSessionIdProps = { key: 0, class: \"linger-ui-main__session-id\" };",
  extract("lingerMainSessionHead"),
  "return { lingerRefundBlock, lingerRefundBar, lingerScreenBar, lingerScreenChip, lingerScreenStateOf, lingerTokenBadge, lingerBalanceText, lingerRefundStatusText, lingerNormalizeAppMode, lingerCurrentAppMode, lingerBlockOn, lingerPayloadKeyOn, lingerOnAppModeChange, lingerAppModeSelectOptions, lingerNormalizeClientEngine, lingerClientEngineSelectOptions, lingerClientEngineGroupedOptions, lingerClientEngineCurrentLabel, lingerClientEngineIsPlaceholder, lingerSessionIsKiro, lingerSessionIsAcpCli, lingerAcpCatalogRows, lingerOnClientEngineChange, lingerIsGrokClient, lingerIsChatgptClient, lingerIsClaudeClient, lingerIsAntigravityClient, lingerSessionIsAntigravity, lingerSessionIsGrok, lingerSessionIsChatgpt, lingerSessionIsClaude, lingerSessionSendsDirectly, lingerGrokMirrorStillRunning, lingerComposerShouldQueue, lingerQueueComposerSend, lingerFlushIdleGrokBotOutbox, lingerSessionMatchesClientEngine, lingerSessionsForClient, lingerSessionLastActivityTs, lingerClientUnreadSummary, lingerClientUnreadOthers, lingerClientUnreadBadgeText, lingerPayloadGetters, lingerBuildExtra, lingerSyncAppMode, lingerPinnedTaskMode, lingerTaskModeOn, lingerModelParamDefs, lingerComposerModelView, lingerSnapModelParams, lingerSyncModelParams, lingerModelParamsPayload, lingerMirrorPanel, lingerMirrorTone, lingerMirrorFeedMake, lingerMirrorFeedMerge, lingerMirrorFeedPushed, lingerMirrorFeedOpen, lingerMirrorFeedToggle, lingerMirrorFeedForget, lingerMirrorViewRender, lingerMirrorPanelFeed, lingerChatMirrorFeed, lingerMirrorComposerOf, lingerComposerOfSession, lingerChatMirrorSteps, lingerChatMirrorGapRender, lingerMirrorStepBusy, lingerMirrorFocusSteps, lingerMirrorThinkPrint, lingerMirrorLiveFlow, lingerMirrorLiveFlowFocus, lingerMirrorFlowNodeId, lingerMirrorLiveFlowStable, lingerMirrorLiveFlowKept, lingerMirrorPinDelta, lingerMirrorHoverKind, lingerMirrorLiveThinkStep, lingerMirrorDiffBadge, lingerMirrorToolLabel, lingerMirrorToolIcons, lingerMirrorKindIcon, lingerMirrorSplitDetail, lingerMirrorStepKey, lingerMirrorPreferThinkBody, lingerMirrorBodyRemember, lingerMirrorPinFileBody, lingerMirrorFilePinned, lingerMirrorToggleStep, lingerMirrorExpandedRender, lingerMirrorTermCmdNodes, lingerMirrorTermRender, lingerMirrorOpenFile, lingerMirrorReplyClick, lingerMirrorDiffSides, lingerMirrorFileRender, lingerMirrorFileLang, lingerMirrorHighlightHtml, lingerMirrorTakeLines, lingerMirrorEnsureFileBody, lingerMirrorFilePreview, lingerMirrorSearchRender, lingerMirrorFacetRender, lingerMirrorOpenSteps, lingerMirrorBodyCache, lingerMirrorBodyTick, lingerMirrorRevealNext, lingerMirrorReveal, lingerMirrorRevealPump, lingerMirrorRevealStep, lingerChatMirrorStepRow, lingerChatMirrorSegments, lingerChatMirrorLastUserAt, lingerChatMirrorLastTs, lingerMirrorStepIsUserWait, lingerChatMirrorClosingWait, lingerChatMirrorOrphanAfterAssistant, lingerChatMirrorHoldForWait, lingerChatMirrorGapBounds, lingerChatMirrorReplyOwnsTail, lingerMirrorStepDuration, lingerChatMirrorLiveRender, lingerMirrorSpanText, lingerMirrorRunSummary, lingerMirrorTurnTotal, lingerMirrorHangTurnTime, lingerMirrorReplyHtml, lingerMirrorReplyCache, lingerMirrorUserPlain, lingerMirrorEchoPrint, lingerMirrorChatEchoes, lingerMirrorEchoesFor, lingerMirrorDropEchoes, lingerNormalizeGroupKey, lingerGroupDisplayName, lingerParseWorkspaceStamps, lingerLoadWorkspaceMemory, lingerPersistWorkspaceMemory, lingerRememberWorkspaceStamp, lingerApplyRememberedWorkspace, lingerSessionsForGroups, lingerStampMapFromMemory, lingerApplyStampsToSessions, lingerApplyWorkspaceStampList, lingerBuildGroups, lingerCompareGroups, lingerParseGroupOrder, lingerSortGroupsByOrder, lingerReorderGroupKeys, lingerParseCollapsedGroups, lingerAllHeadedGroupsCollapsed, lingerKeepBusyGroups, lingerToggleAllCollapsedKeys, lingerSessionGroupKey, lingerCollapsedKeysRevealing, lingerListRevealDelta, lingerDismissedKeySet, lingerParseDismissedGroups, lingerRememberDismissedGroupKey, lingerForgetDismissedGroupKey, lingerGroupCanDelete, lingerConfirmDeleteHold, lingerGroupMemberIds, lingerGroupSelectState, lingerToggleGroupMembers, lingerMergeShellGroups, lingerUnreadRestore, lingerUnreadInitialIds, lingerReadReplies, lingerUnreadReplyIds, lingerReadReplyParse, lingerReadReplyLoad, lingerUnreadSessions, lingerUnreadParse, lingerUnreadPersist, lingerUnreadHas, lingerUnreadMark, lingerUnreadClear, lingerUnreadOnRead, lingerSessionStatusKind, lingerParseStatusFilter, lingerSessionMatchesStatusFilter, lingerStatusFilterEmptyText, lingerSessionFilterSessions, lingerStatusFilterCounts, lingerWaitAgeText, lingerWaitIsStale, lingerWaitAgeTitle, LINGER_WAIT_STALE_MS, lingerQueueWaitsProps: Sf, lingerQueueOutboxProps: Of, lingerMainSessionHead, lingerMainSessionIdProps, Xp };",
].join("\n");

// lingerRefundBar 读模块级的 ref，注入同形状的桩。
const lingerRefund = { value: null };
const lingerModeId = { value: "refund" };
const lingerRefundModeId = "refund";
const lingerModes = { value: [] };
const lingerModeConfigAll = { value: {} };
// 面板顶上那个「普通会话 / 重试对话」的值。`lingerSyncAppMode` 在玩法被定死的档里
// 要把它一并钉住，所以它得是个真 ref，不能只当只读桩。
const Dn = { value: "normal" };

// 标题栏那个全局模式下拉。档与块的清单来自后端 `modes::panel::app_modes()`，
// 这里的桩与它同形状：mcp / retryMcp 只摊模型，refund 六块全给。
const lingerAppMode = { value: "refund" };
const lingerAppModeRefund = "refund";
const lingerProductMode = { value: "bridge" };
const lingerProductModes = {
  value: [{ id: "bridge", label: "桥接模式", description: "…" }],
};
const PANEL_BLOCKS = [
  { id: "countPresets", label: "数量预设", payloadKeys: [] },
  { id: "pacing", label: "发起节奏 + 发送节奏", payloadKeys: ["pacing"] },
  { id: "sessionType", label: "会话类型", payloadKeys: ["sessionMode"] },
  { id: "template", label: "提示词与名称模板", payloadKeys: ["titleTemplate", "commandTemplate"] },
  { id: "model", label: "会话模型", payloadKeys: ["model", "maxMode", "modelParams", "warmupModel"] },
  { id: "createOnly", label: "只创建，不发送", payloadKeys: ["submit"] },
];
const lingerAppModes = {
  value: [
    { id: "mcp", label: "桥接模式", description: "…", productId: "bridge", pinnedModeId: "normal", blocks: PANEL_BLOCKS.filter((b) => b.id === "model") },
    { id: "retryMcp", label: "重试MCP", description: "…", productId: "bridge", pinnedModeId: "retry", blocks: PANEL_BLOCKS.filter((b) => b.id === "model") },
    { id: "refund", label: "对话退款", description: "…", productId: "bridge", pinnedModeId: "refund", blocks: PANEL_BLOCKS },
  ],
};

// `lingerPayloadGetters` 读的那几个 ref。
const lingerSessionMode = { value: "agent" };
const lingerTitleTemplate = { value: "T" };
const lingerModel = { value: "m1" };
const lingerMaxMode = { value: true };
const lingerWarmupModel = { value: "m0" };
// 模型参数那一片。清单与真机同形状：一个枚举、一个布尔，外加枚举好的合法组合表。
// 这里刻意让 `max=true` 与 `fast=true` 不共存——「用户能拼出表里没有的组合」
// 正是这一组断言要挡住的那件事。
const lingerCursorModels = {
  value: [
    {
      name: "m1",
      label: "M1",
      supportsMaxMode: true,
      params: [
        {
          id: "effort",
          name: "Effort",
          tooltip: "",
          kind: "enum",
          values: [{ value: "low", label: "Low" }, { value: "high", label: "High" }, { value: "max", label: "Max" }],
        },
        { id: "fast", name: "Fast", tooltip: "", kind: "boolean", values: [{ value: "false", label: "false" }, { value: "true", label: "Fast" }] },
      ],
      variants: [
        { values: [{ id: "effort", value: "low" }, { id: "fast", value: "false" }], isMax: false, isDefaultMax: false, isDefaultNonMax: true },
        { values: [{ id: "effort", value: "low" }, { id: "fast", value: "true" }], isMax: false, isDefaultMax: false, isDefaultNonMax: false },
        { values: [{ id: "effort", value: "high" }, { id: "fast", value: "false" }], isMax: false, isDefaultMax: false, isDefaultNonMax: false },
        { values: [{ id: "effort", value: "high" }, { id: "fast", value: "true" }], isMax: false, isDefaultMax: false, isDefaultNonMax: false },
        { values: [{ id: "effort", value: "max" }, { id: "fast", value: "false" }], isMax: false, isDefaultMax: false, isDefaultNonMax: false },
      ],
    },
    // 另一个模型只有 fast：切过去之后 effort 这一位必须消失，不能跟着发出去。
    {
      name: "m2",
      label: "M2",
      supportsMaxMode: false,
      params: [{ id: "fast", name: "Fast", tooltip: "", kind: "boolean", values: [{ value: "false", label: "false" }, { value: "true", label: "Fast" }] }],
      variants: [
        { values: [{ id: "fast", value: "true" }], isMax: false, isDefaultMax: false, isDefaultNonMax: true },
        { values: [{ id: "fast", value: "false" }], isMax: false, isDefaultMax: false, isDefaultNonMax: false },
      ],
    },
  ],
};
const lingerModelParams = { value: {} };
const lingerLaunchMode = { value: "stable" };
const lingerLaunchDelayMs = { value: 900 };
const lingerBurst = { value: false };

// lingerMirrorFeedOpen 走的是订阅生命周期，桩件把「订阅成没成」攥在手里。
// 订阅/退订顺带记下 feed 标签——「聊天与面板的订阅互不踢掉」靠它才验得出来。
const mirrorBridge = { subscribed: [], unsubscribed: [], got: [], reply: null, full: null };
const lingerMirrorSubscribe = async (id, feed) => {
  mirrorBridge.subscribed.push(feed ? `${id}@${feed}` : id);
  if (mirrorBridge.reply instanceof Error) throw mirrorBridge.reply;
  return mirrorBridge.reply;
};
const lingerMirrorUnsubscribe = async (id, feed) => {
  mirrorBridge.unsubscribed.push(feed ? `${id}@${feed}` : id);
};
const lingerMirrorGet = async (id) => {
  mirrorBridge.got.push(id);
  return mirrorBridge.full;
};
// 展开体的按需取数：记下每次要的是谁，回什么由断言侧摆。
const stepBodyBridge = { calls: [], reply: null };
const lingerMirrorStepBody = async (composerId, bubbleId) => {
  stepBodyBridge.calls.push(`${composerId}/${bubbleId}`);
  if (stepBodyBridge.reply instanceof Error) throw stepBodyBridge.reply;
  return stepBodyBridge.reply;
};
const invokeBridge = { calls: [], impl: null };
const _0x3cc630 = (cmd, args) => {
  invokeBridge.calls.push(cmd);
  if (invokeBridge.impl) return invokeBridge.impl(cmd, args);
  return { exists: false, is_dir: false, is_file: false, is_image: false, size: null, ext: "", name: "" };
};
// 行的点击守卫读 window.getSelection（划选文字不算开合）。沙箱里没有 window，
// 给一个「什么都没选中」的桩——只影响注进来的这批函数，不碰全局。
const windowStub = { getSelection: () => ({ toString: () => "" }), dispatchEvent: () => true };

// 未读态要落 localStorage。桩件把写进去的东西攥在手里，断言才验得出「剪枝真的落盘了」。
// 注意：真源码里那两处 setItem/getItem 都包着 try/catch，桩缺了也只是静默跳过——
// 那样「落盘」这件事就永远测不到，所以这里必须给。
const localStorageStub = {
  store: new Map(),
  getItem(k) {
    return this.store.has(k) ? this.store.get(k) : null;
  },
  setItem(k, v) {
    this.store.set(k, String(v));
  },
  removeItem(k) {
    this.store.delete(k);
  },
};

const lingerScreen = { value: null };
const lingerScreenOnCancel = () => {
  lingerScreenOnCancel.called = true;
};

// 顶栏那一格读的三个显示名函数。名字跟着 AppShell `:50` 那行 import 的别名走：
// `n` 是本轮新 import 的、给了可读名；`r / t` 是原产物里就有的混淆名。
const lingerSessionName = sessionDisplay.n;
const _0x4b6a83 = sessionDisplay.r;
const _0x344903 = sessionDisplay.t;

const injected = {
  lingerRefund,
  lingerScreen,
  lingerScreenOnCancel,
  lingerModeId,
  lingerRefundModeId,
  lingerModes,
  lingerModeConfigAll,
  Dn,
  lingerAppMode,
  lingerAppModeRefund,
  lingerAppModes,
  lingerProductMode,
  lingerProductModes,
  lingerSessionMode,
  lingerTitleTemplate,
  lingerModel,
  lingerMaxMode,
  lingerWarmupModel,
  lingerCursorModels,
  lingerModelParams,
  lingerLaunchMode,
  lingerLaunchDelayMs,
  lingerBurst,
  lingerMirrorSubscribe,
  lingerMirrorUnsubscribe,
  lingerMirrorGet,
  lingerMirrorStepBody,
  _0x3cc630,
  lingerSessionName,
  _0x4b6a83,
  _0x344903,
  window: windowStub,
  localStorage: localStorageStub,
  _0x2881dc: (ts) => (ts ? "相对时间" : ""),
};
const factory = new Function(...Object.keys(stubs), ...Object.keys(injected), source);
const api = factory(...Object.values(stubs), ...Object.values(injected));

// -- 走查 -------------------------------------------------------------------

function walk(node, visit, depth = 0) {
  if (!node || typeof node !== "object") return;
  if (Array.isArray(node)) {
    node.forEach((n) => walk(n, visit, depth));
    return;
  }
  if (node.kind) visit(node, depth);
  if (node.children) walk(node.children, visit, depth + 1);
}

function classesOf(tree) {
  const found = new Set();
  walk(tree, (n) => {
    const cls = n.props && n.props.class;
    if (typeof cls === "string") cls.split(/\s+/).forEach((c) => c && found.add(c));
  });
  return found;
}

function textOf(tree) {
  const parts = [];
  walk(tree, (n) => {
    if (typeof n.children === "string") parts.push(n.children);
  });
  return parts.join(" | ");
}

const snapshot = {
  config: {
    enabled: true,
    delaySeconds: 4,
    serviceUrl: "https://example.test/api/v1/process",
    requestBody: '{"token": "{{token}}"}',
  },
  secrets: {
    manualToken: { present: true, mask: "user_01A…sig" },
    // 卡密只剩一份：地址自由填之后，「按线路各存一张」那张表没有了。
    card: { present: true, mask: "CARD-123…6789" },
  },
  status: { phase: "pending", message: "将在 4 秒后请求主线处理。", dueAtMs: Date.now() + 4000 },
  balance: { phase: "ok", remainingUses: 4, totalUses: 10 },
  tokenCheck: { verdict: "valid", message: "凭证有效（a@b.com）。" },
  log: [
    { seq: 1, atMs: Date.now(), tone: "info", text: "请求 https://getdoubao.com" },
    { seq: 2, atMs: Date.now(), tone: "error", text: "返回 HTTP 500" },
  ],
};

const handlers = {};
for (const key of ["onTokenInput", "onCardInput", "onUrlInput", "onBodyInput", "onEnabled",
  "onConfig", "onCheckToken", "onRunNow", "onCancel", "onClearLog", "onToggleLog"]) {
  handlers[key] = () => { handlers[key].called = true; };
}

const failures = [];
function check(label, ok, detail) {
  if (!ok) failures.push(`${label}${detail ? "：" + detail : ""}`);
}

// 1) 完整快照
const refundFields = [
  { key: "enabled", label: "自动请求", kind: "bool", default: false, persistence: "backend" },
  { key: "delaySeconds", label: "发完延迟几秒请求", kind: "number", default: 4, min: 0, max: 3600, persistence: "backend" },
  { key: "serviceUrl", label: "退款 API 地址", kind: "text", default: "", placeholder: "SCHEMA-URL-PLACEHOLDER", persistence: "backend" },
  { key: "requestBody", label: "请求参数（JSON）", kind: "text", default: "{}", placeholder: "SCHEMA-BODY-PLACEHOLDER", persistence: "backend" },
  { key: "manualToken", label: "登录凭证", kind: "text", default: "", placeholder: "SCHEMA-TOKEN-PLACEHOLDER", persistence: "backend" },
  { key: "cardCode", label: "卡密", kind: "secret", default: "", placeholder: "SCHEMA-CARD-PLACEHOLDER", persistence: "backend" },
];

const full = api.lingerRefundBlock({
  busy: false,
  snapshot,
  fields: refundFields,
  tokenDraft: "",
  cardDraft: "",
  urlText: snapshot.config.serviceUrl,
  bodyText: snapshot.config.requestBody,
  disclosure: "",
  logOpen: true,
  tick: 0,
  ...handlers,
});
check("openBlock/createElementBlock 没有配平", openBlocks === 0, `剩 ${openBlocks}`);
const classes = classesOf(full);
// 秒数从「立刻 / 4 / 10 / 30」四个预设改成任意秒数之后，那一格是步进器
// （`ac-refund__stepper`），不再是 .ac-count-presets 那张四列网格。
for (const need of ["ac-refund", "ac-refund__head", "ac-refund__field", "ac-refund__state",
  "ac-refund__log", "ac-mode-switch", "ac-refund__stepper"]) {
  check(`缺少 ${need} 这一块`, classes.has(need));
}
check("根节点必须是 block，否则整块会被 block 优化跳过", full.kind === "block");
// 线路段控（奥仔 / 痕心）已经换成「地址 + 参数」两格。写死两家就等于替用户决定
// 把登录态发给谁，所以这里反过来钉：那两个名字**不许再出现**。
check("线路段控没删干净", !textOf(full).includes("奥仔") && !textOf(full).includes("痕心"));
const urlInputs = [];
const bodyAreas = [];
walk(full, (n) => {
  if (n.tag === "input" && n.props && n.props.onInput && n.props.type === "text"
    && String(n.props.class || "").includes("ac-refund__secret") === false) {
    urlInputs.push(n);
  }
  if (n.tag === "textarea") bodyAreas.push(n);
});
check("地址那一格没渲染成可输入的单行框", urlInputs.length === 1, `实际 ${urlInputs.length}`);
check("地址框没接上 onUrlInput", urlInputs[0] && urlInputs[0].props.value === snapshot.config.serviceUrl);
check("参数那一格没渲染成多行框", bodyAreas.length === 1, `实际 ${bodyAreas.length}`);
check("参数框没把当前 JSON 显出来", bodyAreas[0] && bodyAreas[0].props.value === snapshot.config.requestBody);
// 两个占位符是这一格唯一能替换的东西，说明必须出现在界面上——
// 用户看不到它们就只能把真凭证硬写进参数里。
check("参数框没说明占位符", textOf(full).includes("{{token}}") && textOf(full).includes("{{card}}"));
check("余额没显示", textOf(full).includes("剩余 4 / 10 次"));
check("倒计时文案没按当下重算", textOf(full).includes("倒计时"));
check("日志两条没渲染", textOf(full).includes("返回 HTTP 500"));

// 变长列表必须带 patchFlag 128，否则渲染一次就不再更新。
let fragments = 0;
walk(full, (n) => {
  if (n.tag === FRAGMENT) {
    fragments++;
    check("Fragment 的 patchFlag 不是 128", n.patchFlag === 128, `实际 ${n.patchFlag}`);
  }
});
// 线路那个 v-for 没了，只剩日志那一条变长列表。
check("变长列表 Fragment 数量不对", fragments === 1, `实际 ${fragments}`);

// 2) 掩码绝不能被当成输入框的值回填——那会在用户不改的情况下把掩码存回后端。
//    只查 `.ac-refund__secret` 那两格：地址与参数不是机密，后端回的就是原文，
//    它们的值本来就该回填，一起查会把「正常显示」当成漏洞报出来。
let secretInputs = 0;
walk(full, (n) => {
  if (n.tag === "input" && String(n.props.class || "").includes("ac-refund__secret")) {
    secretInputs++;
    check("机密输入框被回填了值", !n.props.value, JSON.stringify(n.props.value));
    check("机密输入框没在占位符里给掩码提示", typeof n.props.placeholder === "string");
  }
});
check("机密输入框应该正好两个（凭证 + 卡密）", secretInputs === 2, `实际 ${secretInputs}`);

// 2b) 标签与占位符必须来自 schema，不是前端另写一份。
const emptySnapshotFields = api.lingerRefundBlock({
  busy: false,
  snapshot: { ...snapshot, secrets: { manualToken: {}, card: {} } },
  fields: refundFields,
  tokenDraft: "", cardDraft: "", urlText: "", bodyText: "",
  disclosure: "", logOpen: false, tick: 0, ...handlers,
});
let placeholders = [];
walk(emptySnapshotFields, (n) => {
  if ((n.tag === "input" || n.tag === "textarea") && n.props.placeholder) {
    placeholders.push(n.props.placeholder);
  }
});
check("凭证占位符没走 schema", placeholders.includes("SCHEMA-TOKEN-PLACEHOLDER"), placeholders.join(" / "));
check("卡密占位符没走 schema", placeholders.includes("SCHEMA-CARD-PLACEHOLDER"), placeholders.join(" / "));
check("地址占位符没走 schema", placeholders.includes("SCHEMA-URL-PLACEHOLDER"), placeholders.join(" / "));
check("参数占位符没走 schema", placeholders.includes("SCHEMA-BODY-PLACEHOLDER"), placeholders.join(" / "));

// 2c) 参数框里那份 JSON 坏了要当场说，别等发出去换回一句看不懂的 400。
const badJson = api.lingerRefundBlock({
  busy: false, snapshot, fields: refundFields, tokenDraft: "", cardDraft: "",
  urlText: "example.test/api", bodyText: '{"token": ',
  disclosure: "", logOpen: false, tick: 0, ...handlers,
});
check("参数不是合法 JSON 时没提示", textOf(badJson).includes("不是合法 JSON"), textOf(badJson));
check("地址少了协议头时没提示", textOf(badJson).includes("https:// 或 http:// 开头"));
check("两条提示没标成警告色", classesOf(badJson).has("ac-refund__warn"));

// 3) 空快照（后端还没回来）不能炸；schema 也可能还没到，两者都要扛住。
openBlocks = 0;
const empty = api.lingerRefundBlock({
  busy: true, snapshot: null, fields: [], tokenDraft: "", cardDraft: "",
  urlText: "", bodyText: "", disclosure: "", logOpen: false, tick: 0, ...handlers,
});
check("空快照时 block 没配平", openBlocks === 0, `剩 ${openBlocks}`);
check("空快照时余额该显示破折号", textOf(empty).includes("剩余 —"));
check("空快照时不该出现状态行", !classesOf(empty).has("ac-refund__state"));

// 4) 告知摊开时要出现确认提示
openBlocks = 0;
const arming = api.lingerRefundBlock({
  busy: false, snapshot, fields: refundFields, tokenDraft: "", cardDraft: "",
  urlText: snapshot.config.serviceUrl, bodyText: snapshot.config.requestBody,
  // 告知里现在写的是用户填的那个地址，不再是某一家的名字。
  disclosure: "开启后…会把 WorkosCursorSessionToken 发送到 https://example.test/api/v1/process。",
  logOpen: false, tick: 0, ...handlers,
});
check("告知块没渲染", classesOf(arming).has("ac-refund__disclosure"));
check("告知块缺二次确认提示", textOf(arming).includes("再点一次「开启」确认。"));

// 4b) 两步开启的中间那一步得在按钮上看得见。
//     只摊开告知、段控一动不动的话，界面与「点了没反应」长得一模一样——
//     而这一步真正的问题不是少个样式，是用户会以为自己没点上，然后放弃。
function armButton(tree) {
  let hit = null;
  walk(tree, (n) => {
    const cls = String((n.props && n.props.class) || "").split(/\s+/);
    if (n.tag === "button" && cls.includes("ac-mode") && String(n.children || "").startsWith("开启")) {
      hit = n;
    }
  });
  return hit;
}

function refundBlock(overrides) {
  const snap = overrides.snapshot || snapshot;
  return api.lingerRefundBlock({
    busy: false, snapshot: snap, fields: refundFields, tokenDraft: "", cardDraft: "",
    urlText: snap.config.serviceUrl, bodyText: snap.config.requestBody,
    disclosure: "", logOpen: false, tick: 0, ...handlers, ...overrides,
  });
}

const offSnapshot = { ...snapshot, config: { ...snapshot.config, enabled: false } };
const pending = refundBlock({
  snapshot: offSnapshot,
  disclosure: "开启后…会把 WorkosCursorSessionToken 发送到 https://example.test/api/v1/process。",
});
const pendingBtn = armButton(pending);
check("待确认时找不到「开启」按钮", !!pendingBtn);
check("待确认时按钮没标出来", pendingBtn && String(pendingBtn.props.class).includes("ac-mode--pending"),
  pendingBtn && String(pendingBtn.props.class));
check("待确认时按钮文案没变", pendingBtn && String(pendingBtn.children).includes("待确认"),
  pendingBtn && String(pendingBtn.children));
// 文案动态了却漏掉 TEXT 那一位（1|2|8 = 11），按钮上的字渲染一次就再也不更新——
// 表现恰好是这条断言要防的那个：点了看不出变化。
check("「开启」按钮的 patchFlag 少了 TEXT 那一位", pendingBtn && pendingBtn.patchFlag === 11,
  pendingBtn && String(pendingBtn.patchFlag));

// 待确认是「还没开」，不是「开了」。两个类同时挂上去，黄虚线会被蓝实线盖掉。
check("待确认时不该同时算成已开启", pendingBtn && !String(pendingBtn.props.class).includes("ac-mode--active"),
  pendingBtn && String(pendingBtn.props.class));
// 反过来也得钉：告知那句话是模块级的 ref，开着的时候它可能还没被清掉
//（`lingerRefundOnEnabled` 只在自己那几条路上清）。少了「已开启就不算待确认」
// 这道闸，开着的开关会挂上黄虚线，等于告诉用户「还没开」。
const armedWithText = armButton(arming);
check("已开启时告知还在，按钮却被算成待确认",
  armedWithText && !String(armedWithText.props.class).includes("ac-mode--pending"),
  armedWithText && String(armedWithText.props.class));
const armedBtn = armButton(refundBlock({}));
check("已开启时「开启」没选中", armedBtn && String(armedBtn.props.class).includes("ac-mode--active"),
  armedBtn && String(armedBtn.props.class));
check("已开启时不该还挂着待确认", armedBtn && !String(armedBtn.props.class).includes("ac-mode--pending"));

// 段控那两格的差别只有一层淡蓝底，光靠它回答不了「现在到底开没开」，
// 所以紧挨着的那句提示要把状态说出来。
check("已开启时提示没说清当前是开着的", textOf(refundBlock({})).includes("已开启："), textOf(refundBlock({})));
check("未开启时提示没说清这一批不会请求",
  textOf(refundBlock({ snapshot: offSnapshot })).includes("未开启，这一批跑完不会自动请求"),
  textOf(refundBlock({ snapshot: offSnapshot })));

// 5) 底栏那一条：三种态各说各的，且后端还没回来时什么都不画。
lingerRefund.value = null;
check("快照还没回来时底栏不该占位", api.lingerRefundBar().kind === "comment");

openBlocks = 0;
lingerRefund.value = snapshot;
const barOn = api.lingerRefundBar();
check("底栏 block 没配平", openBlocks === 0, `剩 ${openBlocks}`);
check("开启且地址卡密都齐时该是 on", classesOf(barOn).has("ac-refund-bar--on"));
// 零点是「这一批全部停靠」，不是「发完」——触发点早就从派发之后挪到终态钩子上了。
check("底栏没说清几秒后请求", textOf(barOn).includes("全部停靠后 4 秒自动请求"), textOf(barOn));
// 地址原样太长，一行状态栏塞不下；只报主机名，认得出是哪一家就够。
check("底栏没说清发给哪儿", textOf(barOn).includes("example.test"), textOf(barOn));

lingerRefund.value = { ...snapshot, secrets: { manualToken: {}, card: {} } };
const barWarn = api.lingerRefundBar();
check("开启却没卡密时该报黄", classesOf(barWarn).has("ac-refund-bar--warn"));
check("没卡密时该说明本批会跳过", textOf(barWarn).includes("卡密是空的"), textOf(barWarn));

// 地址没填是自由填地址带来的新失败态，而且它排在卡密前面——后端
// `wait_then_run` 就是先查地址后查卡密，两边顺序不一致的话，两样都缺时
// 状态栏说的和真正拦下它的那一条会对不上。
lingerRefund.value = { ...snapshot, config: { ...snapshot.config, serviceUrl: "" } };
const barNoUrl = api.lingerRefundBar();
check("开启却没填地址时该报黄", classesOf(barNoUrl).has("ac-refund-bar--warn"));
check("没地址时该说明本批会跳过", textOf(barNoUrl).includes("没填 API 地址"), textOf(barNoUrl));

lingerRefund.value = { ...snapshot, config: { ...snapshot.config, enabled: false } };
const barOff = api.lingerRefundBar();
check("关着的时候该是 off", classesOf(barOff).has("ac-refund-bar--off"));
check("关着的时候该说不会自动请求", textOf(barOff).includes("不会自动请求"));

// 6) 没选中「对话退款」这个玩法时，底栏整条不出现——那种情况下它只会说一句
//    「未开启」，是噪音。
lingerModeId.value = "normal";
lingerRefund.value = snapshot;
check("没选中退款模式时底栏不该出现", api.lingerRefundBar().kind === "comment");
lingerModeId.value = "refund";

// 6b) 批后链那一条：四个阶段各说各的，没在跑时整条不出现。
lingerScreen.value = null;
check("还没跑过时批后链那条不该占位", api.lingerScreenBar().kind === "comment");

lingerScreen.value = { phase: "idle", message: "", progress: {}, verdicts: {}, log: [] };
check("idle 时批后链那条不该占位", api.lingerScreenBar().kind === "comment");

const screenStages = {
  waiting: "① 等待",
  refunding: "② 请求主线处理（最长 2 分钟）",
  baseline: "③ 核对用量",
  probing: "④ 逐个核对 2/5",
};
for (const [phase, expect] of Object.entries(screenStages)) {
  openBlocks = 0;
  lingerScreen.value = {
    phase,
    message: "在跑",
    progress: phase === "probing" ? { index: 2, total: 5, title: "ZhiMoAll-2" } : {},
    verdicts: {},
    log: [],
  };
  const bar = api.lingerScreenBar();
  check(`${phase} 阶段 block 没配平`, openBlocks === 0, `剩 ${openBlocks}`);
  check(`${phase} 阶段没分段说清在干什么`, textOf(bar).includes(expect), textOf(bar));
  check(`${phase} 阶段该按进行中上色`, classesOf(bar).has("ac-refund-bar--run"));
  check(`${phase} 阶段该给中止按钮`, textOf(bar).includes("中止核对"));
}
// probing 那一段必须带上当前会话名，否则「4/25」看不出卡在谁身上。
check("逐个核对没显示当前会话", textOf(api.lingerScreenBar()).includes("ZhiMoAll-2"));

openBlocks = 0;
lingerScreen.value = { phase: "done", message: "核对完成：3 个可用", progress: {}, verdicts: {}, log: [] };
const screenDone = api.lingerScreenBar();
check("完成时 block 没配平", openBlocks === 0);
check("完成该按 on 上色", classesOf(screenDone).has("ac-refund-bar--on"));
check("完成之后不该还挂着中止按钮", !textOf(screenDone).includes("中止核对"));

lingerScreen.value = { phase: "fail", message: "退款未成功，未做用量核对", progress: {}, verdicts: {}, log: [] };
check("中止该按 warn 上色", classesOf(api.lingerScreenBar()).has("ac-refund-bar--warn"));
check("中止要说清为什么", textOf(api.lingerScreenBar()).includes("退款未成功"));

// 没选中「对话退款」这个玩法时整条不出现，与底栏同一条规矩。
lingerModeId.value = "normal";
check("没选中退款模式时批后链那条不该出现", api.lingerScreenBar().kind === "comment");
lingerModeId.value = "refund";

// 6c) 任务行上那个位：五态都出得来，没结论时原样还回占位（行高不能变）。
lingerScreen.value = null;
check("没有核对结论时该还回空占位", classesOf(api.lingerScreenChip("cmp-1")).has("ac-chip-placeholder"));

lingerScreen.value = {
  phase: "done",
  message: "",
  progress: {},
  log: [],
  verdicts: {
    sampledAtMs: Date.now() - 3 * 60000,
    sessions: [
      { sessionId: "win:cmp-1", title: "A", state: "ready" },
      { sessionId: "win:cmp-2", title: "B", state: "killed" },
      { sessionId: "win:cmp-3", title: "C", state: "skipped" },
      { sessionId: "win:cmp-4", title: "D", state: "unscreened" },
      { sessionId: "win:cmp-5", title: "E", state: "probing" },
      { sessionId: "win:cmp-6", title: "F", state: "preparing" },
    ],
  },
};
// 键要按 `win:<composerId>` 的最后一段比，与 decide::session_belongs_to_composer 同判据。
check("composerId 没对上会话 id", api.lingerScreenStateOf("cmp-2") === "killed");
check("认不出的 composer 该给空", api.lingerScreenStateOf("cmp-nobody") === "");
check("没有 composerId 的任务该给空", api.lingerScreenStateOf("") === "");

// 甄别链在 2026-08-05 整段停用（见 AppShell 里 `lingerScreenChip` 的「停用段」与
// `screen::ScreenRuntime::chain`），停用期间这一位固定还回占位。下面这一组断言
// 原样留着，跑不跑由**运行时探到的实际行为**决定——解开那段停用它们就自动活过来，
// 不用指望有人记得回来改这个文件。
const screenChipsLive = !classesOf(api.lingerScreenChip("cmp-2")).has("ac-chip-placeholder");
if (!screenChipsLive) {
  console.log("跳过：用量甄别徽标整段停用中，那一组断言等它解开再跑。");
}

if (screenChipsLive) {
  const chipExpect = {
    "cmp-2": "已剔除",
    "cmp-3": "未挂载",
    "cmp-4": "未甄别",
    "cmp-5": "核对中",
    "cmp-6": "准备中",
  };
  for (const [composer, label] of Object.entries(chipExpect)) {
    openBlocks = 0;
    const chip = api.lingerScreenChip(composer);
    check(`${label} 的 chip block 没配平`, openBlocks === 0, `剩 ${openBlocks}`);
    check(`${label} 没渲染出来`, textOf(chip).includes(label), textOf(chip));
    check(`${label} 缺状态类名`, [...classesOf(chip)].some((c) => c.startsWith("ac-chip--screen-")));
  }

  // 「可用」必须带采样时刻。探针只证明了「对那一条消息没计费」，不证明以后不会——
  // 光写「可用」两个字会被当成承诺，而我们只有事实。
  const readyChip = api.lingerScreenChip("cmp-1");
  check("可用没带采样时刻", textOf(readyChip).includes("3 分钟前核对"), textOf(readyChip));
  check("可用的 title 没说清结论只反映那一次", String(readyChip.props.title).includes("不是保证"));

  lingerScreen.value.verdicts.sampledAtMs = Date.now();
  check("刚核对完该说「刚核对」", textOf(api.lingerScreenChip("cmp-1")).includes("刚核对"));

  // 「未挂载」和「未甄别」都不能长得像「可用」——它们说的是同一件事：没核对过。
  for (const composer of ["cmp-3", "cmp-4"]) {
    check(
      `${composer} 不该被画成可用`,
      !classesOf(api.lingerScreenChip(composer)).has("ac-chip--screen-ready")
    );
  }
}

// 7) persistence:"backend" 的字段既不进通用表单，也写不进 localStorage。
const refundMode = {
  id: "refund",
  label: "对话退款",
  description: "…",
  // 后端 `ModeEntry::Slot { with_retry: false }`。定死玩法的档靠它决定顶上摆哪一个。
  withRetry: false,
  fields: [
    { key: "enabled", label: "自动请求", kind: "bool", default: false, persistence: "backend" },
    { key: "delaySeconds", label: "延迟", kind: "number", default: 4, min: 0, max: 3600, persistence: "backend" },
    { key: "cardCode", label: "卡密", kind: "secret", default: "", persistence: "backend" },
  ],
};
const normalMode = {
  id: "normal",
  label: "自动对话",
  description: "…",
  withRetry: false,
  fields: [
    { key: "launchDelayMs", label: "派发间隔", kind: "number", default: 800, min: 0, max: 10000, persistence: "local" },
  ],
};
const retryMode = {
  id: "retry",
  label: "重试对话",
  description: "…",
  withRetry: true,
  fields: [],
};
lingerModes.value = [normalMode, retryMode, refundMode];

// 7b) 标题栏那个全局模式下拉：档、玩法绑定与摊开哪几块，全部来自后端注册表。
//     「面板上看不见退款」和「玩法真的不是退款」是两件事——只做前一件的话，
//     上一次留下的 refund 会原样活下来，后端那道闸照样会开，
//     而界面上那一块已经收起来了，用户根本看不出次数是怎么没的。
lingerAppMode.value = "mcp";
lingerModeId.value = "refund";
lingerProductMode.value = "";
api.lingerSyncAppMode();
check("切回 mcp 档时残留的退款玩法没被清掉", lingerModeId.value === "normal", lingerModeId.value);
check("切档时产品档没跟着拽回 bridge", lingerProductMode.value === "bridge", lingerProductMode.value);

// 两条状态栏判的是 modeId，而上面刚保证过 mcp 档下它不会是 refund，于是整条都不出现。
lingerRefund.value = snapshot;
lingerScreen.value = { phase: "refunding", message: "在跑", progress: {}, verdicts: {}, log: [] };
check("mcp 档下底栏那条不该出现", api.lingerRefundBar().kind === "comment");
check("mcp 档下批后链那条不该出现", api.lingerScreenBar().kind === "comment");

// mcp 档只摊开模型那一块，其余仍是最小面板。
check("mcp 档下摊开了模型之外的块",
  PANEL_BLOCKS.every((b) => api.lingerBlockOn(b.id) === (b.id === "model")));
check("mcp 档下模型这一块没摊开", api.lingerBlockOn("model") === true);
check("mcp 档下发了模型之外的按块管载荷键",
  PANEL_BLOCKS.filter((b) => b.id !== "model")
    .every((b) => (b.payloadKeys || []).every((k) => api.lingerPayloadKeyOn(k) === false)));

// mcp 档钉死普通会话：顶上只摆那一颗，残留的 retry 也得拽回来。
Dn.value = "retry";
api.lingerSyncAppMode();
check("mcp 档没把 taskMode 拽回普通", Dn.value === "normal", Dn.value);
check("mcp 档下普通会话该摆", api.lingerTaskModeOn("normal") === true);
check("mcp 档下重试对话不该摆", api.lingerTaskModeOn("retry") === false);
check("mcp 档该钉死成 normal", api.lingerPinnedTaskMode() === "normal", api.lingerPinnedTaskMode());

lingerAppMode.value = "retryMcp";
Dn.value = "normal";
api.lingerSyncAppMode();
check("retryMcp 档该把玩法定死成 retry", lingerModeId.value === "retry", lingerModeId.value);
check("retryMcp 档没把 taskMode 拽回重试", Dn.value === "retry", Dn.value);
check("retryMcp 档下普通会话不该摆", api.lingerTaskModeOn("normal") === false);
check("retryMcp 档下重试对话该摆", api.lingerTaskModeOn("retry") === true);
check("retryMcp 档该钉死成 retry", api.lingerPinnedTaskMode() === "retry", api.lingerPinnedTaskMode());
check("retryMcp 档下摊开了模型之外的块",
  PANEL_BLOCKS.every((b) => api.lingerBlockOn(b.id) === (b.id === "model")));

lingerAppMode.value = "refund";
api.lingerSyncAppMode();
check("退款档该把玩法定死成 refund", lingerModeId.value === "refund", lingerModeId.value);
check("退款档下六块该全摊开", PANEL_BLOCKS.every((b) => api.lingerBlockOn(b.id) === true));

// 7b-1) 玩法被定死的档：顶上那排只摆定死的那一个，`taskMode` 一并钉住。
//       **只藏按钮不改值是不行的**——上一档留下的 "retry" 会让这一批照走
//       `auto_chat_start_retry`，而那个开关已经不在界面上，看不出为什么在盯梢重试。
check("退款档没把 taskMode 拽回普通", Dn.value === "normal", Dn.value);
check("退款档该钉死成 normal", api.lingerPinnedTaskMode() === "normal", api.lingerPinnedTaskMode());
check("退款档下普通会话该摆", api.lingerTaskModeOn("normal") === true);
check("退款档下重试对话不该摆", api.lingerTaskModeOn("retry") === false);

// 后端没吐 withRetry（旧版本、或哪天 to_json 漏了）：退化成两个都摆。
// 藏掉一个而 `taskMode` 又没钉住，会变成「既选不了也看不见」，那比多摆一个难查得多。
{
  const saved = refundMode.withRetry;
  delete refundMode.withRetry;
  check("后端漏吐 withRetry 时该退化成两个都摆", api.lingerTaskModeOn("retry") === true);
  refundMode.withRetry = saved;
}

// 玩法清单没到手时同理：查不到那一条就当没钉死。
{
  const saved = lingerModes.value;
  lingerModes.value = [];
  check("玩法清单在途时不该钉死 taskMode", api.lingerPinnedTaskMode() === "");
  check("玩法清单在途时该两个都摆", api.lingerTaskModeOn("retry") === true);
  lingerModes.value = saved;
}

// 清单还没到手（或后端那条命令挂了）：渲染按「全关」退化，但**玩法绝不能跟着退化**。
// 跟着退的话，用户选着退款档点开始，这一批会照跑但不退款，而界面上看不出任何异常——
// 那不是少给一个功能，是给了一个假的承诺。
{
  const saved = lingerAppModes.value;
  lingerAppModes.value = [];
  lingerModeId.value = "refund";
  check("清单在途时块该全关", PANEL_BLOCKS.every((b) => api.lingerBlockOn(b.id) === false));
  check("清单在途时下拉不该有选项", api.lingerAppModeSelectOptions().length === 0);
  api.lingerSyncAppMode();
  check("清单在途时把玩法清掉了，这一批会照跑但不退款", lingerModeId.value === "refund", lingerModeId.value);
  check("清单在途时不该把档改掉", api.lingerNormalizeAppMode("refund") === "refund");
  lingerAppModes.value = saved;
}

// 认不出来的档落清单第一项，而第一项是谁由后端单测钉着。
check("未知档没落到清单第一项", api.lingerNormalizeAppMode("nope") === "mcp");
api.lingerOnAppModeChange("nope");
check("下拉选到未知档时没被归一", lingerAppMode.value === "mcp", lingerAppMode.value);
api.lingerOnAppModeChange("refund");
check("下拉选到已知档时被改掉了", lingerAppMode.value === "refund", lingerAppMode.value);
check("下拉选项没跟着注册表走",
  api.lingerAppModeSelectOptions().map((o) => o.value).join() === "mcp,retryMcp,refund");

check("未知客户端没落到 Cursor", api.lingerNormalizeClientEngine("nope") === "cursor");
check("空客户端没落到 Cursor", api.lingerNormalizeClientEngine("") === "cursor");
check("Grok 客户端被改成 Cursor", api.lingerNormalizeClientEngine("grok") === "grok");
check("客户端选项不是 Cursor/Grok/Grok Bot/ChatGPT/Claude",
  api.lingerClientEngineSelectOptions().map((o) => o.value).join() === "cursor,grok,grok-bot,chatgpt,claude,antigravity,kiro");
{
  const groups = api.lingerClientEngineGroupedOptions();
  check("客户端下拉没按厂商分组",
    groups.map((g) => g.vendor).join() === "cursor,xai,openai,anthropic,google,kiro", groups.map((g) => g.vendor).join());
  const xai = groups.find((g) => g.vendor === "xai");
  check("xAI 组不是 Grok CLI + Grok Bot 桌面端",
    !!xai && xai.items.map((i) => i.value + ":" + i.kind).join() === "grok:CLI,grok-bot:桌面端");
  const kiro = groups.find((g) => g.vendor === "kiro");
  check("Kiro 组不是 Kiro CLI + 灰掉的 Kiro IDE",
    !!kiro && kiro.items.map((i) => i.value + ":" + i.kind + ":" + i.disabled).join() === "kiro:CLI:false,kiro-ide:桌面端:true");
  check("占位项漏进了扁平可选列表",
    !api.lingerClientEngineSelectOptions().some((o) => o.value === "kiro-ide"));
  check("占位 id 没落回 Cursor", api.lingerNormalizeClientEngine("kiro-ide") === "cursor");
  check("占位判断没认出 kiro-ide", api.lingerClientEngineIsPlaceholder("kiro-ide") === true
    && api.lingerClientEngineIsPlaceholder("grok") === false);
  api.lingerOnClientEngineChange("grok");
  api.lingerOnClientEngineChange("kiro-ide");
  check("点占位项把客户端切走了", api.lingerIsGrokClient() === true);
  check("触发器文案没跟当前客户端", api.lingerClientEngineCurrentLabel() === "Grok");
  api.lingerOnClientEngineChange("cursor");
  check("触发器文案没回到 Cursor", api.lingerClientEngineCurrentLabel() === "Cursor");
}
{
  const PICKER_SRC = path.join(__dirname, "..", "frontend", "assets", "linger-client-picker.js");
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "linger-smoke-picker-"));
  const probe = path.join(dir, "picker.mjs");
  fs.writeFileSync(probe, fs.readFileSync(PICKER_SRC, "utf8"));
  const parsed = spawnSync(process.execPath, ["--check", probe], { encoding: "utf8", windowsHide: true });
  check("linger-client-picker 按 ESM 解析不过", parsed.status === 0, (parsed.stderr || "").trim());
  const picker = require(probe);
  fs.rmSync(dir, { recursive: true, force: true });
  const rows = picker.lingerClientPickerRows(api.lingerClientEngineGroupedOptions(), "claude");
  check("分组下拉没先画组头", rows[0].type === "group" && rows[0].label === "Cursor");
  check("分组下拉组头数不对", rows.filter((r) => r.type === "group").length === 6);
  const active = rows.filter((r) => r.active);
  check("分组下拉当前项不对", active.length === 1 && active[0].value === "claude");
  const placeholder = rows.find((r) => r.value === "kiro-ide");
  check("Kiro IDE 占位没禁用", !!placeholder && placeholder.disabled === true && placeholder.active === false);
  const kiroRow = picker.lingerClientPickerRows(api.lingerClientEngineGroupedOptions(), "kiro").find((r) => r.value === "kiro");
  check("Kiro CLI 选中时没高亮", !!kiroRow && kiroRow.active === true && kiroRow.disabled === false);
  check("占位当前值也不该高亮",
    !picker.lingerClientPickerRows(api.lingerClientEngineGroupedOptions(), "kiro-ide").some((r) => r.active));
  check("标题栏客户端还在用扁平 BaseSelect",
    !/"客户端", -1\), _0x534225\(_0x38955c/.test(text) && text.includes("onClick: lingerOpenClientEnginePickerFrom"));
  const unreadEntry = picker.lingerClientPickerUnreadOf({ cursor: { count: 2, latestId: "c-2", latestTitle: "修复构建" } }, "cursor");
  check("客户端面板未读摘要没带最新标题",
    unreadEntry.count === 2 && unreadEntry.latestId === "c-2" && unreadEntry.latestTitle === "修复构建");
  const zeroEntry = picker.lingerClientPickerUnreadOf({ cursor: { count: 0, latestId: "c-2", latestTitle: "修复构建" } }, "cursor");
  check("零未读还留着最新会话", zeroEntry.count === 0 && zeroEntry.latestId === "" && zeroEntry.latestTitle === "");
  const unreadSessions = [
    { id: "cur-old", title: "旧 Cursor", lastTs: 100 },
    { id: "cur-new", title: "新 Cursor", messages: [{ id: "m1", role: "assistant", ts: 300 }] },
    { id: "chatgpt-1", platform: "chatgpt", title: "ChatGPT 方案", lastTs: 200 },
    { id: "claude-1", platform: "claude", title: "Claude 排查", lastTs: 400 },
  ];
  const summary = api.lingerClientUnreadSummary(unreadSessions, new Set(["cur-old", "cur-new", "claude-1", "deleted-ghost"]));
  check("跨客户端未读计数或最新会话不对",
    summary.cursor.count === 2 && summary.cursor.latestId === "cur-new" && summary.cursor.latestTitle === "新 Cursor"
      && summary.claude.count === 1 && summary.claude.latestId === "claude-1"
      && summary.chatgpt.count === 0 && summary.chatgpt.latestId === "");
  check("标题栏未读徽标没排除当前客户端",
    api.lingerClientUnreadOthers(summary, "cursor") === 1
      && api.lingerClientUnreadOthers(summary, "chatgpt") === 3
      && api.lingerClientUnreadBadgeText(120) === "99+");
}
{
  const macUi = new Function(
    extract("lingerHostIsMac") + "\n" +
    extract("lingerSendModLabel") + "\n" +
    extract("lingerMacImageType") + "\n" +
    extract("lingerInputIsComposing") + "\n" +
    "return { lingerSendModLabel, lingerMacImageType, lingerInputIsComposing };"
  )();
  check("非 Mac 发送文案仍是 Ctrl", macUi.lingerSendModLabel() === "Ctrl");
  check("非 Mac 不把 tiff 文件名当成图片", macUi.lingerMacImageType("", "a.tiff") === false);
  check("Windows 组字中的 Enter 留给输入法", macUi.lingerInputIsComposing({ isComposing: true, keyCode: 229 }) === true);
  check("Windows 兼容 keyCode 229", macUi.lingerInputIsComposing({ isComposing: false, keyCode: 229 }) === true);
  check("compositionstart 到 compositionend 期间保留输入法按键", macUi.lingerInputIsComposing({ target: { __lingerComposing: true } }) === true);
  const macOn = new Function(
    extract("lingerHostIsMac") + "\n" +
    extract("lingerSendModLabel") + "\n" +
    extract("lingerMacImageType") + "\n" +
    extract("lingerInputIsComposing") + "\n" +
    "lingerHostIsMac = function () { return true; };\n" +
    "return { mod: lingerSendModLabel(), tiff: lingerMacImageType('image/tiff', ''), name: lingerMacImageType('', 'shot.tiff'), composing: lingerInputIsComposing({ isComposing: true, keyCode: 13 }), key: lingerInputIsComposing({ isComposing: false, keyCode: 229 }), plain: lingerInputIsComposing({ isComposing: false, keyCode: 13 }), engines: " +
    "null };"
  )();
  check("Mac 发送文案是 ⌘", macOn.mod === "⌘");
  check("Mac 接受 image/tiff", macOn.tiff === true && macOn.name === true);
  check("Mac 组字中的 Enter 不发送", macOn.composing === true && macOn.key === true && macOn.plain === false);
  const groups = new Function(
    extract("lingerHostIsMac") + "\n" +
    extract("lingerNormalizeGroupKey") + "\n" +
    "const off = lingerNormalizeGroupKey('/private/tmp/Proj');\n" +
    "lingerHostIsMac = function () { return true; };\n" +
    "const on = lingerNormalizeGroupKey('/PRIVATE/tmp/Proj');\n" +
    "const varOn = lingerNormalizeGroupKey('/private/var/log');\n" +
    "return { off, on, varOn };"
  )();
  check("非 Mac 分组键不折 /private", groups.off === "/private/tmp/proj");
  check("Mac 分组键把 /private/tmp 折成 /tmp", groups.on === "/tmp/proj" && groups.varOn === "/var/log");
  const phone = fs.readFileSync(path.join(__dirname, "..", "src-tauri", "src", "mobile", "web", "app.js"), "utf8");
  const phoneStart = phone.indexOf("function lingerMobileEngineOptions()");
  const phoneBody = phone.slice(phoneStart, phone.indexOf("function lingerMobileEngineRowSplit"));
  check("手机引擎列表不再按 Mac UA 藏 ChatGPT",
    phoneBody.includes("return lingerMobileClientVendors()") && !phoneBody.includes("navigator"));
}
check("ChatGPT 客户端被收成 Cursor", api.lingerNormalizeClientEngine("chatgpt") === "chatgpt");
check("Claude 客户端被收成 Cursor", api.lingerNormalizeClientEngine("claude") === "claude");
check("Kiro 客户端被收成 Cursor", api.lingerNormalizeClientEngine("kiro") === "kiro");
check("Antigravity 客户端被收成 Cursor", api.lingerNormalizeClientEngine("antigravity") === "antigravity");
{
  const kiroOwn = { id: "kiro-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee" };
  const kiroExt = { id: "mcp-7-1", extra: { platform: "kiro" } };
  const claudeOwn = { id: "claude-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee" };
  const cursorOne = { id: "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee" };
  const all = [kiroOwn, kiroExt, claudeOwn, cursorOne];
  const ids = (engine) => api.lingerSessionsForClient(all, engine).map((s) => s.id).join();
  check("Kiro 列表没只放 Kiro 会话", ids("kiro") === "kiro-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee,mcp-7-1", ids("kiro"));
  check("Claude 列表混进了 Kiro", ids("claude") === "claude-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee", ids("claude"));
  check("Cursor 列表混进了 Kiro", ids("cursor") === "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee", ids("cursor"));
  check("Kiro 会话不算 ACP 直发", api.lingerSessionIsAcpCli(kiroOwn) && api.lingerSessionIsAcpCli(kiroExt));
  check("Kiro 会话没走直发", api.lingerSessionSendsDirectly(kiroOwn) && api.lingerSessionSendsDirectly(kiroExt));
  check("Kiro 目录读成了 Claude 字段",
    JSON.stringify(api.lingerAcpCatalogRows({ id: "kiro-x", extra: { kiroModes: [{ id: "a" }], claudeModes: [{ id: "b" }] } }, "Modes")) === '[{"id":"a"}]');
  check("Kiro 回复中时输入框没进待发队列", api.lingerComposerShouldQueue(kiroOwn, null, "replying", false) === true);
  check("Kiro 有可投递等待时不该进队列", api.lingerComposerShouldQueue(kiroOwn, { parked: false }, "waitingUser", false) === false);
}
check("客户端默认不该是 Grok", api.lingerIsGrokClient() === false);
api.lingerOnClientEngineChange("grok");
check("选 Grok 没生效", api.lingerIsGrokClient() === true);
api.lingerOnClientEngineChange("cursor");
check("切回 Cursor 没生效", api.lingerIsGrokClient() === false);
api.lingerOnClientEngineChange("nope");
check("未知客户端没被归一", api.lingerIsGrokClient() === false);
{
  // 重试 MCP / 对话退款只属于 Cursor。别的客户端只留桥接模式，
  // 并且不改掉 Cursor 存着的那一档，切回去还得是原来的。
  const savedApp = lingerAppMode.value;
  const savedModeId = lingerModeId.value;
  const savedDn = Dn.value;
  lingerAppMode.value = "refund";
  api.lingerOnClientEngineChange("cursor");
  check("Cursor 下拉该有三档",
    api.lingerAppModeSelectOptions().map((o) => o.value).join() === "mcp,retryMcp,refund");
  check("Cursor 下当前档不该被收成桥接",
    api.lingerCurrentAppMode() && api.lingerCurrentAppMode().id === "refund");
  api.lingerOnClientEngineChange("grok");
  check("Grok 下拉只该剩桥接模式",
    api.lingerAppModeSelectOptions().map((o) => o.value).join() === "mcp");
  check("Grok 下当前档没落到桥接",
    api.lingerCurrentAppMode() && api.lingerCurrentAppMode().id === "mcp");
  check("Grok 下不该摊开退款那几块",
    PANEL_BLOCKS.every((b) => api.lingerBlockOn(b.id) === (b.id === "model")));
  check("Grok 下玩法没被拽回普通", lingerModeId.value === "normal", lingerModeId.value);
  check("Grok 下不该改掉 Cursor 存着的档", lingerAppMode.value === "refund", lingerAppMode.value);
  api.lingerOnAppModeChange("retryMcp");
  check("Grok 下点别的档不该写进去", lingerAppMode.value === "refund", lingerAppMode.value);
  api.lingerOnClientEngineChange("grok-bot");
  check("Grok Bot 下拉只该剩桥接模式",
    api.lingerAppModeSelectOptions().map((o) => o.value).join() === "mcp");
  check("Grok Bot 下当前档没落到桥接",
    api.lingerCurrentAppMode() && api.lingerCurrentAppMode().id === "mcp");
  api.lingerOnClientEngineChange("cursor");
  check("切回 Cursor 该恢复三档",
    api.lingerAppModeSelectOptions().map((o) => o.value).join() === "mcp,retryMcp,refund");
  check("切回 Cursor 没恢复原来的档",
    api.lingerCurrentAppMode() && api.lingerCurrentAppMode().id === "refund");
  check("切回 Cursor 玩法没恢复退款", lingerModeId.value === "refund", lingerModeId.value);
  lingerAppMode.value = savedApp;
  Dn.value = savedDn;
  lingerModeId.value = savedModeId;
  api.lingerOnClientEngineChange("cursor");
  if (lingerAppMode.value === "refund") {
    lingerModeId.value = "refund";
  }
}
{
  const mixed = [
    { id: "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee", title: "cursor" },
    { id: "grok-11111111-2222-3333-4444-555555555555", title: "grok" },
    { id: "mcp-1-2", title: "minted", extra: { platform: "grok" } },
  ];
  check("grok- 前缀没被认成 Grok 会话", api.lingerSessionIsGrok(mixed[1]) === true);
  check("Cursor UUID 不该被认成 Grok 会话", api.lingerSessionIsGrok(mixed[0]) === false);
  check("extra.platform=grok 没被认成 Grok 会话", api.lingerSessionIsGrok(mixed[2]) === true);
  check("Grok 列表不该露出 Cursor 会话",
    api.lingerSessionsForClient(mixed, "grok").map((s) => s.id).join() === mixed[1].id + "," + mixed[2].id);
  check("Cursor 列表不该露出 Grok 会话",
    api.lingerSessionsForClient(mixed, "cursor").map((s) => s.id).join() === mixed[0].id);
  check("Grok 列表不该把 Cursor 会话钉进来",
    api.lingerSessionsForClient(mixed, "grok").some((s) => s.id === mixed[0].id) === false);
}

// 7b-2) 载荷跟着块走：mcp 档一个可选键都不发，退款档全发。
//       漏一个按钮用户看得见；漏一条载荷规则，表现是「界面上看不见却照样扣次数」。
lingerAppMode.value = "mcp";
const mcpExtra = api.lingerBuildExtra({ submit: false });
// mcp 档现在多摊开一块模型，于是也多发它那四个键。不选时它们全是「等于后端默认」的
// 空值（空串 / false / 空数组），所以行为与只发 submit 那时逐字相同。
check("mcp 档发了本不该发的键",
  Object.keys(mcpExtra).join() === "submit,model,maxMode,modelParams,warmupModel",
  Object.keys(mcpExtra).join());
check("mcp 档的 submit 该恒为 true（形状与从前逐字一致）", mcpExtra.submit === true);

lingerAppMode.value = "refund";
const refundExtra = api.lingerBuildExtra({ submit: false });
check("退款档没把 submit 的入参当回事", refundExtra.submit === false);
for (const key of Object.keys(api.lingerPayloadGetters)) {
  check(`退款档下没发 ${key}`, Object.prototype.hasOwnProperty.call(refundExtra, key));
}

// 7b-3) 模型参数：这一组全是「错了也不报错」的地方——参数发错或发漏，Cursor 只会
//       按默认档跑，而「默认档」与「用户选的恰好是默认档」在界面上一模一样。
{
  const maxWas = lingerMaxMode.value;
  const modelWas = lingerModel.value;
  const paramsWas = lingerModelParams.value;
  lingerMaxMode.value = false;
  lingerModel.value = "m1";

  // 一格都没选过：拿到的该是 Cursor 给这个模型定的默认组合，而不是「第一项」。
  lingerModelParams.value = {};
  api.lingerSyncModelParams();
  check("没选过时没落到默认档",
    JSON.stringify(lingerModelParams.value) === JSON.stringify({ effort: "low", fast: "false" }),
    JSON.stringify(lingerModelParams.value));

  // 刚翻的那一位必须留住，否则用户点了看着像没反应。
  lingerModelParams.value = { effort: "max", fast: "false" };
  api.lingerSyncModelParams({ id: "fast", value: "true" });
  check("刚翻的那一位没留住", lingerModelParams.value.fast === "true", JSON.stringify(lingerModelParams.value));
  // 而 max+fast 这个组合表里没有，于是 effort 得被吸附到一个真存在的档上。
  check("吸附出了一个 variants 表里没有的组合",
    lingerModelParams.value.effort !== "max", JSON.stringify(lingerModelParams.value));

  // 发出去的形状：`[{id,value}]`，值一律字符串。布尔转成真 true 会在 Cursor 的
  // variants 表里对不上任何一档，整组参数一起失效。
  const sent = api.lingerModelParamsPayload();
  check("参数载荷不是 [{id,value}] 的形状",
    Array.isArray(sent) && sent.every((p) => typeof p.id === "string" && typeof p.value === "string"),
    JSON.stringify(sent));

  // 切到只有 fast 的模型：上一个模型的 effort 绝不能跟着发过去。带着它，Cursor 在
  // 新模型的表里找不到这一位，会把整组判无效——连 fast 也跟着不生效。
  lingerModel.value = "m2";
  api.lingerSyncModelParams();
  const sent2 = api.lingerModelParamsPayload();
  check("换了模型还在发上一个模型的参数",
    sent2.every((p) => p.id !== "effort"), JSON.stringify(sent2));
  check("换模型后新模型自己的参数没给出来",
    sent2.some((p) => p.id === "fast"), JSON.stringify(sent2));

  // 清单里没有的模型（含「不指定」那一项）= 没有额外旋钮，一格都不发。
  lingerModel.value = "";
  check("清单里查不到的模型不该带出任何参数",
    api.lingerModelParamsPayload().length === 0);
  check("清单里查不到的模型不该有参数定义", api.lingerModelParamDefs("").length === 0);

  const grokChip = api.lingerComposerModelView({
    modelName: "m1",
    maxMode: true,
    params: [{ id: "effort", value: "high" }, { id: "fast", value: "true" }],
  });
  check("芯片该用清单展示名而不是内部 id", grokChip.chip.indexOf("M1 MAX") === 0, grokChip.chip);
  check("芯片不该出现清单里没有的 thinking", grokChip.chip.indexOf("thinking") < 0, grokChip.chip);
  check("芯片该带上这个模型有的 effort / fast",
    grokChip.chip.indexOf("Effort High") >= 0 && grokChip.chip.indexOf("Fast") >= 0, grokChip.chip);
  check("缺模型时芯片该空", api.lingerComposerModelView(null).chip === "");
  check("default 该显示 Auto", api.lingerComposerModelView({ modelName: "default", maxMode: false, params: [] }).chip === "Auto");

  lingerMaxMode.value = maxWas;
  lingerModel.value = modelWas;
  lingerModelParams.value = paramsWas;
}

// 7c) 「哪一档摊开哪几块」已经是后端注册表里的数据了，于是这里从「每加一块手写一条
//     锚点断言」塌成两条对账：闸用的 id 得真存在，注册了的块得真有闸。
//     Node 脚本直接读 Rust 源——仓库有先例（`patch_reads_session_mode_from_the_key_rust_sends`
//     就是 Rust 单测断言注入 JS 的字面量），理由同样是「任一侧改了另一侧不会报错、
//     只会静默失效」。
{
  const codeOnly = text.replace(/^[ \t]*\/\/.*$/gm, "");
  const rust = fs.readFileSync(
    path.join(__dirname, "..", "src-tauri", "src", "modes", "panel.rs"),
    "utf8"
  );

  // 两条正则，缺一不可。只捞常量的话，「声明了常量却没往 blocks() 里加」的半成品
  // 也会被算进来，逼前端为一个不存在的块写闸——而那种情况 Rust 侧单测是绿的
  // （它只遍历 blocks()）。第二条必须先把 blocks() 的函数体切出来：`REFUND_BLOCKS`
  // 那个常量数组里也列着同样几个 BLOCK_…，不切范围会把「被某档引用」当成「已注册」。
  const consts = {};
  for (const m of rust.matchAll(/pub const (BLOCK_\w+): &str = "([^"]+)";/g)) {
    consts[m[1]] = m[2];
  }
  const blocksBody = rust.slice(rust.indexOf("pub fn blocks()"), rust.indexOf("pub fn find_block"));
  const registered = [...blocksBody.matchAll(/id: (BLOCK_\w+),/g)].map((m) => consts[m[1]]);
  check("从 panel.rs 里没捞到块清单，两条正则得跟着新写法重接", registered.length > 0 && registered.every(Boolean));

  // 渲染侧那两条先把 `dr()` 的函数体减掉。**今天这一步是防御性的**：载荷侧走的是
  // `lingerPayloadKeyOn`，与 `lingerBlockOn` 是两个名字，减不减都一样。留着是因为
  // 哪天有人图省事在 `dr()` 里直接用 `lingerBlockOn`，下面那条「每个块都得有闸」
  // 就会被载荷侧的引用顶满——渲染侧漏了闸照样绿，钉子就钉空了。
  const renderOnly = codeOnly.replace(extract("dr"), "");
  const usedInRender = [...renderOnly.matchAll(/lingerBlockOn\("([^"]+)"\)/g)].map((m) => m[1]);
  check("渲染里还有闸没换成 lingerBlockOn", usedInRender.length > 0);
  for (const id of usedInRender) {
    check(`渲染里的闸用了 panel.rs 没有的块 ${id}`, registered.indexOf(id) >= 0);
  }
  for (const id of registered) {
    check(`后端注册了块 ${id}，前端却没有哪一处摊它`, usedInRender.indexOf(id) >= 0);
  }

  // 载荷侧同理：每个 payloadKey 都得有 getter，除了那两个塞不进表的。
  const outside = [...codeOnly.matchAll(/var lingerPayloadKeysOutsideGetters = \[([^\]]*)\]/g)]
    .flatMap((m) => [...m[1].matchAll(/"([^"]+)"/g)].map((x) => x[1]));
  check("找不到 getter 表的豁免名单", outside.length > 0);
  for (const key of Object.keys(api.lingerPayloadGetters).concat(outside)) {
    check(`getter 表里的 ${key} 没有任何一块认领`, PANEL_BLOCKS.some((b) => (b.payloadKeys || []).indexOf(key) >= 0));
  }
  for (const b of PANEL_BLOCKS) {
    for (const key of b.payloadKeys || []) {
      check(
        `后端加了载荷键 ${key}，前端 getter 表里没接`,
        Object.prototype.hasOwnProperty.call(api.lingerPayloadGetters, key) || outside.indexOf(key) >= 0
      );
    }
  }

  // 退款那三处的判据**必须仍然是 modeId，不许换成块**：它们回答的是「这一批实际会不会
  // 去请求主线处理」，而块回答的是「这一格控件摆不摆出来」。换成块，「摊开哪些控件」
  // 就又能改掉「扣不扣次数」了。上面那几条行为断言换成块之后照样是绿的，
  // 所以这里只能钉源码。
  for (const fn of ["lingerRefundBar", "lingerScreenBar"]) {
    check(`${fn} 的判据被换成块了`, extract(fn).indexOf("lingerBlockOn") < 0);
  }
  check("退款设置块的判据被换成块了",
    codeOnly.indexOf("lingerModeId.value === lingerRefundModeId ? lingerRefundBlock({") >= 0);

  // 标题栏下拉的 options 从模块级常量换成了 ref，于是它是动态 prop——
  // dynamicProps 不列上它，block 优化会整个跳过这一位，配置落地时下拉不重画。
  const selectAt = codeOnly.indexOf("options: lingerAppModeSelectOptions()");
  check("找不到标题栏下拉，锚点得重接", selectAt >= 0);
  if (selectAt >= 0) {
    check("下拉的 options 没进 dynamicProps，落地后不会重画",
      codeOnly.slice(selectAt, selectAt + 400).indexOf('["model-value", "options"]') >= 0);
  }

  // 顶上那排两个按钮都得由 `lingerTaskModeOn` 门控。行为断言只证明了那个函数算得对，
  // 证明不了渲染真的问过它——漏掉一个的话，退款档下「重试对话」照样摆着，
  // 而上面那些断言全绿。
  for (const kind of ["normal", "retry"]) {
    check(`顶上那排的 ${kind} 没接 lingerTaskModeOn`,
      codeOnly.indexOf(`lingerTaskModeOn("${kind}")`) >= 0);
  }
  check("只剩一个按钮时没收成一列", codeOnly.indexOf('"ac-mode-switch--single": !!lingerPinnedTaskMode()') >= 0);
}

// 7d) 覆盖样式的特指度。主样式那条是 `.ac-mode-switch[data-v-…]`，带属性选择器算
//     (0,2,0)；`linger-panel.css` 里只写 `.ac-count-presets` 是 (0,1,0)，**无论加载
//     顺序都压不过它**，四列会静默退回两列——真机上第一次看见的那个错乱就有这一条。
//     凡是与 `ac-mode-switch` 叠在同一个元素上的修饰类，选择器都得带上它才追平。
{
  const codeOnly = text.replace(/^[ \t]*\/\/.*$/gm, "");
  const css = fs
    .readFileSync(path.join(__dirname, "..", "frontend", "assets", "linger-panel.css"), "utf8")
    .replace(/\/\*[\s\S]*?\*\//g, "");

  const modifiers = new Set();
  for (const m of codeOnly.matchAll(/_0xfe3be8\(\["ac-mode-switch",\s*"([^"]+)"/g)) modifiers.add(m[1]);
  for (const m of codeOnly.matchAll(/"(ac-mode-switch--[\w-]+)":/g)) modifiers.add(m[1]);
  check("渲染里没找到 ac-mode-switch 的修饰类，锚点得重接", modifiers.size > 0);

  for (const cls of modifiers) {
    // 裸类名起头的规则块（`.foo{` 或 `,\n.foo{`）——这种就是压不过的那一类。
    const bare = new RegExp(`(^|[,}])\\s*\\.${cls}\\s*\\{`, "m").test(css);
    check(`.${cls} 写成了裸类名，压不过 .ac-mode-switch[data-v-…]，覆盖是死的`, !bare);
  }
}

// 7e) 那几块得是 `.ac-config__grid`（竖排栅格）的**直接子节点**。
//     `.ac-field` 是 `display:flex` 的一行——左标签右控件；往里多塞一块就是多挤一列，
//     五块并排互相压字，真机上看到的正是这个。纯排版问题，上面那些行为断言一条都拦不住，
//     只能钉渲染树的形状。
{
  const anchor = '_0x2a5422("div", qa, [';
  const start = text.indexOf(anchor);
  check("找不到 .ac-config__grid，锚点得重接", start >= 0);
  if (start >= 0) {
    // 按括号深度切出这一层的直接子节点：深度 0 上的逗号才是分隔符。
    const children = [];
    let depth = 0;
    let piece = start + anchor.length;
    let quote = null;
    for (let i = piece; i < text.length; i++) {
      const c = text[i];
      if (quote) {
        if (c === "\\") i++;
        else if (c === quote) quote = null;
        continue;
      }
      if (c === '"' || c === "'" || c === "`") quote = c;
      else if ("([{".includes(c)) depth++;
      else if (")}".includes(c)) depth--;
      else if (c === "]" && depth-- === 0) {
        children.push(text.slice(piece, i));
        break;
      } else if (c === "," && depth === 0) {
        children.push(text.slice(piece, i));
        piece = i + 1;
      }
    }
    const gated = children.filter((c) => c.indexOf("lingerBlockOn(") >= 0);
    check(
      "栅格下没有按块摊开的子节点，八成又被塞回 .ac-field 里了",
      gated.length >= 4,
      `栅格直接子节点 ${children.length} 个，带闸的 ${gated.length} 个`
    );
    check(
      ".ac-field 里混进了按块摊开的东西，它是一行，会挤成一排压字",
      (children[0] || "").indexOf("lingerBlockOn(") < 0
    );
  }
}

// 8) 过程镜像面板：四种态各说各的，漂移绝不能退化成空白。
openBlocks = 0;
const mirrorSteps = {
  composerId: "c1",
  totalSteps: 205,
  steps: [
    { bubbleId: "b1", kind: "think", label: "思考", detail: "先看看现有实现", durationMs: 1200 },
    { bubbleId: "b2", kind: "tool", label: "read_file_v2", detail: "a.rs", status: "completed" },
    { bubbleId: "b3", kind: "tool", label: "run_terminal_command_v2", detail: "cargo test", status: null },
    { bubbleId: "b4", kind: "tool", label: "edit_file_v2", detail: "x", status: "error" },
    { bubbleId: "b5", kind: "text", label: "回复", detail: "改好了" },
  ],
};
const mirror = api.lingerMirrorPanel(mirrorSteps);
check("过程面板 block 没配平", openBlocks === 0, `剩 ${openBlocks}`);
const mirrorCls = classesOf(mirror);
for (const need of ["ac-mirror", "ac-mirror__step", "ac-mirror__step--think",
  "ac-mirror__step--ok", "ac-mirror__step--run", "ac-mirror__step--bad"]) {
  check(`过程面板缺 ${need}`, mirrorCls.has(need));
}
check("省略提示没出现", textOf(mirror).includes("更早的 200 步已省略"));
check("思考耗时没显示成秒", textOf(mirror).includes("思考 · 1.2s"));
let mirrorFragments = 0;
walk(mirror, (n) => {
  if (n.tag === FRAGMENT) {
    mirrorFragments++;
    check("过程列表 Fragment 的 patchFlag 不是 128", n.patchFlag === 128, `实际 ${n.patchFlag}`);
  }
});
check("过程列表 Fragment 数量不对", mirrorFragments === 1, `实际 ${mirrorFragments}`);

openBlocks = 0;
const drift = api.lingerMirrorPanel({ composerId: "c1", drift: "读到 5 个气泡但一步都解析不出来" });
check("漂移面板 block 没配平", openBlocks === 0);
check("漂移没被显示出来", classesOf(drift).has("ac-mirror--drift"));
check("漂移文案丢了", textOf(drift).includes("一步都解析不出来"));

check("还没拿到快照时该给一句占位",
  textOf(api.lingerMirrorPanel(null)).includes("正在读取过程"));
check("空步骤该说清是没有过程，不是出错",
  textOf(api.lingerMirrorPanel({ composerId: "c1", steps: [] })).includes("还没有可显示的过程"));
check("读库失败要报出来",
  classesOf(api.lingerMirrorPanel({ composerId: "c1", error: "database is locked" })).has("ac-mirror--drift"));

check("没有 status 的工具该按进行中上色", api.lingerMirrorTone({ kind: "tool" }) === "run");
check("cancelled 该按坏的上色", api.lingerMirrorTone({ kind: "tool", status: "cancelled" }) === "bad");
check("思考不该被当成工具状态", api.lingerMirrorTone({ kind: "think" }) === "think");

// 8b) 订阅生命周期：一路 feed 一次只订一个，切走要退订，失败必须落到面板上；
//     聊天与面板两路互不干扰。
async function checkMirrorToggle() {
  const panel = api.lingerMirrorPanelFeed;
  mirrorBridge.reply = { composerId: "c1", steps: [] };
  await api.lingerMirrorFeedToggle(panel, "c1");
  check("展开该订阅", mirrorBridge.subscribed.join() === "c1@panel", mirrorBridge.subscribed.join());
  check("展开后该记住是哪个", panel.openId.value === "c1");

  mirrorBridge.reply = { composerId: "c2", steps: [] };
  await api.lingerMirrorFeedToggle(panel, "c2");
  check("切到别的任务要把上一个退掉", mirrorBridge.unsubscribed.join() === "c1@panel", mirrorBridge.unsubscribed.join());
  check("同一路同一时刻只该订着一个", panel.openId.value === "c2");

  await api.lingerMirrorFeedToggle(panel, "c2");
  check("再点一次该收起", panel.openId.value === "");
  check("收起要退订", mirrorBridge.unsubscribed.join() === "c1@panel,c2@panel", mirrorBridge.unsubscribed.join());
  check("收起该把快照清掉，免得下次展开先闪一下旧的", panel.snap.value === null);

  // open 是幂等的（聊天自动订阅每次状态变化都会调它）：同 id 再 open 不该重订，
  // 更不能像 toggle 那样「再来一次就收起」。
  mirrorBridge.reply = { composerId: "c1", steps: [] };
  await api.lingerMirrorFeedOpen(panel, "c1");
  mirrorBridge.subscribed.length = 0;
  await api.lingerMirrorFeedOpen(panel, "c1");
  check("open 同一个 id 不该重订也不该收起", mirrorBridge.subscribed.length === 0 && panel.openId.value === "c1", mirrorBridge.subscribed.join());
  await api.lingerMirrorFeedOpen(panel, "");
  check("open 传空该收起", panel.openId.value === "" && panel.snap.value === null);

  // 订阅失败只 console.warn 的话，面板会永远停在「正在读取过程…」，
  // 而那和「这个会话确实还没动静」在界面上一模一样。
  mirrorBridge.reply = new Error("state not managed");
  await api.lingerMirrorFeedToggle(panel, "c3");
  check("订阅失败该落到快照上", panel.snap.value !== null);
  check(
    "订阅失败该报成读不出来，而不是空白",
    classesOf(api.lingerMirrorPanel(panel.snap.value)).has("ac-mirror--drift"),
    JSON.stringify(panel.snap.value)
  );

  // 任务行被删掉时得跟着收。不收的话后端还在每秒查那个 composer，
  // 而界面上已经没有能关掉它的按钮了。
  mirrorBridge.reply = { composerId: "c4", steps: [] };
  await api.lingerMirrorFeedToggle(panel, "c4");
  mirrorBridge.unsubscribed.length = 0;

  api.lingerMirrorFeedForget(panel, "c9");
  check("删掉的是别的任务，不该把开着的这个收了", panel.openId.value === "c4");
  check("删别人不该触发退订", mirrorBridge.unsubscribed.length === 0);

  api.lingerMirrorFeedForget(panel, "c4");
  check("删掉正开着的那个要收起来", panel.openId.value === "");
  check("删掉正开着的那个要退订", mirrorBridge.unsubscribed.join() === "c4@panel");

  // 已经收起来了再删，不该凭空多发一次退订。
  mirrorBridge.unsubscribed.length = 0;
  api.lingerMirrorFeedForget(panel, "c4");
  check("没开着的时候不该发退订", mirrorBridge.unsubscribed.length === 0);

  // 删除全部：不带参数，开着哪个收哪个。
  mirrorBridge.reply = { composerId: "c5", steps: [] };
  await api.lingerMirrorFeedToggle(panel, "c5");
  mirrorBridge.unsubscribed.length = 0;
  api.lingerMirrorFeedForget(panel);
  check("删除全部该把过程面板一起收掉", panel.openId.value === "");
  check("删除全部该退订", mirrorBridge.unsubscribed.join() === "c5@panel");

  // 订阅还在飞的时候用户就切走 / 把任务删了。切走那一下发的退订与这条订阅是两条
  // 异步命令，先到后端的可能是退订——那样订阅活下来，而界面上已经没有能关掉它的
  // 按钮了，后端就一直查那个 composer。落地之后得再补一刀。
  mirrorBridge.unsubscribed.length = 0;
  let land;
  mirrorBridge.reply = new Promise((resolve) => (land = resolve));
  const inFlight = api.lingerMirrorFeedToggle(panel, "c6");
  check("订阅在飞的时候就该先记下开的是谁", panel.openId.value === "c6");
  api.lingerMirrorFeedForget(panel, "c6");
  land({ composerId: "c6", steps: [] });
  await inFlight;
  check(
    "订阅落地时用户已经切走了，必须补一次退订",
    mirrorBridge.unsubscribed.filter((id) => id === "c6@panel").length === 2,
    mirrorBridge.unsubscribed.join()
  );
  check("补退订之后不该把过期快照贴回面板", panel.snap.value === null);

  // 两路互不干扰：聊天订着 c7，批量面板对同一个 c7 开了又收，聊天那份
  // 状态一个字都不能动。共享单例（旧写法）在这里会把聊天的正文表清掉——
  // 界面停在旧快照且无任何报错，正是这次拆 feed 要挡的事故。
  const chat = api.lingerChatMirrorFeed;
  const chatStep = { bubbleId: "b1", kind: "think", label: "思考", detail: "聊天里的", createdAt: "2026-08-12T00:00:00.000Z" };
  mirrorBridge.reply = { composerId: "c7", order: ["b1"], steps: [chatStep], totalSteps: 1 };
  await api.lingerMirrorFeedOpen(chat, "c7");
  await api.lingerMirrorFeedToggle(panel, "c7");
  await api.lingerMirrorFeedToggle(panel, "c7");
  check("面板收起后聊天那路还开着", chat.openId.value === "c7");
  check(
    "面板收起不该动聊天那路的快照与正文",
    chat.snap.value && chat.snap.value.steps.length === 1 && chat.bodies.size === 1,
    JSON.stringify(chat.snap.value)
  );
  check(
    "两路的退订各报各的身份",
    mirrorBridge.unsubscribed.includes("c7@panel") && !mirrorBridge.unsubscribed.includes("c7@chat"),
    mirrorBridge.unsubscribed.join()
  );
  await api.lingerMirrorFeedOpen(chat, "");
}

// 8c) 增量合并：后端只发前端还没有的那几条正文，顺序照 order 摆。
const body = (id, detail) => ({ bubbleId: id, kind: "think", label: "思考", detail, createdAt: "2026-08-12T00:00:01.000Z" });

const mergeFeed = api.lingerMirrorFeedMake("t");
const seeded = api.lingerMirrorFeedMerge(mergeFeed, {
  composerId: "c1", order: ["b1", "b2"],
  steps: [body("b1", "第一步"), body("b2", "第二步")], totalSteps: 2,
});
check("整屏该原样合出来", seeded.steps.map((s) => s.detail).join() === "第一步,第二步",
  JSON.stringify(seeded.steps));
// `_ts` 是与消息按时间交错的依据，merge 时就得盖上，渲染层不再反复 Date.parse。
check("merge 该给每一步盖上毫秒时间戳",
  seeded.steps[0]._ts === Date.parse("2026-08-12T00:00:01.000Z"),
  String(seeded.steps[0]._ts));

const delta = api.lingerMirrorFeedMerge(mergeFeed, {
  composerId: "c1", order: ["b1", "b2", "b3"], steps: [body("b3", "第三步")], totalSteps: 3,
});
check("只带一条正文的增量也要合出整屏", delta && delta.steps.length === 3,
  delta && String(delta.steps.length));
check("已经有的那两条该从缓存里取回来", delta && delta.steps[0].detail === "第一步");
check("新的那条要落在 order 指定的位置", delta && delta.steps[2].detail === "第三步");

// 工具从 loading 改写成 completed 时后端会把同一个 bubbleId 再发一遍，新的要盖掉旧的。
const rewritten = api.lingerMirrorFeedMerge(mergeFeed, {
  composerId: "c1", order: ["b1", "b2", "b3"],
  steps: [{ ...body("b3", "第三步"), kind: "tool", status: "completed" }], totalSteps: 3,
});
check("重发的正文该覆盖旧的那份", rewritten && rewritten.steps[2].status === "completed");

// 漏了一帧：order 里有拿不到正文的 id。少画一步和「这一步还没发生」在界面上一模一样，
// 所以宁可返回 null 让调用方去要整屏，也不能将就着渲染。
check("缺正文时不该将就着少画一步",
  api.lingerMirrorFeedMerge(mergeFeed, { composerId: "c1", order: ["b1", "b9"], steps: [] }) === null);

// 掉出窗口的正文不能一直留着——订一个跑几千步的会话，这张表会只涨不落。
api.lingerMirrorFeedMerge(mergeFeed, { composerId: "c1", order: ["b3"], steps: [], totalSteps: 3 });
check("掉出窗口的正文该清掉", mergeFeed.bodies.size === 1, `实际 ${mergeFeed.bodies.size}`);

// 各建各的 feed，正文表不许共享——共享的话上面那次 retain 会把别路的正文清掉。
check("两个 feed 不该共用一张正文表", api.lingerMirrorFeedMake("a").bodies !== api.lingerMirrorFeedMake("b").bodies);

// 8d) 收推送的分支：整屏没落地之前不认；合不上就去要整屏，且同一时刻只要一份。
async function checkMirrorDelta() {
  const feed = api.lingerMirrorFeedMake("t2");
  mirrorBridge.got.length = 0;
  mirrorBridge.reply = { composerId: "d1", order: ["b1"], steps: [body("b1", "第一步")], totalSteps: 1 };

  api.lingerMirrorFeedPushed(feed, { composerId: "d1", order: ["b1"], steps: [body("b1", "抢跑的")] });
  check("还没订上的时候来的推送不该认", feed.snap.value === null);

  feed.openId.value = "d1";
  api.lingerMirrorFeedPushed(feed, {
    composerId: "d1", seq: 2, order: ["b1"], steps: [body("b1", "直播")], totalSteps: 1
  });
  check("订上但整屏未到：直播正文先记账", feed.bodies.get("b1") && feed.bodies.get("b1").detail === "直播");
  check("整屏未到不该先画面板", feed.snap.value === null);
  feed.openId.value = "";
  feed.bodies.clear();
  feed.seq = 0;
  feed.pendingOrder = null;

  await api.lingerMirrorFeedOpen(feed, "d1");
  check("订阅回来的整屏要合进面板", feed.snap.value.steps[0].detail === "第一步");
  check("整屏落地之后才开始认推送", feed.ready === true);

  api.lingerMirrorFeedPushed(feed, {
    composerId: "d1", order: ["b1", "b2"], steps: [body("b2", "第二步")], totalSteps: 2,
  });
  check("增量该并进面板",
    feed.snap.value.steps.length === 2 && feed.snap.value.steps[1].detail === "第二步",
    JSON.stringify(feed.snap.value.steps));

  api.lingerMirrorFeedPushed(feed, { composerId: "other", order: ["z1"], steps: [body("z1", "别人的")] });
  check("别的会话的推送不该盖过来", feed.snap.value.steps.length === 2);

  mirrorBridge.full = {
    composerId: "d1", order: ["b1", "b2", "b7"],
    steps: [body("b1", "第一步"), body("b2", "第二步"), body("b7", "补上的")], totalSteps: 3,
  };
  api.lingerMirrorFeedPushed(feed, { composerId: "d1", order: ["b1", "b2", "b7"], steps: [], totalSteps: 3 });
  check("合不上就该去要一份整屏", mirrorBridge.got.join() === "d1", mirrorBridge.got.join());
  api.lingerMirrorFeedPushed(feed, { composerId: "d1", order: ["b1", "b2", "b8"], steps: [], totalSteps: 4 });
  check("重取还在飞的时候不该再要一份", mirrorBridge.got.length === 1, String(mirrorBridge.got.length));

  await new Promise((resolve) => setTimeout(resolve, 0));
  check("整屏回来要把面板补齐",
    feed.snap.value.steps.length === 3 && feed.snap.value.steps[2].detail === "补上的",
    JSON.stringify(feed.snap.value.steps));

  mirrorBridge.reply = { composerId: "d2", order: [], steps: [], totalSteps: 0 };
  await api.lingerMirrorFeedOpen(feed, "d2");
  check("切走要把正文缓存清掉，不然下一个会话会捡到上一个的正文",
    feed.bodies.size === 0, `实际 ${feed.bodies.size}`);
}

// 8e) 面板得是自己的组件：任务列表的渲染一旦读了快照 ref，快照每变一次
//     （活跃会话 250 ms 一次）整张列表就重渲染一遍，批量跑时那是 50 行带 tooltip 的行。
api.lingerMirrorPanelFeed.snap.value = { composerId: "d1", steps: [body("b1", "第一步")], totalSteps: 1 };
openBlocks = 0;
check("面板组件的渲染函数该读得到面板那路的快照",
  classesOf(api.lingerMirrorViewRender()).has("ac-mirror"));
check("面板组件渲染时 block 没配平", openBlocks === 0, `剩 ${openBlocks}`);
api.lingerMirrorPanelFeed.snap.value = null;
{
  // 整行注释里提到这个名字不算「读它」，先把整行注释摘掉再找。
  const codeOnly = text.replace(/^[ \t]*\/\/.*$/gm, "");
  const rowRender = codeOnly.indexOf("ac-log-item--");
  check("找不到任务行的渲染，锚点得跟着新符号重接", rowRender >= 0);
  check(
    "任务列表的渲染里又读起了镜像快照——快照每变一次整张列表都会重渲染",
    rowRender >= 0 &&
      codeOnly.indexOf("lingerMirrorPanelFeed.snap", rowRender) < 0 &&
      codeOnly.indexOf("lingerChatMirrorFeed.snap", rowRender) < 0
  );
}

// 8e2) 步骤分形态展现：图标、可展开行、三形态展开体（差异 / 终端 / 引文）。
{
  // 图标按内容类别给；认不出的给扳手；图标是叠加在状态点旁的辅助，不替换点。
  check("修改类图标不对", api.lingerMirrorKindIcon({ kind: "tool", label: "edit_file_v2" }) === "bx-edit-alt");
  check("终端图标不对", api.lingerMirrorKindIcon({ kind: "tool", label: "run_terminal_command_v2" }) === "bx-terminal");
  check("思考图标不对", api.lingerMirrorKindIcon({ kind: "think" }) === "bx-bulb");
  const thoughtBusy = api.lingerChatMirrorStepRow({ bubbleId: "t1", kind: "think", label: "思考", detail: "" }, true, "cx");
  check("进行中的思考没写成「正在思考」", textOf(thoughtBusy).includes("正在思考"));
  check("思考行还在画工具那种状态点", !classesOf(thoughtBusy).has("linger-ui-mirror__dot"));
  const thoughtDone = api.lingerChatMirrorStepRow({
    bubbleId: "t2", kind: "think", label: "思考", detail: "先看看现有实现", durationMs: 1200,
  }, false, "cx");
  check("想完的思考没带时长", textOf(thoughtDone).includes("思考 · 1.2s"));
  check("想完的思考把正文挤没了", textOf(thoughtDone).includes("先看看现有实现"));
  for (let pass = 0; pass < 3; pass++) {
    for (const [id, detail] of [["parallelA", "检查公开摘要的完整句子，包含末尾甲。"], ["parallelB", "核对另外一段公开摘要，包含末尾乙。"]]) {
      const row = api.lingerChatMirrorStepRow({ bubbleId: id, kind: "think", label: "思考摘要", detail, live: true }, true, "cx");
      check("多段思考反复渲染必须立即保留完整摘要 " + id, textOf(row).includes(detail), textOf(row));
    }
  }
  check("空稿起手应露出首字", api.lingerMirrorRevealNext("", "先看看现有实现") === "先");
  check("短稿起手一次给完", api.lingerMirrorRevealNext("", "先看") === "先看");
  check("前缀增长每次只吐一点", api.lingerMirrorRevealNext("先看", "先看看现有实现") === "先看看");
  check("已经对齐就别再动", api.lingerMirrorRevealNext("先看看", "先看看") === "先看看");
  check("不是前缀要立刻对齐", api.lingerMirrorRevealNext("旧的", "新的一段") === "新的一段");
  api.lingerMirrorReveal.id = "";
  api.lingerMirrorReveal.shown = "";
  api.lingerMirrorReveal.target = "";
  api.lingerMirrorReveal.raf = 0;
  api.lingerChatMirrorStepRow({
    bubbleId: "revThink", kind: "text", label: "回复", detail: "先看看现有实现再改滚动", live: true,
  }, true, "cx");
  const revShown = api.lingerMirrorReveal.shown;
  api.lingerChatMirrorStepRow({
    bubbleId: "revTool", kind: "tool", label: "read_file", status: "loading", detail: "a.js",
  }, true, "cx");
  check("旁边的工具行不把正在吐的回复清掉",
    api.lingerMirrorReveal.id === "revThink" && api.lingerMirrorReveal.shown === revShown && revShown.length > 0,
    api.lingerMirrorReveal);
  api.lingerMirrorRevealPump();
  check("回复接着往下吐，不从首字重来",
    api.lingerMirrorReveal.shown.length > revShown.length && api.lingerMirrorReveal.shown.indexOf(revShown) === 0,
    api.lingerMirrorReveal.shown);
  api.lingerChatMirrorStepRow({
    bubbleId: "revThink", kind: "text", label: "回复", detail: "先看看现有实现再改滚动", live: false,
  }, false, "cx");
  check("这段回复落定才收打字机", api.lingerMirrorReveal.id === "" && api.lingerMirrorReveal.shown === "");
  check("参数和结果没拆开", api.lingerMirrorSplitDetail("frontend/index.html\n→ 共 36 行").head === "frontend/index.html"
    && api.lingerMirrorSplitDetail("frontend/index.html\n→ 共 36 行").tail === "共 36 行");
  check("没有结果时不该硬拆", api.lingerMirrorSplitDetail("b.rs").head === "b.rs"
    && api.lingerMirrorSplitDetail("b.rs").tail === "");
  const stacked = api.lingerChatMirrorStepRow({
    bubbleId: "st1", kind: "tool", label: "custom_lookup", status: "completed",
    detail: "**/* , release/build\n→ 命中 0 个文件",
  }, false, "cx");
  check("工具行没把结果拆成单独一行", classesOf(stacked).has("linger-ui-mirror__result")
    && textOf(stacked).includes("→命中 0 个文件"));
  check("工具行把参数挤进了结果槽", classesOf(stacked).has("linger-ui-mirror__detail")
    && textOf(stacked).includes("release/build"));
  check("MCP 工具该给插头", api.lingerMirrorKindIcon({ kind: "tool", label: "mcp-linger-wait_for_user_input" }) === "bx-plug");
  check("没见过的工具该给扳手", api.lingerMirrorKindIcon({ kind: "tool", label: "brand_new_tool" }) === "bx-wrench");
  check("正文与用户不该有图标",
    api.lingerMirrorKindIcon({ kind: "text" }) === "" && api.lingerMirrorKindIcon({ kind: "user" }) === "");

  const expandable = { bubbleId: "e1", kind: "tool", label: "edit_file_v2", detail: "a.rs", expandable: true };
  const row = api.lingerChatMirrorStepRow(expandable, false, "cx");
  check("可展开的行没挂手型类", classesOf(row).has("linger-ui-mirror__step--expandable"));
  check("可展开的行没报 aria-expanded", row.props["aria-expanded"] === "false");
  check("可展开的行没给键盘入口", typeof row.props.onKeydown === "function" && row.props.tabindex === 0);
  check("行内没画图标", classesOf(row).has("linger-ui-mirror__icon"));

  const plain = api.lingerChatMirrorStepRow({ bubbleId: "e2", kind: "tool", label: "custom_lookup", detail: "b.rs" }, false, "cx");
  check("不可展开的行也挂了手型", !classesOf(plain).has("linger-ui-mirror__step--expandable") && plain.props.onClick == null);
  // 后端说 expandable 但这条渲染没拿到 composerId（理论上不会）：点了也取不了数，不亮。
  const noCid = api.lingerChatMirrorStepRow(expandable, false, "");
  check("没有 composerId 还亮展开", !classesOf(noCid).has("linger-ui-mirror__step--expandable"));

  // 三形态展开体。
  const diff = api.lingerMirrorExpandedRender({
    kind: "diff",
    lines: [{ t: "+", n: 1, s: "  新的一行" }, { t: "-", n: 2, s: "旧的一行" }],
    total: 2,
    truncated: false,
  });
  check("差异块类名不对", classesOf(diff).has("linger-ui-mirror__diffview"));
  check("加行没标绿", classesOf(diff).has("linger-ui-mirror__diffline--add"));
  check("减行没标红", classesOf(diff).has("linger-ui-mirror__diffline--del"));
  check("行号槽丢了", classesOf(diff).has("linger-ui-mirror__diffno"));
  check("差异行把缩进吃了", textOf(diff).includes("  新的一行"));
  check("差异截断没说明还有多少行",
    textOf(api.lingerMirrorExpandedRender({ kind: "diff", lines: [{ t: "+", n: 1, s: "x" }], total: 300, truncated: true }))
      .includes("共 300 行"));

  const term = api.lingerMirrorExpandedRender({ kind: "term", command: "cargo test", output: "一\n二", exitCode: 101, truncated: false });
  check("终端块类名不对", classesOf(term).has("linger-ui-mirror__term"));
  check("展开命令没按 shell 文件格式显示", classesOf(term).has("linger-ui-mirror__shell") && textOf(term).includes("Shell (.sh)") && textOf(term).includes("cargo"));
  check("非零退出码没报", textOf(term).includes("退出码 101"));
  check("零退出码不该报",
    !textOf(api.lingerMirrorExpandedRender({ kind: "term", command: "x", output: "y", exitCode: 0 })).includes("退出码"));
  check("旧终端截断标记未提示",
    textOf(api.lingerMirrorExpandedRender({ kind: "term", command: "x", output: "y", truncated: true })).includes("输出已截断"));
  const commandCut = textOf(api.lingerMirrorExpandedRender({ kind: "term", command: "x", output: "y", truncated: true, commandTruncated: true, outputTruncated: false }));
  check("命令截断未提示", commandCut.includes("命令已截断"));
  check("只有命令截断却误报输出截断", !commandCut.includes("输出已截断"));
  const bothCut = textOf(api.lingerMirrorExpandedRender({ kind: "term", command: "x", output: "y", truncated: true, commandTruncated: true, outputTruncated: true }));
  check("命令和输出同时截断的提示不全", bothCut.includes("命令已截断") && bothCut.includes("输出已截断"));

  const quote = api.lingerMirrorExpandedRender({ kind: "think", text: "很长的思考", truncated: true });
  check("引文块类名不对", classesOf(quote).has("linger-ui-mirror__quote"));
  check("思考截断没说明", textOf(quote).includes("已截断"));

  // 三种「取不到」与载入中都得有一句话——空白会被读成「这一步坏了」。
  check("载入中没给字", textOf(api.lingerMirrorExpandedRender(null)).includes("载入中"));
  check("missing 没明说", textOf(api.lingerMirrorExpandedRender({ kind: "missing" })).includes("不在 Cursor 库里"));
  check("error 没带原因", textOf(api.lingerMirrorExpandedRender({ kind: "error", message: "db locked" })).includes("db locked"));
  check("none 没明说", textOf(api.lingerMirrorExpandedRender({ kind: "none" })).includes("没有更多内容"));

  // 模块状态的声明钉死在源码里（沙箱里那份是抄的字面量，改走了这几条就会红）。
  check("展开态没在源码里声明", text.includes("var lingerMirrorOpenSteps = _0x4467cb(new Set());"));
  check("展开体缓存没在源码里声明", text.includes("var lingerMirrorBodyCache = new Map();"));
  check("缓存上限没钉在 32", text.includes("var LINGER_MIRROR_BODY_CACHE_MAX = 32;"));
  // 两处行渲染都得把 composerId 传进去，不然那条路上的行全部点不开。
  // live busy 走合成流，调用形态是 lingerMirrorLiveThinkStep / _0xnode.step，不再扫 _0xdraw。
  check("live 那路没把 composerId 传给行渲染",
    text.includes("lingerChatMirrorStepRow(lingerMirrorLiveThinkStep(_0xnode), _0xbusy && _0xlastOrig && _0xlastOrig.kind === \"think\", _0xsnap && _0xsnap.composerId)") &&
    text.includes("lingerChatMirrorStepRow(_0xnode.step, _0xbusy && _0xnode.step === _0xlastOrig, _0xsnap && _0xsnap.composerId)"));
  check("历史间隙没把 composerId 传给行渲染",
    text.includes("lingerChatMirrorStepRow(_0xstep, !1, _0xsnap && _0xsnap.composerId)"));

  // 8e3) 分组件：命令走终端块、文件走 chip、搜索走 chip；没 facet 仍走通用行。
  check("行渲染没接上 facet 分派", text.includes("lingerMirrorFacetRender(_0xstep, _0xisOpen, _0xkey, _0xcomposerId)"));
  const termFailed = api.lingerChatMirrorStepRow({
    bubbleId: "tf1", kind: "tool", label: "run_terminal_command_v2", status: "completed",
    detail: "cargo test\n→ 退出码 101 · test result: FAILED",
    facet: { type: "term", command: "cargo test", output: "test result: FAILED", exitCode: 101, rejected: false },
  }, false, "cx");
  check("终端步没画成行内终端块", classesOf(termFailed).has("linger-ui-mirror__term--inline"));
  check("终端块没带 $ 和命令", textOf(termFailed).includes("$ ") && textOf(termFailed).includes("cargo"));
  check("失败命令没报退出码", textOf(termFailed).includes("退出码 101"));
  check("终端步还在走通用灰字行",
    !classesOf(termFailed).has("linger-ui-mirror__detail") && !classesOf(termFailed).has("linger-ui-mirror__result"));

  const termOk = api.lingerChatMirrorStepRow({
    bubbleId: "tok", kind: "tool", label: "run_terminal_command_v2", status: "completed",
    detail: "cargo test\n→ ok",
    facet: { type: "term", command: "cargo test", output: "ok", exitCode: 0, rejected: false },
  }, false, "cx");
  check("零退出码不该写字", !textOf(termOk).includes("退出码"));

  const termRej = api.lingerChatMirrorStepRow({
    bubbleId: "trj", kind: "tool", label: "run_terminal_command_v2", status: "completed",
    detail: "rm -rf /\n→ 已拒绝执行",
    facet: { type: "term", command: "rm -rf /", output: "", exitCode: null, rejected: true },
  }, false, "cx");
  check("拒绝执行没标出来", textOf(termRej).includes("已拒绝执行"));

  const termRun = api.lingerChatMirrorStepRow({
    bubbleId: "trun", kind: "tool", label: "run_terminal_command_v2", status: "loading",
    detail: "npx vitest run a.ts",
    facet: { type: "term", command: "npx vitest run a.ts", output: "", exitCode: null, rejected: false },
  }, false, "cx");
  check("跑着的命令没写运行中", textOf(termRun).includes("运行中…"));
  check("npx 没着色", classesOf(termRun).has("linger-ui-mirror__term-bin") && textOf(termRun).includes("npx"));

  api.lingerMirrorOpenSteps.value = new Set(["cx/tf1"]);
  api.lingerMirrorBodyRemember("cx/tf1", {
    kind: "term", command: "cargo test", output: "一\n二", exitCode: 101, truncated: false,
  });
  const termOpen = api.lingerChatMirrorStepRow({
    bubbleId: "tf1", kind: "tool", label: "run_terminal_command_v2", status: "completed",
    expandable: true,
    detail: "cargo test\n→ 退出码 101 · test result: FAILED",
    facet: { type: "term", command: "cargo test", output: "test result: FAILED", exitCode: 101, rejected: false },
  }, false, "cx");
  let termCmdCount = 0;
  walk(termOpen, (n) => {
    if (n.props && String(n.props.class || "").split(/\s+/).includes("linger-ui-mirror__term-cmd")) termCmdCount++;
  });
  check("点开后命令画了两遍", termCmdCount === 1);
  check("点开后完整输出没出来", textOf(termOpen).includes("二"));
  api.lingerMirrorOpenSteps.value = new Set(["cx/tload"]);
  const termLoading = api.lingerChatMirrorStepRow({
    bubbleId: "tload", kind: "tool", label: "run_terminal_command_v2", status: "completed",
    expandable: true,
    detail: "cargo test",
    facet: { type: "term", command: "cargo test", output: "", exitCode: 0, rejected: false },
  }, false, "cx");
  check("展开体没到时该写载入中", textOf(termLoading).includes("载入中"));
  let chevronClick = null;
  walk(termLoading, (n) => {
    const cls = String((n.props && n.props.class) || "");
    if (cls.includes("linger-ui-mirror__term-chevron") && typeof n.props.onClick === "function") {
      chevronClick = n.props.onClick;
    }
  });
  check("终端箭头没自己接点击", typeof chevronClick === "function");
  check("终端箭头没停冒泡也没 togglestep",
    /linger-ui-mirror__term-chevron[\s\S]{0,400}stopPropagation[\s\S]{0,200}lingerMirrorToggleStep/.test(text));
  api.lingerMirrorOpenSteps.value = new Set();

  const fileRow = api.lingerChatMirrorStepRow({
    bubbleId: "fr1", kind: "tool", label: "read_file_v2", status: "completed",
    detail: "mirror/model.rs · 第 21–40 行\n→ 共 900 行",
    facet: { type: "file", op: "read", path: "mirror/model.rs", range: "第 21–40 行", totalLines: 900 },
  }, false, "cx");
  check("读文件没画成文件块", classesOf(fileRow).has("linger-ui-mirror__filecard--inline") && textOf(fileRow).includes("mirror/model.rs"));
  check("读文件没带行范围", textOf(fileRow).includes("第 21–40 行") && textOf(fileRow).includes("共 900 行"));
  check("读文件路径没挂可打开类", classesOf(fileRow).has("linger-ui-mirror__filecard-path--open"));

  const delRow = api.lingerChatMirrorStepRow({
    bubbleId: "fd1", kind: "tool", label: "delete_file", status: "completed",
    detail: "plans/旧计划.md",
    facet: { type: "file", op: "delete", path: "plans/旧计划.md", range: null, totalLines: null },
  }, false, "cx");
  check("删除文件没挂删除线类", classesOf(delRow).has("linger-ui-mirror__filecard-path--delete"));

  const editRow = api.lingerChatMirrorStepRow({
    bubbleId: "fe1", kind: "tool", label: "edit_file_v2", status: "completed",
    detail: "gateway-shim/httpsHook.ts", added: 29, expandable: true,
    facet: { type: "file", op: "edit", path: "gateway-shim/httpsHook.ts", range: null, totalLines: null },
  }, false, "cx");
  check("改文件的 +N 徽标丢了", classesOf(editRow).has("linger-ui-mirror__diff") && textOf(editRow).includes("+29"));
  check("改文件该提示悬停看改动", textOf(editRow).includes("悬停查看改动") && textOf(editRow).includes("对比改动"));
  check("读文件不该冒充改动悬浮", textOf(fileRow).includes("点击展开查看更多") && textOf(fileRow).includes("预览") && !textOf(fileRow).includes("对比改动"));
  api.lingerMirrorOpenSteps.value = new Set(["cx/fe1"]);
  api.lingerMirrorBodyRemember("cx/fe1", {
    kind: "diff",
    lines: [{ t: "+", n: 1, s: "  新的一行" }],
    total: 1,
    truncated: false,
  });
  const editOpen = api.lingerChatMirrorStepRow({
    bubbleId: "fe1", kind: "tool", label: "edit_file_v2", status: "completed",
    detail: "gateway-shim/httpsHook.ts", added: 29, expandable: true,
    facet: { type: "file", op: "edit", path: "gateway-shim/httpsHook.ts", range: null, totalLines: null },
  }, false, "cx");
  check("点开改文件后路径丢了", classesOf(editOpen).has("linger-ui-mirror__filecard-path") && textOf(editOpen).includes("httpsHook.ts"));
  check("点开改文件没换成差异块", classesOf(editOpen).has("linger-ui-mirror__diffview"));
  check("点开改文件没看到改动正文", textOf(editOpen).includes("  新的一行"));
  check("悬停预览没挂上", text.includes("onMouseenter") && text.includes("lingerMirrorScheduleFileWarm"));
  check("预览行数常量丢了", text.includes("var LINGER_MIRROR_PEEK_LINES = 8;"));
  check("尖括号没转义", api.lingerMirrorHighlightHtml("<a>") === "&lt;a&gt;");
  check("vue 没按 xml 上色", api.lingerMirrorFileLang("A.vue") === "xml");
  check("rs 扩展名丢了", api.lingerMirrorFileLang("src/a.rs") === "rs");
  {
    const taken = api.lingerMirrorTakeLines("a\nb\nc", 2);
    check("预览没只留前几行", taken.shown === 2 && taken.hidden === 1 && taken.text === "a\nb");
  }
  let fileEnter = false;
  walk(fileRow, (n) => {
    const cls = String((n.props && n.props.class) || "");
    if (cls.includes("linger-ui-mirror__filecard--inline") && typeof n.props.onMouseenter === "function") fileEnter = true;
  });
  check("文件块没有悬停预热", fileEnter);
  check("读文件没带格式标", classesOf(fileRow).has("linger-ui-mirror__file-lang") && textOf(fileRow).includes("rs"));
  check("悬停层不在", classesOf(fileRow).has("linger-ui-mirror__file-reveal"));
  let moreClick = false;
  let previewClick = false;
  walk(fileRow, (n) => {
    const cls = String((n.props && n.props.class) || "");
    const parts = cls.split(/\s+/);
    if (parts.includes("linger-ui-mirror__file-more") && typeof n.props.onClick === "function") moreClick = true;
    if (parts.includes("linger-ui-mirror__file-open") && typeof n.props.onClick === "function") previewClick = true;
  });
  check("展开更多没有接点击", moreClick);
  check("预览没有接点击", previewClick);
  api.lingerMirrorOpenSteps.value = new Set();

  const lintRow = api.lingerChatMirrorStepRow({
    bubbleId: "fl1", kind: "tool", label: "read_lints", status: "completed",
    detail: "mirror/model.rs 等 3 处",
    facet: { type: "file", op: "lint", path: "mirror/model.rs", extra: 3, range: null, totalLines: null },
  }, false, "cx");
  check("查错没画成文件块", classesOf(lintRow).has("linger-ui-mirror__filecard--lint") && textOf(lintRow).includes("等 3 处"));

  const grepRow = api.lingerChatMirrorStepRow({
    bubbleId: "sg1", kind: "tool", label: "ripgrep_raw_search", status: "completed",
    detail: "lingerChatMirror · frontend/assets",
    facet: { type: "search", op: "grep", pattern: "lingerChatMirror", scope: "frontend/assets", hits: null, error: null },
  }, false, "cx");
  check("搜索没画成搜索块", classesOf(grepRow).has("linger-ui-mirror__searchcard--inline") && textOf(grepRow).includes("lingerChatMirror"));
  check("搜索没带范围", textOf(grepRow).includes("frontend/assets"));

  const globRow = api.lingerChatMirrorStepRow({
    bubbleId: "sg2", kind: "tool", label: "glob_file_search", status: "completed",
    detail: "*.mjs · workspace/cursor-box\n→ 命中 7 个文件",
    facet: { type: "search", op: "glob", pattern: "*.mjs", scope: "workspace/cursor-box", hits: 7, error: null },
  }, false, "cx");
  check("glob 没命中数", textOf(globRow).includes("命中 7 个文件"));

  const grepBad = api.lingerChatMirrorStepRow({
    bubbleId: "sg3", kind: "tool", label: "ripgrep_raw_search", status: "error",
    detail: "lingerChatMirror\n→ 失败：timed out",
    facet: { type: "search", op: "grep", pattern: "lingerChatMirror", scope: null, hits: null, error: "timed out" },
  }, false, "cx");
  check("grep 失败没标红", classesOf(grepBad).has("linger-ui-mirror__searchcard-meta--bad") && textOf(grepBad).includes("失败："));
  check("文件步展开体还在行外再挂一份",
    text.includes('_0xstep.facet.type === "term" || _0xstep.facet.type === "file"'));
  // 桥那半边：命令调用壳 + 导出。
  const bridgeText = fs.readFileSync(BRIDGE_SRC, "utf8");
  check("桥里没有 mirror_step_body 的调用壳", bridgeText.includes('_0x2d1039("mirror_step_body"'));
  check("lingerMirrorStepBody 没导出", /export \{[^}]*lingerMirrorStepBody/.test(bridgeText));
  check("查看器没走 is_image", text.includes("is_image") && text.includes("read_image_as_data_url"));
  check("查看器没试 createDiffEditor", text.includes("createDiffEditor"));
  check("查看器没拦二进制", text.includes("lingerViewerIsBinaryName") && text.includes("此类型不能当文本打开"));
  const tipSrc = fs.readFileSync(path.join(__dirname, "..", "frontend", "assets", "linger-tooltip.js"), "utf8");
  check("tooltip 不认 data-tip", tipSrc.includes("[data-tip]") && tipSrc.includes("data-tip"));
  const sides = api.lingerMirrorDiffSides([
    { t: "-", n: 1, s: "old" },
    { t: "+", n: 1, s: "new" },
    { t: " ", n: 2, s: "keep" },
  ]);
  check("差异两侧拼错", sides.original === "old\nkeep" && sides.modified === "new\nkeep");
}

// 8f) 标题栏右上角那一格：分享徽标换成了全局模式下拉，那排冗余的窗口控制点由样式收掉。
//     这一格是编译产物里的组件插槽，抽不出来单跑，所以退一步做锚点检查——
//     至少哪天被改回去不会悄无声息。
{
  const css = fs.readFileSync(path.join(__dirname, "..", "frontend", "assets", "linger-panel.css"), "utf8");
  check("标题栏还留着分享徽标", text.indexOf("linger-ui-share-badge") < 0);
  check("标题栏没接上全局模式下拉", text.indexOf("linger-app-mode__select") >= 0);
  check("下拉没绑到有效档", text.indexOf('"model-value": lingerEffectiveAppModeId()') >= 0);
  check("标题栏没接上客户端下拉", text.indexOf("linger-client-engine") >= 0);
  check("客户端下拉没绑 lingerClientEngine",
    text.indexOf("_0x16d010(lingerClientEngineCurrentLabel())") >= 0 && text.indexOf("value: lingerClientEngine.value,") >= 0);
  check("组头加号丢了 Cursor 新建", text.indexOf("lingerCreateGroupSession({") >= 0);
  check("空项目组不只给 Grok",
    text.includes('sessionTypeFilter.value === "all" && !lingerIsGrokBotClient() && !searching && lingerStatusFilter.value !== "unread" && lingerStatusFilter.value !== "waitingUser" && lingerStatusFilter.value !== "replying"')
    && text.indexOf("if (lingerIsGrokClient() && !searching") < 0);
  check("组头加号还在弹新建框", text.indexOf("lingerCreateGrokSession({") >= 0 && text.indexOf("lingerOpenGrokComposeDialog({") < 0);
  check("Claude 组头加号没走 ACP 创建", text.indexOf("lingerCreateAcpSession({") >= 0 && (text.indexOf('engine: "claude"') >= 0 || text.indexOf("engine: lingerAcpEngine") >= 0));
  check("ChatGPT 组头加号走了 Cursor 创建",
    /if \(engine === "chatgpt"\) \{\s*lingerOpenDirectCompose\(window\.lingerOpenChatgptCompose, \{ preferred: path, current: path \}\);\s*return;/.test(text));
  check("空列表没给 ChatGPT 新建", text.indexOf("还没有 ChatGPT 会话") >= 0 && text.indexOf("还没有 Claude 会话") >= 0);
  check("ChatGPT 发送失败没进待发队列", text.indexOf("lingerSessionIsChatgpt(_0xactive)") >= 0 && text.indexOf("这一轮还没准备好") >= 0);
  check("待发队列只冲 Grok", text.indexOf("lingerSessionIsChatgpt(_0xs)") >= 0 && text.indexOf("lingerSessionIsAcpCli(_0xs)") >= 0);
  check("Kiro 组头加号没走 ACP 创建",
    /engine === "kiro" \|\| engine === "claude"[\s\S]*?lingerCreateAcpSession\(\{\s*engine: lingerAcpEngine,/.test(text));
  check("Kiro 空列表新建没开 Kiro 新建页", text.indexOf('engine === "kiro" ? window.lingerOpenKiroCompose : window.lingerOpenClaudeCompose') >= 0
    && text.indexOf("还没有 Kiro 会话") >= 0);
  check("组头新建没带上上次的模型", /lingerCreateGrokSession\(\{\s*cwd:\s*path,\s*workspace:\s*path,\s*model:/.test(text));
  check("模型芯片还在用「模型」占位", text.indexOf('return lingerGrokChip.value || "模型"') < 0);
  check("模型按钮没有读取中的状态", text.includes("lingerGrokModelLoading.value") && text.includes("正在读取…") && text.includes('aria-busy": lingerGrokModelLoading.value'));
  check("底栏新建会话还在直接创建", text.indexOf("function lingerOpenGrokComposeDialog(") >= 0 && text.indexOf("lingerOpenGrokComposeDialog()") >= 0);
  check("Cursor 新建也走同一个弹框",
    text.indexOf("function lingerOpenCursorComposeDialog(") >= 0
      && text.indexOf("lingerOpenCursorComposeDialog()") >= 0
      && text.indexOf("lingerOpenCursorComposeDialog({") < 0);
  const composeSrc = fs.readFileSync(path.join(__dirname, "..", "frontend", "assets", "linger-compose.js"), "utf8");
  check("新建弹框模型还是系统下拉", composeSrc.includes("linger-compose__menu") && composeSrc.indexOf('el("select"') < 0);
  check("Cursor 新建没接到同一个弹框",
    composeSrc.includes("window.lingerOpenCursorCompose")
      && composeSrc.includes('invoke(createCmd, payload)')
      && composeSrc.includes("linger_create_cursor_session")
      && composeSrc.includes('id: "agent", label: "Agent"')
      && composeSrc.includes('id: "chat", label: "Ask"'));
  check(
    "新建弹框项目分组还是整列表",
    composeSrc.includes('aria-label", "项目分组"')
      && composeSrc.includes("function closeProjectMenu(")
      && composeSrc.includes("其他目录…")
      && composeSrc.indexOf("linger-compose__projects") < 0
      && composeSrc.indexOf("linger-compose__pick") < 0
  );
  check(
    "新建第一句发不出图片",
    composeSrc.includes('invoke("submit_reply_payload"')
      && composeSrc.includes("mimeType: img.mimeType")
      && composeSrc.includes("一次最多 8 张图片")
      && composeSrc.indexOf("图片进会话后再发") < 0
      && fs.readFileSync(path.join(__dirname, "..", "frontend", "assets", "linger-compose.css"), "utf8").includes("linger-compose__shots")
  );
  const composeCss = fs.readFileSync(path.join(__dirname, "..", "frontend", "assets", "linger-compose.css"), "utf8");
  check(
    "新建弹框没有铺满窗口的壳",
    /\.linger-compose-overlay\.linger-compose-overlay\s*\{[^}]*position:\s*fixed/.test(composeCss)
      && /\.linger-compose\.linger-modal\s*\{[^}]*background:/.test(composeCss)
      && composeCss.includes("justify-content: center")
  );
  check(
    "新建弹框脚本没挂上",
    fs.existsSync(path.join(__dirname, "..", "frontend", "assets", "linger-compose.js"))
      && fs.readFileSync(path.join(__dirname, "..", "frontend", "index.html"), "utf8").includes("linger-compose.js")
  );
  const readGrokMode = eval("(" + extract("lingerReadGrokMode") + ")");
  check("拍平的 Grok 模式读不到", readGrokMode({ preferredMode: "plan" }) === "plan");
  check("extra 里的 Grok 模式读不到", readGrokMode({ extra: { preferredMode: "auto" } }) === "auto");
  check("空会话的 Grok 模式不该掉回正常", readGrokMode(null) === "bypassPermissions");
  const grokModelApi = new Function(
    extractVar("lingerGrokModelMemory") + "\n"
    + extract("lingerHostIsMac") + "\n"
    + extract("lingerSessionIsGrokBot") + "\n"
    + extract("lingerSessionIsGrok") + "\n"
    + extract("lingerNormalizeGroupKey") + "\n"
    + "const _0x36158c = () => ({});\n" + extract("lingerProjectGroupPath") + "\n"
    + extract("lingerReadGrokModelPref") + "\n"
    + extract("lingerGrokKnownLabel") + "\n"
    + extract("lingerGrokModelChipText") + "\n"
    + extract("lingerDecorateGrokModel") + "\n"
    + extract("lingerReadStoredGrokModel") + "\n"
    + extract("lingerLoadRememberedGrokModel") + "\n"
    + extract("lingerRememberGrokModel") + "\n"
    + extract("lingerInheritGrokModel") + "\n"
    + extract("lingerArmGrokInherit") + "\n"
    + extract("lingerStageGrokCreateModel") + "\n"
    + extract("lingerClearStagedGrokCreateModel") + "\n"
    + extract("lingerClaimStagedGrokModel") + "\n"
    + extract("lingerFrontForSession") + "\n"
    + extract("lingerGrokChipForSession") + "\n"
    + "return { lingerGrokModelMemory, lingerInheritGrokModel, lingerGrokModelChipText, lingerArmGrokInherit, lingerStageGrokCreateModel, lingerClaimStagedGrokModel, lingerFrontForSession, lingerGrokChipForSession, lingerRememberGrokModel };"
  )();
  const inherited = grokModelApi.lingerInheritGrokModel([
    { id: "grok-1", platform: "grok", preferredModel: "grok-4.7", preferredEffort: "high", workspace: "C:/proj" }
  ], "grok-1", "C:/proj");
  check("分组新建没继承当前会话的模型", inherited.model === "grok-4.7" && inherited.modelLabel === "Grok 4.7" && inherited.effort === "high");
  grokModelApi.lingerGrokModelMemory.snapshot = { model: "grok-4.6", effort: "low", modelLabel: "Grok 4.6", effortLabel: "low" };
  const fromSnap = grokModelApi.lingerInheritGrokModel([
    { id: "grok-2", platform: "grok", workspace: "C:/proj" }
  ], "grok-2", "C:/proj");
  check("没有偏好时没沿用上次显示的模型", fromSnap.model === "grok-4.6" && fromSnap.modelLabel === "Grok 4.6" && grokModelApi.lingerGrokModelChipText(fromSnap) === "Grok 4.6 · low");
  check("空模型还显示成「模型」", grokModelApi.lingerGrokModelChipText({ modelLabel: "模型", model: "" }) === "");
  grokModelApi.lingerArmGrokInherit("grok-new", { model: "grok-4.7", effort: "high", modelLabel: "Grok 4.7", effortLabel: "high" });
  check("新建会话在接口回来前没有模型名", grokModelApi.lingerGrokChipForSession(null, "grok-new") === "Grok 4.7 · high");
  grokModelApi.lingerGrokModelMemory.pending = null;
  grokModelApi.lingerStageGrokCreateModel({ model: "grok-4.7", effort: "xhigh", modelLabel: "Grok 4.7", effortLabel: "Extra High" });
  grokModelApi.lingerClaimStagedGrokModel(null, "grok-created");
  check(
    "分组新建在会话进列表前没带上模型",
    grokModelApi.lingerGrokChipForSession(null, "grok-created") === "Grok 4.7 · Extra High"
      && grokModelApi.lingerGrokModelMemory.pendingCreate == null
  );
  const otherFront = { sessionId: "grok-old", requestId: "r-old" };
  const ownFront = { sessionId: "grok-created", requestId: "r-new" };
  check("新建会话还拿着上一条的等待", grokModelApi.lingerFrontForSession(otherFront, "grok-created") == null);
  check("本会话的等待被清掉了", grokModelApi.lingerFrontForSession(ownFront, "grok-created") === ownFront);
  const followupApi = new Function(
    extract("lingerFrontForSession") + "\n"
    + extract("lingerFollowupTexts") + "\n"
    + extract("lingerFollowupsForMessage") + "\n"
    + "return { lingerFollowupsForMessage };"
  )();
  const followSession = {
    id: "s1",
    messages: [
      { id: "u1", role: "user", body: "问" },
      { id: "a1", role: "assistant", body: "答" }
    ]
  };
  check(
    "气泡自己的推荐被当前等待盖掉了",
    followupApi.lingerFollowupsForMessage(
      { id: "a1", role: "assistant", body: "答", followups: ["继续"] },
      followSession,
      { sessionId: "s1", followups: ["别的"] }
    ).join(",") === "继续"
  );
  check(
    "这一轮最后一条没有推荐时没用上当前等待",
    followupApi.lingerFollowupsForMessage(
      { id: "a1", role: "assistant", body: "答" },
      followSession,
      { sessionId: "s1", followups: ["继续", "换个做法"] }
    ).join(",") === "继续,换个做法"
  );
  check(
    "上一轮的气泡借了这一轮的等待",
    followupApi.lingerFollowupsForMessage(
      { id: "a0", role: "assistant", body: "旧" },
      { id: "s1", messages: [{ id: "a0", role: "assistant", body: "旧" }, { id: "u1", role: "user", body: "问" }, { id: "a1", role: "assistant", body: "答" }] },
      { sessionId: "s1", followups: ["继续"] }
    ).join(",") === ""
  );
  check(
    "上一轮气泡上的推荐还在画",
    followupApi.lingerFollowupsForMessage(
      { id: "a0", role: "assistant", body: "旧", followups: ["换方案"] },
      { id: "s1", messages: [{ id: "a0", role: "assistant", body: "旧", followups: ["换方案"] }, { id: "u1", role: "user", body: "问" }, { id: "a1", role: "assistant", body: "答", followups: ["继续"] }] },
      { sessionId: "s1", followups: ["继续"] }
    ).join(",") === ""
  );
  check(
    "别的会话的等待不能填进这条气泡",
    followupApi.lingerFollowupsForMessage(
      { id: "a1", role: "assistant", body: "答" },
      followSession,
      { sessionId: "other", followups: ["继续"] }
    ).join(",") === ""
  );
  check(
    "本轮答复没有推荐时不补固定占位",
    followupApi.lingerFollowupsForMessage(
      { id: "a1", role: "assistant", body: "答" },
      followSession,
      null
    ).join(",") === ""
  );
  check(
    "旧版固定三条不再展示，有具体推荐时正常展示",
    followupApi.lingerFollowupsForMessage(
      { id: "a1", role: "assistant", body: "答", followups: ["继续", "换个做法", "先这样"] },
      followSession,
      null
    ).length === 0 && followupApi.lingerFollowupsForMessage(
      { id: "a1", role: "assistant", body: "答", followups: ["检查本轮参数", "运行回归测试"] },
      followSession,
      null
    ).join(",") === "检查本轮参数,运行回归测试"
  );
  check(
    "进度行挡住了前面的答复",
    followupApi.lingerFollowupsForMessage(
      { id: "a1", role: "assistant", body: "答", followups: ["继续"] },
      {
        id: "s1",
        messages: [
          { id: "u1", role: "user", body: "问" },
          { id: "a1", role: "assistant", body: "答", followups: ["继续"] },
          { id: "p1", role: "assistant", body: "⏳ 还在" }
        ]
      },
      null
    ).join(",") === "继续"
      && followupApi.lingerFollowupsForMessage(
        { id: "p1", role: "assistant", body: "⏳ 还在" },
        {
          id: "s1",
          messages: [
            { id: "u1", role: "user", body: "问" },
            { id: "a1", role: "assistant", body: "答" },
            { id: "p1", role: "assistant", body: "⏳ 还在" }
          ]
        },
        null
      ).join(",") === ""
  );
  check(
    "进度行上的推荐被换成了默认",
    followupApi.lingerFollowupsForMessage(
      { id: "a1", role: "assistant", body: "答" },
      {
        id: "s1",
        messages: [
          { id: "u1", role: "user", body: "问" },
          { id: "a1", role: "assistant", body: "答" },
          { id: "p1", role: "assistant", body: "⏳ 还在", followups: ["自定义"] }
        ]
      },
      { sessionId: "s1", followups: ["继续", "换个做法", "先这样"] }
    ).join(",") === "自定义"
  );
  check(
    "只有进度行时画出了推荐",
    followupApi.lingerFollowupsForMessage(
      { id: "p1", role: "assistant", body: "⏳ 还在" },
      { id: "s1", messages: [{ id: "u1", role: "user", body: "问" }, { id: "p1", role: "assistant", body: "⏳ 还在" }] },
      { sessionId: "s1", requestId: "r1", followups: [] }
    ).join(",") === ""
  );
  check(
    "气泡上的推荐没走同一份",
    text.includes("lingerFollowupsForMessage(_0x21cfc1.message, _0x36158c().active_session, _0x36158c().front)")
  );
  check(
    "分组新建没先放下要继承的模型",
    text.indexOf("lingerStageGrokCreateModel(lingerInherited)") >= 0
      && text.indexOf("lingerStageGrokCreateModel(lingerInherited)") < text.indexOf("await lingerCreateGrokSession({")
  );
  check("Grok 模型菜单还是原生下拉", text.includes('class: "linger-ui-composer__model-list"') && text.includes("model: _0xid"));
  {
    const picked = new Function(`${extract("lingerGrokShownName")}\n${extract("lingerGrokModelMarked")}\n${extract("lingerGrokEffortMarked")}\nreturn { lingerGrokModelMarked, lingerGrokEffortMarked };`)();
    const modelMarked = picked.lingerGrokModelMarked;
    const effortMarked = picked.lingerGrokEffortMarked;
    const drifted = {
      model: "grok-4.6",
      modelLabel: "Grok 4.7 Fast",
      effort: "high",
      effortLabel: "xhigh"
    };
    const rows = [
      { id: "grok-4.7", label: "Grok 4.7" },
      { id: "grok-4.7-build-fast", label: "Grok 4.7 Fast" },
      { id: "grok-4.6", label: "Grok 4.6" }
    ];
    check(
      "模型菜单选中跟芯片文案对齐",
      modelMarked(drifted, rows[1]) === true
        && modelMarked(drifted, rows[2]) === false
        && effortMarked(drifted, { id: "xhigh", label: "xhigh" }) === true
        && effortMarked(drifted, { id: "high", label: "high" }) === false
        && modelMarked({ model: "grok-4.7", modelLabel: "Grok 4.7" }, rows[0]) === true
        && modelMarked({ model: "grok-4.7" }, rows[0]) === true
        && modelMarked({ model: "grok-4.7", modelLabel: "Grok 4.7" }, rows[1]) === false
    );
  }
  check(
    "模型菜单选中样式和悬停分开",
    css.includes(".linger-ui-composer__model-pop .linger-ui-composer__mode-item.is-active::after")
      && text.includes("lingerGrokModelMarked(lingerGrokModelState.value, _0xm)")
      && text.includes("lingerGrokEffortMarked(lingerGrokModelState.value, _0xv)")
      && (text.match(/\["class", "aria-selected", "onClick"(?:, "disabled")?\]/g) || []).length >= 2
  );
  check(
    "发送后会把模式更新吞掉",
    fs.readFileSync(path.join(__dirname, "..", "frontend", "assets", "sessionStore-CmvC1bsE.js"), "utf8").includes("['preferredMode']")
      && fs.readFileSync(path.join(__dirname, "..", "frontend", "assets", "sessionStore-CmvC1bsE.js"), "utf8").includes("['preferredModel']")
      && fs.readFileSync(path.join(__dirname, "..", "frontend", "assets", "sessionStore-CmvC1bsE.js"), "utf8").includes("['preferredEffort']")
  );
  check("标题栏还绑着产品档下拉", text.indexOf("options: lingerProductModeSelectOptions()") < 0);
  check("批量面板还留着功能档下拉", text.indexOf("linger-feature-mode") < 0);
  check(
    "样式没把那排窗口控制点收掉",
    /\.linger-ui-titlebar__window-controls\s*\{[^}]*display:\s*none/.test(css)
  );
  check("标题栏没收成环境总状态", text.indexOf("linger-env-status") >= 0);
  check("环境清单行锚点丢了", text.indexOf("linger-env-status__row") >= 0);
  check("环境汇总函数锚点丢了", text.indexOf("function lingerEnvSummaryOf(") >= 0);
  check("输入栏模型芯片 class 丢了", text.indexOf("linger-ui-composer__model") >= 0);
  check("输入栏模型芯片样式丢了", css.indexOf(".linger-ui-composer__model") >= 0);
  check("环境总状态样式丢了", css.indexOf(".linger-env-status__menu") >= 0);
  check(
    "标题栏还并排四颗准备工作芯片",
    text.indexOf('_0x2a5422("span", null, "Bridge")') < 0
  );
}

{
  const short = eval("(" + extract("lingerEnvShortStatus") + ")");
  const summary = eval("(" + extract("lingerEnvSummaryOf") + ")");
  const forClient = eval("(" + extract("lingerEnvItemsForClient") + ")");
  const cursorFailures = [{id:"bridge",tone:"ok"},{id:"rules",tone:"error"},{id:"mcp",tone:"error"},{id:"patch",tone:"warn"}];
  for (const engine of ["chatgpt","grok","grok-bot","claude","kiro","antigravity"]) {
    const scoped = forClient(engine, cursorFailures);
    check(engine + " 不应计入 Cursor 专属配置错误", scoped.length === 0 && summary(scoped).problemCount === 0);
    check(engine + " 全局 Bridge 不代表当前客户端连接", summary(forClient(engine,[{id:"bridge",tone:"error"}])).problemCount === 0);
  }
  check("Cursor 配置错误仍须保留", summary(forClient("cursor",cursorFailures)).problemCount === 3);
  const portRow = eval("(" + extract("lingerPortClaimRow") + ")");
  const occupied = portRow(false, { port: 61112, pid: 64384, alive: true });
  const abandoned = portRow(false, { alive: false });
  const owned = portRow(true, null);
  check("没抢到端口要出现在 Cursor 环境里", occupied.tone === "error" && occupied.actionable === false && occupied.detail.includes("61112") && occupied.detail.includes("64384") && summary(forClient("cursor", [occupied])).problemCount === 1);
  check("端口主人离开后改口，仍然不提供修复按钮", abandoned.short === "MCP 端口没有主人" && abandoned.detail.includes("重新打开本窗口") && abandoned.actionable === false);
  check("已经拿到端口不算环境问题", owned.tone === "ok" && summary(forClient("cursor", [owned])).problemCount === 0);
  check("别的客户端不显示 MCP 端口", summary(forClient("grok", [occupied])).problemCount === 0 && summary(forClient("chatgpt", [occupied])).problemCount === 0);
  check("短状态没剥掉前缀", short("❌ 状态：MCP 未就绪") === "MCP 未就绪");
  const allOk = summary([
    { tone: "ok" }, { tone: "idle" }, { tone: "ok" }, { tone: "ok" }
  ]);
  check("闲聊规则被算进问题数", allOk.problemCount === 0 && allOk.tone === "ok" && !allOk.visible && allOk.items.length === 0);
  const mixed = summary([
    { tone: "ok" }, { tone: "error" }, { tone: "warn" }, { tone: "loading" }
  ]);
  check("只显示待处理问题，检测不覆盖故障", mixed.tone === "error" && mixed.problemCount === 2 && mixed.items.length === 2 && mixed.label === "需处理 · 2");
}

{
  check("复制消息走带图剪贴板", text.includes("lingerCopyMessageToClipboard(_0x1821f1.message.body)")
    && text.includes("function lingerCopyMessageToClipboard(")
    && text.indexOf("navigator.clipboard.writeText(_l(_0x1821f1.message.body))") < 0);
  check("粘贴 HTML 图放得下气泡里的 data URL", text.includes("if (_0x1d0a6f.length < 100000000)"));
  const copyApi = new Function(
    ["il", "Jc", "_l", "lingerNormalizeImageUris", "lingerResolveCopyImageSrc", "lingerCollectMessageImages", "lingerMessageCopyHtml", "lingerMessageCopyPayload"]
      .map((name) => extract(name))
      .join("\n") + "\nreturn { lingerCollectMessageImages, lingerMessageCopyHtml, lingerMessageCopyPayload };"
  )();
  const copied = copyApi.lingerMessageCopyPayload("hello ![shot.png](data:image/png;base64,QUJD)\n\n看这张");
  check("带图消息纯文本剥掉 base64", copied.plain.includes("hello") && copied.plain.includes("看这张") && !copied.plain.includes("QUJD"), copied.plain);
  check("带图消息 HTML 留下 data URL 图", copied.images.length === 1 && copied.images[0].src === "data:image/png;base64,QUJD"
    && copied.html.includes('<img src="data:image/png;base64,QUJD"'), copied);
  const onlyImg = copyApi.lingerMessageCopyPayload("![x](data:image/png;base64,AAA)");
  check("只有图也能复制", onlyImg.images.length === 1 && onlyImg.html.includes("data:image/png;base64,AAA"));
  const noImg = copyApi.lingerMessageCopyPayload("纯文字");
  check("没图时 HTML 就是转义正文", noImg.images.length === 0 && noImg.plain === "纯文字" && noImg.html === "纯文字");
}

// 8g) 侧栏按项目分组。这一组全查 `lingerBuildGroups` 的输出而不是渲染树——
//     分组逻辑刻意整块留在模块级纯函数里，渲染层只多包一层 Fragment，
//     正是为了让它能在这里被真调一遍（也为了跟别人改同一段 v-for 时不打架）。
{
  const S = (id, workspace, pinned, workspace_source) => ({
    id, title: id, workspace: workspace ?? null, pinned: !!pinned,
    ...(workspace_source ? { workspace_source } : {}),
  });
  const keysOf = (groups) => groups.map((g) => g.key).join(" | ");
  const namesOf = (groups) => groups.map((g) => g.name).join(" | ");

  // 键名是持久化契约：改掉它 = 所有人的折叠态静默清零，而界面上看不出任何异常。
  check(
    "折叠态的 localStorage 键被改了，存量用户的折叠态会静默丢失",
    text.indexOf('var lingerGroupCollapsedStorageKey = "linger.sidebar.groupCollapsed.v1";') >= 0
  );
  check(
    "分组顺序的 localStorage 键被改了，存量用户的拖序会静默丢失",
    text.indexOf('var lingerGroupOrderStorageKey = "linger.sidebar.groupOrder.v1";') >= 0
  );
  check(
    "工作区章的 localStorage 键被改了，重启后分组会退回未归类",
    text.indexOf('var lingerWorkspaceStampStorageKey = "linger.sidebar.workspaceStamp.v1";') >= 0
  );

  // 归一：`bridge_cwd` 不走后端那个 normalize_path，反斜杠 / 盘符大小写 / 尾斜杠
  // 三样都可能与盖进 sessions.json 的那份对不上。对不上就会分成两个组，
  // 而两个组各叫同一个名字，用户根本看不出发生了什么。
  check("反斜杠没归一", api.lingerNormalizeGroupKey("C:\\lcc\\workspace\\linger") === "c:/lcc/workspace/linger");
  check("盘符大小写没归一", api.lingerNormalizeGroupKey("C:/Lcc/Linger") === api.lingerNormalizeGroupKey("c:/lcc/linger"));
  check("尾部斜杠没剥掉", api.lingerNormalizeGroupKey("C:/lcc/linger/") === "c:/lcc/linger");
  check("\\\\?\\ 前缀没剥掉", api.lingerNormalizeGroupKey("\\\\?\\C:\\lcc\\linger") === "c:/lcc/linger");
  check("没盖过章该还回空串", api.lingerNormalizeGroupKey(null) === "" && api.lingerNormalizeGroupKey("  ") === "");
  check("组名没取最后一段", api.lingerGroupDisplayName("C:/lcc/workspace/empty/linger") === "linger");
  check("盘符根没有最后一段，该退回整串", api.lingerGroupDisplayName("C:/") === "C:");

  // 排序：当前项目恒最前、「未归类」恒最后、其余按组名字母序。
  const cwd = "C:\\lcc\\workspace\\empty\\linger";
  const mixed = [
    S("a", "C:/lcc/workspace/zeta"),
    S("b", null),
    S("c", "C:/lcc/workspace/empty/linger"),
    S("d", "C:/lcc/workspace/alpha"),
    S("e", null),
  ];
  const groups = api.lingerBuildGroups(mixed, cwd, new Set(), false);
  check("分组数不对", groups.length === 4, keysOf(groups));
  check("当前项目的组没排最前", groups[0].current === true && groups[0].name === "linger", namesOf(groups));
  check("「未归类」没恒排最后", groups[groups.length - 1].key === "__ungrouped__", namesOf(groups));
  check("中间几组没按组名字母序", namesOf(groups) === "linger | alpha | zeta | 未归类", namesOf(groups));
  check("「未归类」的组名不对", groups[3].name === "未归类");
  check("组头 title 里没挂完整路径", String(groups[0].hint).indexOf("C:/lcc/workspace/empty/linger") === 0, groups[0].hint);
  check("组头没说明可以拖动排序", String(groups[0].hint).includes("拖动组头可调整分组顺序"), groups[0].hint);

  const custom = api.lingerBuildGroups(mixed, cwd, new Set(), false, [
    "c:/lcc/workspace/zeta",
    "c:/lcc/workspace/empty/linger",
    "__ungrouped__",
    "c:/lcc/workspace/alpha",
  ]);
  check("自定义序没盖过默认序", namesOf(custom) === "zeta | linger | 未归类 | alpha", namesOf(custom));
  const onlyAlpha = api.lingerBuildGroups(mixed, cwd, new Set(), false, ["c:/lcc/workspace/alpha"]);
  check("只钉一组时其余没走默认序", namesOf(onlyAlpha) === "alpha | linger | zeta | 未归类", namesOf(onlyAlpha));
  const withNew = api.lingerBuildGroups(
    mixed.concat(S("f", "C:/lcc/workspace/beta")),
    cwd, new Set(), false,
    ["c:/lcc/workspace/zeta", "c:/lcc/workspace/empty/linger", "__ungrouped__", "c:/lcc/workspace/alpha"],
  );
  check("没见过的新组没插在未归类前", namesOf(withNew) === "zeta | linger | beta | 未归类 | alpha", namesOf(withNew));
  check("组键重排 bottom 插错位",
    api.lingerReorderGroupKeys(["a", "b", "c"], "a", "c", "bottom").join() === "b,c,a");
  check("组键重排 top 插错位",
    api.lingerReorderGroupKeys(["a", "b", "c"], "c", "a", "top").join() === "c,a,b");
  check("组序坏 JSON 没被兜住", api.lingerParseGroupOrder("{oops").length === 0);
  check("组序不是数组的值没被兜住", api.lingerParseGroupOrder('{"a":1}').length === 0);
  check("组序数组里的非字符串没被滤掉", api.lingerParseGroupOrder('["a",1,null,"b"]').join() === "a,b");

  // 大小写不同的同一个项目必须并成一组，否则同名的两个组会并排杵着。
  const cased = api.lingerBuildGroups(
    [S("a", "C:/lcc/Linger"), S("b", "c:/lcc/linger")], "", new Set(), false);
  check("同一路径的大小写差异被分成了两组", cased.length === 1, keysOf(cased));
  check("并组后计数不对", cased[0].count === 2, String(cased[0].count));

  // 置顶与普通会话分别按最近消息倒序，覆盖旧后端拖序。
  const pinned = api.lingerBuildGroups(
    [S("n1", "C:/p"), S("p1", "C:/p", true), S("n2", "C:/p"), S("p2", "C:/p", true)]
      .map((session, i) => ({ ...session, messages: [{ ts: i + 1 }] })),
    "", new Set(), false);
  check("置顶或普通会话没按最近消息倒序",
    pinned[0].sessions.map((s) => s.id).join() === "p2,p1,n2,n1",
    pinned[0].sessions.map((s) => s.id).join());
  const searchRecent = api.lingerBuildGroups(pinned[0].sessions.slice().reverse(), "", new Set(), true);
  check("搜索没沿用最近消息排序", searchRecent[0].sessions.map(s => s.id).join() === "p2,p1,n2,n1");
  const metadataRecent = api.lingerBuildGroups([
    { ...S("old", null), lastTs: 1 }, { ...S("new", null), lastTs: 10 },
  ], "", new Set(), false);
  check("元数据时间戳未参与排序", metadataRecent[0].sessions.map(s => s.id).join() === "new,old");

  // 折叠：会话清空但计数保留。计数跟着清零的话，组头会写「0」，
  // 与「这个组真的空了」在界面上一模一样。
  const collapsed = api.lingerBuildGroups(mixed, cwd, new Set(["c:/lcc/workspace/zeta"]), false);
  const zeta = collapsed.find((g) => g.name === "zeta");
  check("折叠的组没把会话收起来", zeta && zeta.sessions.length === 0);
  check("折叠之后计数也跟着清零了", zeta && zeta.count === 1, zeta && String(zeta.count));
  check("折叠标记没挂上", zeta && zeta.collapsed === true);
  check("没折叠的组被连累了", collapsed[0].sessions.length === 1);

  // 搜索中塌成平铺：一个组、没有组头、顺序原样。命中天然稀疏，
  // 分组会碎成一堆只有一条的组。
  const flat = api.lingerBuildGroups(mixed, cwd, new Set(), true);
  check("搜索时没塌成一组", flat.length === 1, keysOf(flat));
  check("搜索时不该出组头", flat[0].head === false);
  check("搜索时顺序被动过", flat[0].sessions.map((s) => s.id).join() === "a,b,c,d,e");
  // 搜索中即使折叠集里有键也不能生效，否则用户搜出来的东西会凭空少一半。
  check("搜索时折叠态还在生效",
    api.lingerBuildGroups(mixed, cwd, new Set(["c:/lcc/workspace/zeta"]), true)[0].sessions.length === 5);

  // 全都没盖过章（真机存量会话就是这样）：不出组头，界面与改动前逐字一致。
  // 给整张列表扣一顶「未归类」的帽子只是噪音，还会让人以为会话被归到哪儿去了。
  const bare = api.lingerBuildGroups([S("a", null), S("b", null)], cwd, new Set(), false);
  check("全都没盖章时不该出组头", bare.length === 1 && bare[0].head === false, keysOf(bare));
  check("全都没盖章时会话不该被收起来", bare[0].sessions.length === 2);
  check("全都没盖章时折叠态不该能生效",
    api.lingerBuildGroups([S("a", null)], cwd, new Set(["__ungrouped__"]), false)[0].sessions.length === 1);
  // 只有一个组但它是真项目：组头要出，那是「你在哪个项目」的唯一提示。
  const single = api.lingerBuildGroups([S("a", "C:/p")], "", new Set(), false);
  check("只有一个真项目组时组头没出来", single[0].head === true);

  check("有会话的分组可以删", api.lingerGroupCanDelete({ head: true, key: "c:/p", path: "C:/p", count: 2 }, false) === true);
  check("空项目分组可以删", api.lingerGroupCanDelete({ head: true, key: "c:/p", path: "C:/p", count: 0 }, false) === true);
  check("多选时组头不给删除", api.lingerGroupCanDelete({ head: true, key: "c:/p", path: "C:/p", count: 2 }, true) === false);
  check("没有组头不能删", api.lingerGroupCanDelete({ head: false, key: "c:/p", path: "C:/p", count: 2 }, false) === false);
  check("空的未归类不能删", api.lingerGroupCanDelete({ head: true, key: "__ungrouped__", path: "", count: 0 }, false) === false);
  check("未归类里有会话可以删", api.lingerGroupCanDelete({ head: true, key: "__ungrouped__", name: "未归类", count: 1 }, false) === true);
  check("删除分组按会话章收 id，不看折叠后的空清单",
    api.lingerGroupMemberIds([
      { id: "a", workspace: "C:/p", workspace_source: "authoritative" },
      { id: "b", workspace: "C:/q", workspace_source: "authoritative" },
      { id: "c" },
    ], "c:/p").join() === "a");
  {
    const ids = ["a", "b", "c"];
    const none = new Set();
    const picked = api.lingerToggleGroupMembers(ids, none);
    check("点组头把这一组都勾上", picked.has("a") && picked.has("b") && picked.has("c") && picked.size === 3);
    const other = new Set(["z"]);
    const withOther = api.lingerToggleGroupMembers(ids, other);
    check("勾一组不碰别的组", withOther.has("z") && withOther.has("a") && withOther.size === 4);
    const cleared = api.lingerToggleGroupMembers(ids, withOther);
    check("已经全选再点就只取消这一组", !cleared.has("a") && !cleared.has("b") && !cleared.has("c") && cleared.has("z") && cleared.size === 1);
    const partial = api.lingerToggleGroupMembers(ids, new Set(["a"]));
    check("只勾了一部分再点补成全选", partial.has("a") && partial.has("b") && partial.has("c") && partial.size === 3);
    const kept = api.lingerToggleGroupMembers([], new Set(["z"]));
    check("空组头点了不改选择", kept.size === 1 && kept.has("z"));
    const before = new Set(["a"]);
    api.lingerToggleGroupMembers(ids, before);
    check("勾一组不改原来的 Set", before.size === 1 && before.has("a"));
    check("组勾选状态：空 / 无 / 部分 / 全",
      api.lingerGroupSelectState([], none) === "empty"
      && api.lingerGroupSelectState(ids, none) === "none"
      && api.lingerGroupSelectState(ids, new Set(["b"])) === "some"
      && api.lingerGroupSelectState(ids, new Set(["a", "b", "c", "z"])) === "all");
  }
  check("批量管理组头勾选接到整组",
    text.includes("lingerToggleSelectGroup")
    && text.includes("linger-ui-sidebar__group-check")
    && text.includes("lingerGroupSelectState(lingerGroupMemberIds"));
  {
    const shells = api.lingerMergeShellGroups(
      [],
      ["C:/keep", "C:/hide"],
      "",
      new Set(),
      [],
      ["c:/hide"]);
    check("已移除的空分组不再注回列表",
      shells.some((g) => g.key === "c:/keep") && shells.every((g) => g.key !== "c:/hide"),
      shells.map((g) => g.key));
  }
  check("空分组移除键能记住再忘掉",
    api.lingerForgetDismissedGroupKey(api.lingerRememberDismissedGroupKey([], "c:/hide"), "c:/hide").length === 0);
  check("未归类不能记成已移除的空分组",
    api.lingerRememberDismissedGroupKey([], "__ungrouped__").length === 0);
  check("坏的已移除分组存档当没存过", api.lingerParseDismissedGroups("nope").length === 0);
  check("组头删除接到删除分组", text.includes("lingerDeleteSessionGroup") && text.includes("lingerGroupCanDelete"));
  check("慢删除才把确认框留着",
    api.lingerConfirmDeleteHold("删除会话") === true
    && api.lingerConfirmDeleteHold("删除分组") === true
    && api.lingerConfirmDeleteHold("删除所选会话") === true);
  check("别的确认不挂起",
    api.lingerConfirmDeleteHold("清空消息") === false
    && api.lingerConfirmDeleteHold("删除消息") === false
    && api.lingerConfirmDeleteHold("") === false);
  check("删除确认钮换成删除中",
    text.includes('? "删除中" : " 确认 ", 17')
    && text.includes("linger-ui-session-confirm__ok--busy"));
  check("删除项目分组时组头叉号换成转圈",
    text.includes("linger-ui-sidebar__group-del--busy")
    && /lingerGroupDelBusy \|\| lingerGroupAddBusy \? _0x2a5422\("span", \{\s*class: "linger-ui-sidebar__group-add-spin"/.test(text));
  check("空分组移除记在 linger.sidebar.dismissedGroups.v1",
    text.includes('var lingerDismissedGroupStorageKey = "linger.sidebar.dismissedGroups.v1"'));
  {
    const mobileApp = fs.readFileSync(path.join(__dirname, "..", "src-tauri", "src", "mobile", "web", "app.js"), "utf8");
    check("手机项目组加号不限 Grok",
      mobileApp.includes("clientEngine !== 'grok-bot' && group.path && !selecting")
      && mobileApp.includes("pendingComposeCursorWorkspace = group.path")
      && mobileApp.includes("function lingerMobileMergeShellGroups(")
      && !mobileApp.includes("clientEngine === 'grok' && group.path"));
    check("手机分组头删除不限 Bot",
      mobileApp.includes("function lingerMobileGroupMemberIds(")
      && mobileApp.includes("deleteProjectGroup")
      && mobileApp.includes("删除分组「"));
    check("手机选择模式组头可以整组勾选",
      mobileApp.includes("function lingerMobileToggleGroupMembers(")
      && mobileApp.includes("group-check")
      && mobileApp.includes("memberMap"));
    {
      const toggle = new Function(
        mobileApp.slice(
          mobileApp.indexOf("function lingerMobileToggleGroupMembers("),
          mobileApp.indexOf("/** 折叠态存的是分组键数组。"),
        ) + "\nreturn lingerMobileToggleGroupMembers;",
      )();
      const ids = ["a", "b"];
      const on = toggle(ids, new Set(["z"]));
      const off = toggle(ids, on);
      check("手机整组勾选补上并只取消这一组",
        on.has("a") && on.has("b") && on.has("z") && !off.has("a") && !off.has("b") && off.has("z"));
    }
  }

  check("空列表该还回空数组", api.lingerBuildGroups([], cwd, new Set(), false).length === 0);
  check("sessions 还没到手时不该炸", api.lingerBuildGroups(null, cwd, new Set(), false).length === 0);
  check("拿不到 bridge_cwd 时不该有组被认成当前项目",
    api.lingerBuildGroups(mixed, null, new Set(), false).every((g) => !g.current));

  // 上报章（mcp 临时号）即使带着闲鱼路径也不能进闲鱼组。
  const minted = api.lingerBuildGroups([
    S("mcp-1-1", "C:/lcc/workspace/xianyu-automatic-delivery"),
    S("36a61b69-fd92-47e4-b1a6-b2e5004a30e5", "C:/lcc/workspace/empty/linger"),
    S("mcp-1-2", "C:/lcc/workspace/empty/linger", false, "authoritative"),
  ], cwd, new Set(), false);
  const mintedKeys = minted.map((g) => g.name + ":" + g.sessions.map((s) => s.id).join(","));
  check("mcp 临时号带着闲鱼路径不该进闲鱼组", !minted.some((g) => /xianyu/.test(g.path || "")), mintedKeys);
  check("mcp 临时号没进未归类", minted.some((g) => g.name === "未归类" && g.sessions.some((s) => s.id === "mcp-1-1")), mintedKeys);
  check("UUID 会话没进 linger 组", minted.some((g) => g.current && g.sessions.some((s) => s.id.startsWith("36a61b69"))), mintedKeys);
  check("标了权威章的 mcp 号没进 linger 组", minted.some((g) => g.name === "linger" && g.sessions.some((s) => s.id === "mcp-1-2")), mintedKeys);

  // 桥接 cwd 冻在闲鱼时，没盖章的会话仍要单独待在未归类，不能并进闲鱼组。
  const xianyu = "C:/lcc/workspace/xianyu-automatic-delivery";
  const dumped = api.lingerBuildGroups([
    S("mcp-32752-1", null),
    S("mcp-18488-1", xianyu, false, "authoritative"),
  ], xianyu, new Set(), false);
  const dumpedNames = dumped.map((g) => g.name + ":" + g.sessions.map((s) => s.id).join(","));
  check("没盖章的会话不该被塞进桥接目录",
    dumped.some((g) => g.name === "未归类" && g.sessions.some((s) => s.id === "mcp-32752-1"))
    && dumped.some((g) => g.name === "xianyu-automatic-delivery" && g.sessions.every((s) => s.id !== "mcp-32752-1")),
    dumpedNames);

  // 存量 localStorage 值坏了就当没存过——为一行样式炸掉整个侧栏不值。
  check("坏 JSON 没被兜住", api.lingerParseCollapsedGroups("{oops").length === 0);
  check("不是数组的值没被兜住", api.lingerParseCollapsedGroups('{"a":1}').length === 0);
  check("数组里的非字符串没被滤掉", api.lingerParseCollapsedGroups('["a",1,null,"b"]').join() === "a,b");

  // 一键折叠：只动当前看得见的组头，脏键留下。
  check("全开时不该算全折", api.lingerAllHeadedGroupsCollapsed(groups) === false);
  const allHeadKeys = groups.filter((g) => g.head).map((g) => g.key);
  const afterCollapse = api.lingerToggleAllCollapsedKeys(["ghost-project"], groups);
  check("一键折叠该收下所有组头，且脏键还在",
    allHeadKeys.every((k) => afterCollapse.includes(k)) && afterCollapse.includes("ghost-project"),
    afterCollapse.join(" | "));
  const allShut = api.lingerBuildGroups(mixed, cwd, new Set(afterCollapse), false);
  check("一键折叠后该算全折", api.lingerAllHeadedGroupsCollapsed(allShut) === true);
  check("一键折叠后会话都该收进组头", allShut.every((g) => !g.head || g.sessions.length === 0));
  const afterExpand = api.lingerToggleAllCollapsedKeys(afterCollapse, allShut);
  check("一键展开该摘掉看得见的组键、留下脏键",
    afterExpand.join() === "ghost-project", afterExpand.join(" | "));
  check("搜索塌平不算全折、也不该动折叠集",
    api.lingerAllHeadedGroupsCollapsed(flat) === false
    && api.lingerToggleAllCollapsedKeys(["x"], flat).join() === "x");
  check("标题行没挂一键折叠按钮", text.indexOf("linger-ui-sidebar__groups-toggle") >= 0);
  check("一键折叠没画成描边 SVG", text.indexOf("linger-ui-sidebar__groups-toggle-icon") >= 0);
  check("一键折叠又用回了 boxicons 或短文案",
    text.indexOf("bx-collapse-vertical") < 0 && text.indexOf("bx-expand-vertical") < 0
    && text.indexOf('"全开" : "全折"') < 0);
  check("一键折叠没接到 lingerToggleAllSessionGroups", text.indexOf("lingerToggleAllSessionGroups") >= 0);
  check("等待回复列表还在强制展开",
    text.indexOf("busyChip ? new Set()") < 0
    && text.indexOf("lingerCollapsedGroups.value, searching, lingerGroupOrder.value") >= 0);
  const keptBusy = api.lingerKeepBusyGroups([
    { key: "open", count: 1, sessions: [{ id: "a" }], collapsed: false },
    { key: "shut", count: 2, sessions: [], collapsed: true },
    { key: "empty", count: 0, sessions: [], collapsed: false },
  ]);
  check("等待回复折起来的组头不该被滤掉",
    keptBusy.map((g) => g.key).join() === "open,shut", keptBusy);
  check("一键折叠按钮没看 lingerGroupingActive", text.indexOf("_0x2eff87(lingerGroupingActive) ? (_0x36df42(), _0x16edba(_0x1e4de0") >= 0);
  check("批量管理标题行没有一键折叠", text.indexOf('key: "batch-fold"') >= 0);

  check("权威章该归一成组键",
    api.lingerSessionGroupKey({ id: "s-1", workspace: "C:/proj/foo", workspace_source: "authoritative" }) === "c:/proj/foo");
  check("reported 章不该进项目组",
    api.lingerSessionGroupKey({ id: "s-2", workspace: "C:/proj/foo", workspace_source: "reported" }) === "__ungrouped__");
  check("临时 mcp 号没盖权威章该进未归类",
    api.lingerSessionGroupKey({ id: "mcp-1-1", workspace: "C:/proj/foo" }) === "__ungrouped__");
  {
    const mem = new Map();
    const seeded = {
      id: "dfc7fdd9-410a-40a8-a9ea-10cb7093a495",
      workspace: "C:/lcc/workspace/project-console",
      workspace_source: "authoritative",
      title: "你好"
    };
    const afterWait = {
      id: "dfc7fdd9-410a-40a8-a9ea-10cb7093a495",
      title: "project-console 对话"
    };
    api.lingerRememberWorkspaceStamp(seeded, mem);
    api.lingerRememberWorkspaceStamp(seeded);
    const restored = api.lingerApplyRememberedWorkspace(afterWait, mem);
    check("等待落盘丢章后没补回路径", restored.workspace === "C:/lcc/workspace/project-console", restored.workspace);
    check("补回的来源不是权威", restored.workspace_source === "authoritative", restored.workspace_source);
    const groups = api.lingerBuildGroups(api.lingerSessionsForGroups([afterWait], mem), "", new Set(), false);
    check("丢章后的等待会话还在未归类", groups.length === 1 && groups[0].name === "project-console", namesOf(groups));
    check("组键丢章后没补回",
      api.lingerSessionGroupKey(afterWait) === "c:/lcc/workspace/project-console",
      api.lingerSessionGroupKey(afterWait));
    const dumped = api.lingerPersistWorkspaceMemory(mem);
    check("权威章没写进持久化对象",
      dumped["dfc7fdd9-410a-40a8-a9ea-10cb7093a495"]
        && dumped["dfc7fdd9-410a-40a8-a9ea-10cb7093a495"].path === "C:/lcc/workspace/project-console",
      JSON.stringify(dumped));
    const reloaded = new Map();
    api.lingerLoadWorkspaceMemory(reloaded, JSON.stringify(dumped));
    const fromDisk = api.lingerApplyRememberedWorkspace({
      id: "dfc7fdd9-410a-40a8-a9ea-10cb7093a495",
      title: "重启之后"
    }, reloaded);
    check("重启后丢章没从持久化补回", fromDisk.workspace === "C:/lcc/workspace/project-console", fromDisk.workspace);
    check("坏 JSON 章没被兜住", api.lingerParseWorkspaceStamps("{oops").length === 0);
    check("章不是对象的值没被兜住", api.lingerParseWorkspaceStamps('["a"]').length === 0);
  }
  {
    const storeText = fs.readFileSync(path.join(__dirname, "..", "frontend", "assets", "sessionStore-CmvC1bsE.js"), "utf8");
    check(
      "sessionStore 深比较不看 workspace，盖章会被静默吞掉、分组退回未归类",
      storeText.indexOf("['workspace']") >= 0 && storeText.indexOf("workspace_source") >= 0
      && storeText.indexOf("botAgentId") >= 0 && storeText.indexOf("botAgentName") >= 0
      && storeText.indexOf("['platform']") >= 0
    );
    const saveSites = storeText.split("lingerSaveDesktopOutbox(_0x1d1e7f.value)").length - 1;
    check("待发队列改动和投递状态都会落盘", saveSites === 5, saveSites);
    check("待发队列启动时读回", storeText.indexOf("(_0x3116df,lingerLoadDesktopOutbox())") >= 0
      && storeText.indexOf("lingerDesktopOutboxKeyFloor(_0x1d1e7f.value)") >= 0);
    const marker = "function lingerStoreDeliveryId(";
    const start = storeText.indexOf(marker);
    check("待发队列持久化函数在", start >= 0);
    const body = storeText.slice(start);
    const mem = {};
    const localStorage = {
      getItem(k) {
        return Object.prototype.hasOwnProperty.call(mem, k) ? mem[k] : null;
      },
      setItem(k, v) {
        if (mem.fail && k === "linger.desktopOutbox.v1") {
          throw new Error("quota");
        }
        mem[k] = String(v);
      },
      removeItem(k) {
        delete mem[k];
      },
    };
    const api = new Function("localStorage", body + "\nreturn { lingerParseDesktopOutbox, lingerLoadDesktopOutbox, lingerSaveDesktopOutbox, lingerDesktopOutboxKeyFloor, lingerDesktopOutboxCount };")(localStorage);
    const queued = {
      "mcp-9-1": [{
        type: "text",
        draft: "留下",
        _key: "ob3",
        _lingerRetryAt: 9999999999999,
        clearCb: function () {},
        images: ["pic"]
      }, {
        type: "empty"
      }],
      "mcp-9-2": [{
        type: "restore",
        _key: "ob8",
        targetHandoff: { targetId: "mcp-9-1", requiresSourceWait: false }
      }]
    };
    check("待发队列写进本地存储", api.lingerSaveDesktopOutbox(queued) === true);
    const loaded = api.lingerLoadDesktopOutbox();
    check("重启读回待发正文", loaded["mcp-9-1"] && loaded["mcp-9-1"].length === 1 && loaded["mcp-9-1"][0].draft === "留下" && loaded["mcp-9-1"][0].images[0] === "pic", JSON.stringify(loaded["mcp-9-1"]));
    check("重试时间不跟着复活", loaded["mcp-9-1"][0]._lingerRetryAt === undefined && loaded["mcp-9-1"][0].clearCb === undefined);
    check("转移任务也留着", loaded["mcp-9-2"] && loaded["mcp-9-2"][0].targetHandoff.targetId === "mcp-9-1");
    check("新编号接着已有的排", api.lingerDesktopOutboxKeyFloor(loaded) === 8);
    check("发完的队列不再读回", api.lingerSaveDesktopOutbox({ "mcp-9-1": [], "mcp-9-2": [] }) === true && Object.keys(api.lingerLoadDesktopOutbox()).length === 0);
    mem["linger.desktopOutbox.v1"] = "{";
    check("坏档当成空队列", Object.keys(api.lingerLoadDesktopOutbox()).length === 0);
    api.lingerSaveDesktopOutbox(queued);
    mem.fail = true;
    const added = {
      "mcp-9-1": queued["mcp-9-1"].concat([{ type: "text", draft: "新的一张大图", _key: "ob9", images: ["huge"] }]),
      "mcp-9-2": queued["mcp-9-2"]
    };
    check("加上去写失败就留着旧档", api.lingerSaveDesktopOutbox(added) === false && api.lingerLoadDesktopOutbox()["mcp-9-1"][0].draft === "留下");
    mem.fail = false;
    api.lingerSaveDesktopOutbox(queued);
    mem.fail = true;
    check("发出去写失败就不拿旧档重发", api.lingerSaveDesktopOutbox({ "mcp-9-1": [] }) === false && mem["linger.desktopOutbox.v1.stale"] === "1" && Object.keys(api.lingerLoadDesktopOutbox()).length === 0);
  }
  {
    const mem = new Map();
    const live = [{ id: "s-live", title: "无章" }];
    const n = api.lingerApplyWorkspaceStampList([
      { id: "s-live", workspace: "C:/proj/alpha", workspaceSource: "authoritative" },
      { id: "s-skip", workspace: "C:/proj/beta", workspaceSource: "reported" },
      { id: "s-empty", workspace: "  " },
    ], live, mem);
    check("权威章没写回会话对象", live[0].workspace === "C:/proj/alpha" && n >= 1, JSON.stringify(live[0]));
    check("上报章不该写进记忆", !mem.has("s-skip"));
    const groups = api.lingerBuildGroups(api.lingerSessionsForGroups(live, mem), "", new Set(), false);
    check("单独拉来的章没让组头出现", groups.length === 1 && groups[0].head === true && groups[0].name === "alpha", groups.map((g) => g.name).join("|"));
    const stamped = api.lingerApplyStampsToSessions(
      [{ id: "s-live", title: "无章" }],
      { "s-live": { path: "C:/proj/alpha", source: "authoritative" } }
    );
    const fromMap = api.lingerBuildGroups(stamped, "", new Set(), false);
    check("响应式章表没让组头出现", fromMap[0] && fromMap[0].head === true && fromMap[0].name === "alpha", fromMap.map((g) => g.name).join("|"));
  }
  check("定位该只摘活动会话那一组",
    api.lingerCollapsedKeysRevealing(["c:/a", "c:/b"], { id: "s-b", workspace: "C:/b", workspace_source: "authoritative" }).join() === "c:/a");
  check("本来没折的组不该改折叠集",
    api.lingerCollapsedKeysRevealing(["c:/a"], { id: "s-b", workspace: "C:/b", workspace_source: "authoritative" }).join() === "c:/a");
  check("行已在盒内不该滚",
    api.lingerListRevealDelta({ top: 0, bottom: 400, height: 400, scrollHeight: 2000 }, { top: 100, bottom: 140 }, 0) === 0);
  {
    const down = api.lingerListRevealDelta(
      { top: 0, bottom: 400, height: 400, scrollHeight: 2000 },
      { top: 500, bottom: 540 },
      0);
    check("行在盒下方该往下滚", down > 0, down);
    const clamped = api.lingerListRevealDelta(
      { top: 0, bottom: 400, height: 400, scrollHeight: 500 },
      { top: 800, bottom: 840 },
      0);
    check("滚完不该越出 max", clamped === 100, clamped);
  }
  check("定位没接到 activity watch",
    /_0x4ed5f2\(\(\) => _0x520f13\.active_session_id, _0xid => \{\s*lingerRevealActiveSession\(_0xid\);/.test(text)
    || /_0x4ed5f2\(\(\) => _0x520f13\.active_session_id, lingerRevealActiveSession,/.test(text));
  check("回复完成弹框没把侧栏落到等待回复",
    text.includes("lingerArmToastWaitingList")
    && text.includes("lingerForceStatusFilter(\"waitingUser\")")
    && text.includes("lingerRevealActiveSessionNow(id)"));
  check("从回复中点进去答完要落到等待回复",
    text.includes("function lingerShouldJumpReplyingListToWaiting(")
    && text.includes("lingerShouldJumpReplyingListToWaiting(filter, lingerReplyingListWatchId, id, kind)")
    && text.includes("lingerForceStatusFilter(\"waitingUser\")"));
  {
    const jumpList = new Function(
      `${extract("lingerShouldJumpReplyingListToWaiting")}\nreturn lingerShouldJumpReplyingListToWaiting;`
    )();
    check("回复中里这条答完才跳到等待回复", jumpList("replying", "s", "s", "waitingUser") === true);
    check("不在回复中列表时不跳", jumpList("all", "s", "s", "waitingUser") === false);
    check("旁边那条答完不带走当前列表", jumpList("replying", "s", "other", "waitingUser") === false);
    check("停成离线不跳到等待回复", jumpList("replying", "s", "s", "offline") === false);
  }
  check("新建会话会打开这条的详情",
    text.includes("function lingerOpenCreatedSession(")
    && text.includes("lingerOpenCreatedSession(id, !!(res && res.asked))")
    && text.includes("lingerActivateSession(_0x520f13, id)"));
  {
    const createdFilter = new Function(
      `${extract("lingerParseStatusFilter")}\n${extract("lingerSessionMatchesStatusFilter")}\n${extract("lingerCreatedSessionFilter")}\nreturn lingerCreatedSessionFilter;`
    )();
    check("全部里新建并提问后定位到回复中", createdFilter("all", "replying", true, true) === "replying");
    check("等待回复里提问后跟到回复中", createdFilter("waitingUser", "replying", true, true) === "replying");
    check("首问已发送但状态未到时先定位到回复中", createdFilter("offline", "offline", true, true) === "replying");
    check("离线里已经回复中就跟到回复中", createdFilter("offline", "replying", true, true) === "replying");
    check("本来就在回复中就留在回复中", createdFilter("replying", "offline", true, false) === "replying");
    check("空会话不在等待回复里就回到全部", createdFilter("waitingUser", "offline", false, true) === "all");
    for (const filter of ["all", "unread", "waitingUser", "replying", "offline"]) {
      check(filter + "里首问已发送但会话尚未同步也定位到回复中", createdFilter(filter, "", true, false) === "replying");
    }
    check("只创建草稿仍可停在全部", createdFilter("all", "offline", false, true) === "all");
    check("发送失败的草稿保留离线列表", createdFilter("offline", "offline", false, true) === "offline");
  }
  check("没点列表时不该为活动会话改筛子",
    text.includes("if (!fromToast && !fromClick)")
    && text.includes("lingerListRevealArmed = false"));
  check("点开会话不该因为筛子看不见就回到全部",
    !text.includes("lingerSetStatusFilter(\"all\")"));
  check("组头没带 data-group-key", text.indexOf('"data-group-key": lingerGroup.key') >= 0);
  check("组头没标活动会话所在组", text.indexOf("linger-ui-sidebar__group-head--has-active") >= 0);
  check("定位不该用 scrollIntoView（会滚错容器）", text.indexOf("scrollIntoView") < 0);

  // 渲染侧的两个锚点。行为断言证明不了渲染真的接上了这个 computed——
  // 接错了照样全绿，而界面上是「分组根本没出现」。
  const codeOnly = text.replace(/^[ \t]*\/\/.*$/gm, "");
  check("列表没接上 grouped_sessions", codeOnly.indexOf("_0x1d25d8(_0x2eff87(lingerGroupedSessions), lingerGroup =>") >= 0);
  check("分组没从 pinia sessions 记章", codeOnly.indexOf("lingerSessionsForGroups(_0x520f13.sessions)") >= 0);
  check("分组没跑过滤后的清单", codeOnly.indexOf("lingerBuildGroups(lingerApplyStampsToSessions(_0x42b616.value, lingerStampById.value)") >= 0);
  check("分组没接上响应式章表", codeOnly.indexOf("lingerApplyStampsToSessions(_0x42b616.value, lingerStampById.value)") >= 0);
  check("没在会话到齐时拉工作区章", codeOnly.indexOf("lingerHydrateWorkspaceStamps") >= 0);
  check("AppShell 没接到 lingerListSessionWorkspaces", text.indexOf("lingerListSessionWorkspaces") >= 0);
  check("AppShell 没接到 lingerEnsureGrokSession", text.indexOf("lingerEnsureGrokSession") >= 0);
  check("Grok 发送没先收编当前会话", text.indexOf("lingerEnsureActiveGrokSession") >= 0);
  check("Grok 发送没把图片交给 submitReplyPayload", text.indexOf("submitReplyPayload(_0xid, _0xtext, _0ximages, deliveryId)") >= 0);
  {
    const bridgeText = fs.readFileSync(BRIDGE_SRC, "utf8");
    check("桥里没有 linger_list_session_workspaces 的调用壳",
      bridgeText.includes('_0x2d1039("linger_list_session_workspaces")'));
    check("lingerListSessionWorkspaces 没导出",
      /export \{[^}]*lingerListSessionWorkspaces/.test(bridgeText));
  }
  check("组内列表没有从项目分组派生", codeOnly.includes("_0x1d25d8(_0x2eff87(sessionEntriesFor)(lingerGroup.sessions),"));
  // 置顶分隔线原来拿 `filtered_sessions` 的下标去索引 `props.sessions`：
  // 搜索时就画错位置，分组之后每组重新计数会错得更离谱。两边必须是同一个数组。
  check(
    "置顶分隔线又拿渲染下标去索引 props.sessions 了，搜索/分组时会画错位置",
    codeOnly.indexOf("_0x5cf19d < _0x540650.sessions.length - 1") < 0
  );
  check("置顶分隔线没改成按组内那份清单判断",
    codeOnly.indexOf("_0x5cf19d < lingerGroup.sessions.length - 1 && !lingerGroup.sessions[_0x5cf19d + 1].pinned") >= 0);
  // 分组时禁拖：落点提交的是全局 ids 数组，跨组拖放语义还没定。
  check("拖拽重排没在分组时禁掉", codeOnly.indexOf("if (lingerGroupingActive.value) {") >= 0);
  // mini 折叠模式是另一条分支，必须原样保持扁平——它没有横向空间摆组头。
  check("mini 折叠模式被卷进分组了",
    codeOnly.indexOf("_0x1d25d8(_0x2eff87(_0x5cf781), _0x23f0d3 =>") >= 0);
  // 新组头的样式得真有人写，而且不能是压不过 [data-v-…] 的裸类名（0,1,0）。
  {
    const sidebarCss = fs
      .readFileSync(path.join(__dirname, "..", "frontend", "assets", "linger-sidebar.css"), "utf8")
      .replace(/\/\*[\s\S]*?\*\//g, "");
    const html = fs.readFileSync(path.join(__dirname, "..", "frontend", "index.html"), "utf8");
    check("index.html 没挂上 linger-sidebar.css，样式整份是死的", html.indexOf("linger-sidebar.css") >= 0);
    for (const cls of ["linger-ui-sidebar__group-head", "linger-ui-sidebar__group-name",
      "linger-ui-sidebar__group-count", "linger-ui-sidebar__group-caret",
      "linger-ui-sidebar__groups-toggle", "linger-ui-sidebar__groups-toggle-icon", "linger-ui-sidebar__group-head--has-active",
      "linger-ui-sidebar__group-head--dragging", "linger-ui-sidebar__group-head--drop-top", "linger-ui-sidebar__group-head--drop-bottom",
      "linger-ui-sidebar__group-check",
      "linger-ui-sidebar__item--unread", "linger-ui-sidebar__item-unread", "linger-ui-mini-dot--unread",
      "linger-ui-sidebar__item--offline", "linger-ui-sidebar__status-chip", "linger-ui-mini-avatar--offline"]) {
      check(`渲染里挂了 .${cls}，样式表里却没有它`, sidebarCss.indexOf(cls) >= 0);
      const bare2 = new RegExp(`(^|[,}])\\s*\\.${cls}[\\s,{:]`, "m").test(sidebarCss);
      check(`.${cls} 写成了裸类名(0,1,0)，压不过带 [data-v-…] 的 (0,2,0)`, !bare2);
    }
    // 扫整个声明值而不只是冒号后第一个 token：气泡的高光是 `radial-gradient(…, color-mix(…), …)`，
    // 字面色要是藏在渐变的第二个参数里，只看冒号后面那一格就放过去了（反向验证抓出来的）。
    check("样式里写死了颜色，7 套主题里至少有几套会不对",
      !/:[^;{}]*(#[0-9a-f]{3,8}|rgba?\(|hsla?\()/i.test(sidebarCss), sidebarCss.match(/:[^;{}]*(#[0-9a-f]{3,8}|rgba?\(|hsla?\()/i));
    check("粘顶组头的背景没兜底，--linger-ui-sidebar-bg 不在任何 .css 里（运行时注入），解析不出来就是透明的",
      /background:\s*var\(--linger-ui-sidebar-bg,\s*var\(--linger-ui-bg\)\)/.test(sidebarCss));
    // mini 那颗点：本文件后加载、与主样式同为 (0,2,0)，不排除 --replying 就会把
    // 「正在回复」的黄点顶成紫点。两态同时成立是真会发生的（用户从手机回了，
    // 桌面这边未读还没清）。
    check("mini 未读点没排除 --replying，会把「正在回复」的黄点顶掉",
      /\.linger-ui-mini-dot--unread:not\(\.linger-ui-mini-dot--replying\)/.test(sidebarCss));
    // 未读标记是一枚对话气泡，不是圆点：尾巴（::before 用 clip-path 切三角）与三个点
    // （::after 用 box-shadow 复制两份）缺一个就退化成一块紫色圆角块。
    check("未读气泡没有尾巴（::before 缺 clip-path）",
      /\.linger-ui-sidebar__list \.linger-ui-sidebar__item-unread::before\s*\{[^}]*clip-path\s*:/.test(sidebarCss));
    check("未读气泡里没有那三个点（::after 缺 box-shadow）",
      /\.linger-ui-sidebar__list \.linger-ui-sidebar__item-unread::after\s*\{[^}]*box-shadow\s*:/.test(sidebarCss));
    // 弹入动画：关键帧得真在、只准动 transform/opacity（perf-override 那份审计的红线，
    // motion-audit 也查，这里再钉一遍免得两个闸一起被绕过）、不许 both/forwards
    // （保留末帧会把悬停歪头的 transform 盖掉，见 linger-motion.css 坑一）、要有 reduced-motion 出口。
    const popFrames = sidebarCss.match(/@keyframes linger-unread-pop\s*\{([\s\S]*?)\}\s*\}/);
    check("未读气泡的弹入没定义 @keyframes linger-unread-pop", !!popFrames);
    const popProps = popFrames ? [...popFrames[1].matchAll(/([a-z-]+)\s*:/g)].map((m) => m[1]) : [];
    check("未读气泡关键帧动了 transform/opacity 之外的属性（重绘型，每帧重新光栅化）",
      popProps.length > 0 && popProps.every((p) => p === "opacity" || p === "transform"), popProps);
    check("未读气泡弹入用了 both/forwards，末帧会盖掉悬停歪头的 transform",
      !/animation\s*:[^;]*linger-unread-pop[^;]*\b(both|forwards)\b/.test(sidebarCss)
      && /animation\s*:[^;]*linger-unread-pop[^;]*\bbackwards\b/.test(sidebarCss));
    check("未读气泡弹入没有 prefers-reduced-motion 出口",
      /prefers-reduced-motion[\s\S]*?\.linger-ui-sidebar__item-unread[^{]*\{[^}]*animation\s*:\s*none/.test(sidebarCss));
  }
}

// 8i) 侧栏未读态。同 8g 的路子：查模块级纯函数的真实行为，不查渲染树——
//     三条闸门与「点了就清」全在纯函数里，渲染层只多一个 span。
{
  const store = api.lingerUnreadSessions;
  const reset = () => {
    store.value = new Set();
    for (const id of Object.keys(api.lingerReadReplies)) delete api.lingerReadReplies[id];
    api.lingerUnreadReplyIds.clear();
    api.lingerUnreadInitialIds.clear();
    localStorageStub.removeItem("linger.sidebar.readReplies.v1");
    api.lingerUnreadPersist(store.value, []);
  };
  const ids = () => Array.from(store.value).sort().join(",");
  const S = (id) => ({ id });

  // 键名是持久化契约：改掉它 = 所有人的未读态静默清零，而界面上看不出任何异常。
  check(
    "未读态的 localStorage 键被改了，存量用户的未读会静默丢失",
    text.indexOf('var lingerUnreadStorageKey = "linger.sidebar.unread.v1";') >= 0
  );

  // ── 三条闸门 ──
  reset();
  check("非活动会话答完就该标未读", api.lingerUnreadMark("s2", "s1", true, false) === true && api.lingerUnreadHas("s2"));

  // 闸门一：正看着它（是活动会话 **且** 窗口有焦点）→ 不标。两个条件缺一个都得标，
  // 否则「人不在电脑前」这个最需要提醒的场合恰好一条都收不到。
  reset();
  check("正看着的会话不该被标未读", api.lingerUnreadMark("s1", "s1", true, false) === false && !api.lingerUnreadHas("s1"));
  reset();
  check("窗口在后台时，活动会话答完也该标未读", api.lingerUnreadMark("s1", "s1", false, false) === true);
  reset();
  check("有焦点但不是活动会话，该标未读", api.lingerUnreadMark("s2", "s1", true, false) === true);

  // 闸门二：开着自动回复托管 → 不标。linger 自己会答完，人不需要被叫过来；
  // 批量自动会话跑起来时几十条全落这一档。
  reset();
  check("开着自动回复托管的会话不该被标未读",
    api.lingerUnreadMark("s3", "s1", false, true) === false && !api.lingerUnreadHas("s3"));

  // 闸门三：已经在未读里 → 不重复写（返回 false，调用方据此不落盘、不重画）。
  reset();
  api.lingerUnreadMark("s2", "s1", true, false);
  check("同一会话连挂两条等待不该标第二次", api.lingerUnreadMark("s2", "s1", true, false) === false);

  reset();
  check("空 sessionId 不该混进未读集合", api.lingerUnreadMark("", "s1", false, false) === false && store.value.size === 0);

  // ── 转已读 ──
  reset();
  api.lingerUnreadMark("s2", "s1", true, false);
  api.lingerUnreadMark("s3", "s1", true, false);
  check("点开就该转已读", api.lingerUnreadOnRead("s2", [S("s2"), S("s3")]) === true && ids() === "s3");
  check("别的会话不该被连累", api.lingerUnreadHas("s3"));
  check("本来没未读的会话被点一下不该产生一次写盘", api.lingerUnreadOnRead("s9", [S("s9")]) === false);
  check("清一个不存在的 id 不该炸", api.lingerUnreadClear("nope") === false);

  // 引用必须换新：Vue 的 ref 比的是引用，原地 mutate 那个 Set 界面不会重画。
  reset();
  const before = store.value;
  api.lingerUnreadMark("s2", "s1", true, false);
  check("标未读时没换 Set 引用，界面不会重画", store.value !== before);
  const marked = store.value;
  api.lingerUnreadClear("s2");
  check("清未读时没换 Set 引用，界面不会重画", store.value !== marked);

  // ── 落盘与剪枝 ──
  reset();
  api.lingerUnreadMark("s2", "s1", true, false);
  api.lingerUnreadMark("gone", "s1", true, false);
  const pruned = api.lingerUnreadPersist(store.value, ["s1", "s2"]);
  check("已删会话没被剪掉，会留成永远查不到的幽灵键",
    Array.from(pruned).join() === "s2", Array.from(pruned).join());
  check("剪枝之后没落盘",
    localStorageStub.getItem("linger.sidebar.unread.v1") === '["s2"]',
    localStorageStub.getItem("linger.sidebar.unread.v1"));

  // 会话清单为空**不剪**：那既可能是真的没会话，也可能是首帧状态还没到，
  // 后者一剪就把用户的未读全清了。
  reset();
  api.lingerUnreadMark("s2", "s1", true, false);
  check("会话清单还没到手时就剪枝，会把未读全清掉",
    Array.from(api.lingerUnreadPersist(store.value, [])).join() === "s2");

  // 存量值坏了就当没存过——为一枚圆点炸掉整个侧栏不值。
  check("坏 JSON 没被兜住", api.lingerUnreadParse("{oops").length === 0);
  check("不是数组的值没被兜住", api.lingerUnreadParse('{"a":1}').length === 0);
  check("数组里的非字符串没被滤掉", api.lingerUnreadParse('["a",1,null,"","b"]').join() === "a,b");

  // 真正的回归路径：读过 → 切走 → 同一条已落盘回复换 requestId 重发。
  reset();
  check("第一条回复仍要点亮", api.lingerUnreadMark("s2", "s1", true, false, "answer-1"));
  api.lingerUnreadOnRead("s2", [S("s2")]);
  check("同一回复读过后重发不能再次点亮",
    !api.lingerUnreadMark("s2", "s1", true, false, "answer-1") && !api.lingerUnreadHas("s2"));
  check("新回复必须仍能点亮，即使正文完全相同",
    api.lingerUnreadMark("s2", "s1", true, false, "answer-2") && api.lingerUnreadHas("s2"));
  // 旧事件晚到不能消掉另一条真正新回复的未读。
  check("旧回复事件不能清掉新回复的未读",
    !api.lingerUnreadMark("s2", "s1", true, false, "answer-1") && api.lingerUnreadHas("s2"));
  api.lingerUnreadMark("s2", "s1", true, false, "answer-3");
  api.lingerUnreadOnRead("s2", [S("s2")]);
  check("未读期间多条通知都要在读后记账",
    !api.lingerUnreadMark("s2", "s1", true, false, "answer-2")
    && !api.lingerUnreadMark("s2", "s1", true, false, "answer-3"));

  reset();
  api.lingerUnreadMark("s2", "s2", true, false, "visible-answer");
  check("前台正在看的回复也必须记已读，切走后重发不亮",
    !api.lingerUnreadMark("s2", "s1", true, false, "visible-answer") && !api.lingerUnreadHas("s2"));
  api.lingerUnreadOnRead("s2", [{ id: "s2", messages: [
    { id: "history-answer", role: "assistant" }, { id: "user-1", role: "user" }
  ] }]);
  check("升级前已存在的历史气泡在点开时也要记账",
    !api.lingerUnreadMark("s2", "s1", true, false, "history-answer"));
  check("已读不能误记到另一条会话",
    api.lingerUnreadMark("s3", "s1", true, false, "history-answer"));
  const savedRead = localStorageStub.getItem("linger.sidebar.readReplies.v1");
  for (const id of Object.keys(api.lingerReadReplies)) delete api.lingerReadReplies[id];
  Object.assign(api.lingerReadReplies, api.lingerReadReplyLoad());
  check("重载后已读回复仍不能重新点亮",
    !!savedRead && !api.lingerUnreadMark("s2", "s1", true, false, "history-answer"));
  check("台账只接受有效 ID，不能被损坏缓存炸掉",
    Object.keys(api.lingerReadReplyParse("{bad")).length === 0
    && Object.keys(api.lingerReadReplyParse("[]")).length === 0
    && api.lingerReadReplyParse('{"s2":["a",null,"a",5,""]}').s2.join() === "a");
  reset();
  check("无消息 ID 的旧版通知仍能提醒",
    api.lingerUnreadMark("s2", "s1", true, false));

  reset();
  const old = { id: "old-read", role: "assistant", ts: 1 };
  const legacyRows = [{ id: "s2", messages: [old] }, { id: "s3", messages: [old] }];
  api.lingerUnreadInitialIds.add("s3");
  api.lingerUnreadMark("s3", "s1", true, false, "old-read");
  api.lingerUnreadRestore(legacyRows);
  check("旧版已经读过的会话必须迁移，否则重启重发全亮",
    !api.lingerUnreadMark("s2", "s1", true, false, "old-read"));
  check("迁移不能吞掉旧版真正未读的会话", api.lingerUnreadHas("s3"));
  api.lingerUnreadOnRead("s2", [{ id: "s2", messages: [old] }]);
  api.lingerUnreadOnRead("other-account", [{ id: "other-account", messages: [old] }]);
  check("读取可见账号不能剪掉另一账号的已读记录",
    !api.lingerUnreadMark("s2", "s1", true, false, "old-read"));
  // 模拟中断写盘留下旧未读缓存，但已读台账已经写入。
  store.value = new Set(["s2"]);
  api.lingerUnreadReplyIds.clear();
  api.lingerUnreadRestore(legacyRows);
  check("启动时必须用已读台账校正残留未读缓存", !api.lingerUnreadHas("s2"));
  api.lingerUnreadMark("s2", "s1", true, false, "new-after-boot");
  api.lingerUnreadRestore(legacyRows);
  check("新通知先到、正文帧后到时不能错误清未读", api.lingerUnreadHas("s2"));

  reset();
  api.lingerUnreadMark("s2", "s1", true, false, "old-read");
  api.lingerUnreadRestore([{ id: "s2", messages: [old] }]);
  check("旧回复事件早于首帧时也不能在迁移后留下假未读", !api.lingerUnreadHas("s2"));
  reset();
  api.lingerUnreadMark("s2", "s1", true, false, "fresh");
  api.lingerUnreadRestore([{ id: "s2", messages: [{ id: "fresh", role: "assistant", ts: Date.now() + 60000 }] }]);
  check("迁移不能自动读掉本次启动后新产生的回答", api.lingerUnreadHas("s2"));

  reset();

  // ── 渲染侧与接线的静态锚点 ──
  // 行为断言证明不了渲染真的读了这个函数：接错了照样全绿，而界面上是「圆点根本不出现」。
  const codeOnly = text.replace(/^[ \t]*\/\/.*$/gm, "");
  check("启动时没有恢复已读回复台账，刷新后会重复亮",
    codeOnly.includes("var lingerReadReplies = lingerReadReplyLoad();"));
  check("后端那个事件没人订阅，未读永远不会点亮", codeOnly.indexOf("lingerOnSessionReply(_0xnotice =>") >= 0);
  check("订阅没走 lingerUnreadMark，三条闸门等于没接",
    /lingerUnreadMark\(_0xid, _0xstore\.active_session_id, _0xfocused, ci\(_0xstore\.settings, _0xid\), _0xnotice\.messageId\)/.test(codeOnly));
  check("会话行的 class 没接上未读修饰类",
    codeOnly.indexOf('"linger-ui-sidebar__item--unread": _0x2eff87(lingerSessionUnread)(_0x2d2c67.id)') >= 0);
  check("行尾那枚圆点没渲染",
    codeOnly.indexOf('_0x8f83dc("span", lingerSidebarUnreadDotProps)') >= 0);
  check("mini 折叠态没把未读算进「要不要出那颗点」",
    /\|\| _0x2eff87\(lingerSessionUnread\)\(_0x23f0d3\.id\)\)? \?/.test(codeOnly));
  check("点会话没清未读，圆点会一直亮着",
    codeOnly.indexOf("lingerUnreadOnRead(_0x5ded08, _0x584f5d.sessions)") >= 0);
  // 批量模式那一支是勾选，不是「读过了」——清未读必须在本地切换之后、
  // 且在批量那个 early return 之外。
  check("批量模式勾选也被当成了「读过了」", (() => {
    const clickAt = codeOnly.indexOf("let _0x5b7f11 = _0x5ded08 => {");
    const clickBody = clickAt >= 0 ? codeOnly.slice(clickAt, clickAt + 800) : "";
    const back = clickBody.indexOf("return;");
    return /_0x31fa3a\(_0x5ded08\);\s*return;/.test(clickBody)
      && /return;\s*\}\s*let lingerBeforeActive/.test(clickBody)
      && back >= 0
      && clickBody.indexOf("lingerUnreadOnRead(") > back;
  })());
  check("窗口回到前台没清活动会话的未读",
    codeOnly.indexOf('window.addEventListener("focus", lingerUnreadReadActive)') >= 0
    && codeOnly.indexOf('document.addEventListener("visibilitychange", lingerUnreadOnVisible)') >= 0);
  // 第三条路：后端切了活动会话（右下角弹框点进来）且窗口在前台 → 清它。回调里必须同时有
  // 焦点判据与清未读那一句：缺前者是「后台时也会清」，缺后者是「根本不清」。
  {
    const watchAt = codeOnly.indexOf("_0x4ed5f2(() => _0x520f13.active_session_id, ");
    const body = watchAt >= 0 ? codeOnly.slice(watchAt, watchAt + 400) : "";
    check("从弹框点进来（后端切活动会话）且窗口在前台时没清未读",
      watchAt >= 0 && body.indexOf("document.hasFocus()") >= 0 && body.indexOf("lingerUnreadOnRead(") >= 0);
  }
  check("两个监听器没摘，组件销毁后会漏",
    codeOnly.indexOf('window.removeEventListener("focus", lingerUnreadReadActive)') >= 0
    && codeOnly.indexOf('document.removeEventListener("visibilitychange", lingerUnreadOnVisible)') >= 0);
  // 后端那一侧：桌面弹框和未读必须挤在同一道闸门里，否则「弹了卡片 = 亮了未读」
  // 这条用户能自己推的规则就不成立了。手机推送拆在闸门外：回复完成就推。
  {
    const rs = fs.readFileSync(path.join(__dirname, "..", "src-tauri", "src", "bridge", "mod.rs"), "utf8");
    check("后端没发 linger:reply，前端未读永远收不到料", rs.indexOf('app.emit("linger:reply", notice)') >= 0);
    // `if` 上允许再挂别的条件（如 `&& !resend`），只钉「同一个块里」这件事。
    check("未读事件没和右下角弹框挤在同一道闸门里",
      /if [^{\n]*(?:!delivered_from_outbox|still_waiting)[^{\n]*\{[\s\S]{0,400}?emit_reply_notice\(app, notice\.as_ref\(\)\);[\s\S]{0,200}?crate::reply_toast::notify\(app, notice\.as_ref\(\)\);/.test(rs));
    check("手机推送被队列回掉或同文重发挡掉了",
      /push_mobile_turn\(app, notice\.as_ref\(\)\);\s*if [^{\n]*(?:!delivered_from_outbox|still_waiting)/.test(rs));
  }
}

// 8j) 侧栏状态过滤 + 离线整行置灰。种类 / 过滤是模块级纯函数；
//     渲染层只多一行 class 和一排芯片。
{
  check(
    "状态过滤的 localStorage 键被改了，存量用户的过滤会静默丢失",
    text.indexOf('var lingerStatusFilterStorageKey = "linger.sidebar.statusFilter.v1";') >= 0
  );
  check("等待回复该认成 waitingUser",
    api.lingerSessionStatusKind({ status: "waitingUser" }, false) === "waitingUser");
  check("回复中该认成 replying",
    api.lingerSessionStatusKind({ status: "replying" }, false) === "replying");
  check("没条目该是离线", api.lingerSessionStatusKind(null, false) === "offline");
  check("回复中含侧重试：重试中的会话不该被判成离线",
    api.lingerSessionStatusKind(null, true) === "replying");
  check("非法过滤值该回全部", api.lingerParseStatusFilter("nope") === "all");
  check("未读筛选独立保留", api.lingerParseStatusFilter("unread") === "unread");
  check("离线未读不进入等待回复", !api.lingerSessionMatchesStatusFilter("offline", "waitingUser", true));
  check("离线未读进入未读筛选", api.lingerSessionMatchesStatusFilter("offline", "unread", true));
  check("回复中也可有未读", api.lingerSessionMatchesStatusFilter("replying", "unread", true));
  check("等待已读仍在等待筛选", api.lingerSessionMatchesStatusFilter("waitingUser", "waitingUser", false));
  check("已读不进入未读筛选", !api.lingerSessionMatchesStatusFilter("waitingUser", "unread", false));
  check("回复中的未读会话留在回复中", !api.lingerSessionMatchesStatusFilter("replying", "waitingUser", true));
  check("全部该放行任何种类", api.lingerSessionMatchesStatusFilter("offline", "all") === true);
  check("滤离线不该放出等待回复",
    api.lingerSessionMatchesStatusFilter("waitingUser", "offline") === false);

  const rows = [
    { id: "w", title: "等你", kind: "waitingUser" },
    { id: "r", title: "在答", kind: "replying" },
    { id: "o", title: "掉了", kind: "offline" },
    { id: "w2", title: "也在等", kind: "waitingUser" },
  ];
  const kindOf = (s) => s.kind;
  const unreadOf = s => s.id === "o" || s.id === "r";
  check("未读与运行状态独立计数、列表一致",
    api.lingerStatusFilterCounts(rows, kindOf, unreadOf).waitingUser === 2
    && api.lingerSessionFilterSessions(rows, "", "waitingUser", kindOf, unreadOf).length === 2
    && api.lingerStatusFilterCounts(rows, kindOf, unreadOf).unread === 2
    && api.lingerSessionFilterSessions(rows, "", "unread", kindOf, unreadOf).map(s => s.id).join() === "r,o"
    && api.lingerStatusFilterCounts(rows, kindOf, unreadOf).replying === 1
    && api.lingerStatusFilterCounts(rows, kindOf, unreadOf).offline === 1);
  check("未读搜索取交集", api.lingerSessionFilterSessions(rows, "掉", "unread", kindOf, unreadOf).map(s => s.id).join() === "o");
  check("未读空态独立", api.lingerStatusFilterEmptyText("unread") === "没有未读会话");
  check("滤离线时 waitingUser 不该还在",
    api.lingerSessionFilterSessions(rows, "", "offline", kindOf).map((s) => s.id).join() === "o");
  check("搜索 ∩ 状态该是交集",
    api.lingerSessionFilterSessions(rows, "等", "waitingUser", kindOf).map((s) => s.id).join() === "w,w2");
  check("搜到了但状态不对该是空",
    api.lingerSessionFilterSessions(rows, "掉了", "waitingUser", kindOf).length === 0);
  check("计数该按全量、不按过滤后",
    api.lingerStatusFilterCounts(rows, kindOf).waitingUser === 2
    && api.lingerStatusFilterCounts(rows, kindOf).all === 4);
  check("空态第三句离线版写错了", api.lingerStatusFilterEmptyText("offline") === "没有离线会话");
  check("空态第三句回复中版写错了", api.lingerStatusFilterEmptyText("replying") === "没有正在回复的会话");

  const codeOnly = text.replace(/^[ \t]*\/\/.*$/gm, "");
  check("列表没走 lingerSessionFilterSessions，状态过滤是死的",
    /lingerSessionFilterSessions\(typeScopedSessions\.value, _0x57ea46\.value,\s*lingerStatusFilter\.value, lingerSessionKindOf, lingerSessionUnreadOf, workflowSearch\.value\)/.test(codeOnly));
  check("列表没按客户端隔离",
    codeOnly.indexOf("lingerSessionsForClient(_0x584f5d.sessions, lingerClientEngine.value)") >= 0);
  check("行上没挂离线修饰类",
    codeOnly.indexOf('"linger-ui-sidebar__item--offline": !_0x2eff87(_0x4cf46c)(_0x2d2c67.id) && !_0x2eff87(_0x56ac74)(_0x2d2c67.id)') >= 0);
  check("芯片条没做成 radiogroup",
    codeOnly.indexOf('role: "radiogroup"') >= 0 && codeOnly.indexOf("lingerSidebarStatusFilterProps") >= 0);
  check("折叠态没吃过滤",
    codeOnly.indexOf("_0x1d25d8(_0x2eff87(_0x5cf781), _0x23f0d3 =>") >= 0);
  check("空态没有状态过滤那一支",
    codeOnly.indexOf("lingerStatusFilterEmptyText(_0x2eff87(lingerSidebarStatusFilter))") >= 0);
  {
    const sidebarCss = fs
      .readFileSync(path.join(__dirname, "..", "frontend", "assets", "linger-sidebar.css"), "utf8")
      .replace(/\/\*[\s\S]*?\*\//g, "");
    check("离线历史必须保持可读",
      /\.linger-ui-sidebar__item--offline\s*\{[^}]*opacity:\s*1(?:;|\s*\})/.test(sidebarCss));
    check("离线行用了 grayscale，会洗掉未读和选中竖条", !/grayscale/.test(sidebarCss));
  }
}

// 8k) 离线会话用 composer.submit 续聊：输入框两道门必须同开。
{
  check(
    "离线占位还在说暂无等待请求，发送键会继续禁着",
    text.indexOf("会话离线，发送将在 Cursor 里继续") >= 0
      && text.indexOf("当前会话离线，暂无等待请求") < 0
  );
  check(
    "internal_can_submit 还在要求 waitingUser/replying，离线发不出去",
    (() => {
      const start = text.indexOf("let _0x571dec = _0x406a20(() => {");
      if (start < 0) return false;
      const fn = text.slice(start, text.indexOf("let _0x3787b0", start));
      const ret = fn.indexOf("return ");
      // waitingUser 只许出现在 Grok Bot 是否在线的那一闸上。
      // 返回式再看它，Cursor 离线会话（桥还连着、没有等待）就发不出去。
      return ret > 0
        && fn.includes("_0xb37b40.bridge_connected")
        && fn.includes("lingerSessionIsGrok(_0xsess)")
        && fn.slice(0, ret).includes("waitingUser")
        && !fn.slice(ret).includes("waitingUser")
        && !fn.slice(ret).includes("replying")
        && /return _0x3237d6\.value === 0 && _0xbridgeOk && !!_0xsid && !_0x5635cf\.submitting && _0xaacd89\.value;/.test(fn);
    })()
  );
  check(
    "无 front 时发送钮 title 还是加入队列",
    text.indexOf(': _0x184aa4.front ? "发送 (Ctrl+Enter)" : "发送并继续"') >= 0
      && text.indexOf(': _0x184aa4.front ? "发送 (Ctrl+Enter)" : "加入队列"') < 0
  );
  {
    const chat = fs.readFileSync(
      path.join(__dirname, "..", "frontend", "assets", "useChatManager-q6NxuCFM.js"),
      "utf8"
    );
    check(
      "handleSubmit 离线下落：replying 入队 return 没有包住 submitRepl",
      (() => {
        const start = chat.indexOf("async function _0x10c1b3");
        if (start < 0) return false;
        const fn = chat.slice(start, start + 4500);
        const mark = fn.indexOf("'replying'");
        const submit = fn.indexOf("submitRepl");
        if (mark < 0 || submit < mark) return false;
        const between = fn.slice(mark, submit);
        return (
          /return;\}\}_0xadfb91/.test(between)
          && fn.indexOf("下一次等待时自动发送") >= 0
          && /if\(_0x4d1783\[_0x5d7fea\(-0x148,-0x175\)\]\(_0x4b2c31,'replying'\)/.test(fn)
        );
      })()
    );
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), "linger-smoke-chat-"));
    const probe = path.join(dir, "useChatManager.mjs");
    fs.writeFileSync(probe, chat);
    const parsed = spawnSync(process.execPath, ["--check", probe], { encoding: "utf8", windowsHide: true });
    fs.rmSync(dir, { recursive: true, force: true });
    check(
      "useChatManager 手改后按 ESM 解析不过",
      parsed.status === 0
    );
  }
}

// 8h) 聊天视图的过程镜像：composer 判定、时间分桶、间隙渲染，以及
//     「消息列表不读快照」的静态锚点。
{
  // 会话 id → composerId：装补丁后是 UUID（可带前缀），旧 mcp-* 一律不认。
  const uuid = "1f8772df-9b07-4475-b233-fbf017ff0004";
  check("裸 UUID 该认出来", api.lingerComposerOfSession(uuid) === uuid);
  check("带前缀的会话 id 该取尾段", api.lingerComposerOfSession("ws:" + uuid) === uuid);
  check("大写 UUID 也该认", api.lingerComposerOfSession(uuid.toUpperCase()) === uuid.toUpperCase());
  check("mcp-<pid>-<n> 不该认成 composer", api.lingerComposerOfSession("mcp-1234-1") === "");
  check("空值不该炸", api.lingerComposerOfSession(null) === "");
  check("grok- 会话订自己的过程源", api.lingerComposerOfSession("grok-" + uuid) === "grok-" + uuid);
  check("grok- 不剥成 Cursor UUID", api.lingerComposerOfSession("grok-" + uuid) !== uuid);
  check("claude- 会话订自己的过程源", api.lingerComposerOfSession("claude-" + uuid) === "claude-" + uuid);
  check("claude- 不剥成 Cursor UUID", api.lingerComposerOfSession("claude-" + uuid) !== uuid);
  check("chatgpt- 会话订自己的过程源", api.lingerComposerOfSession("chatgpt-" + uuid) === "chatgpt-" + uuid);
  check("chatgpt- 不剥成 Cursor UUID", api.lingerComposerOfSession("chatgpt-" + uuid) !== uuid);
  check("ChatGPT MCP 会话订自己的执行记录", api.lingerMirrorComposerOf({ id: "mcp-1234-1", platform: "chatgpt" }) === "mcp-1234-1");
  check("Antigravity MCP 会话订原生执行记录", api.lingerMirrorComposerOf({ id: "mcp-1234-1", platform: "antigravity" }) === "mcp-1234-1");
  check("嵌套平台字段的 Antigravity MCP 会话也能镜像", api.lingerMirrorComposerOf({ id: "mcp-1234-1", extra: { platform: "antigravity" } }) === "mcp-1234-1");
  check("嵌套平台字段的 ChatGPT MCP 会话也能镜像", api.lingerMirrorComposerOf({ id: "mcp-1234-1", extra: { platform: "chatgpt" } }) === "mcp-1234-1");
  check("Antigravity 桌面会话订完整 id", api.lingerComposerOfSession("antigravity-" + uuid) === "antigravity-" + uuid);
  check(
    "claude 会话对象也订完整 id",
    api.lingerMirrorComposerOf({ id: "claude-" + uuid }) === "claude-" + uuid
  );
  check(
    "platform=claude 的 mcp 会话订自己的过程",
    api.lingerMirrorComposerOf({ id: "mcp-1234-1", platform: "claude" }) === "mcp-1234-1"
  );
  check("platform=kiro 的 mcp 会话订自己的过程", api.lingerMirrorComposerOf({ id: "mcp-1234-1", platform: "kiro" }) === "mcp-1234-1");
  check(
    "platform=grok 的 mcp 会话订自己的过程",
    api.lingerMirrorComposerOf({ id: "mcp-1234-1", platform: "grok" }) === "mcp-1234-1"
  );
  check(
    "extra.platform=grok 的 mcp 会话也订自己",
    api.lingerMirrorComposerOf({ id: "mcp-9-1", extra: { platform: "grok" } }) === "mcp-9-1"
  );
  check("Cursor 的 mcp 会话仍然不订过程", api.lingerMirrorComposerOf({ id: "mcp-1234-1" }) === "");
  check(
    "活动会话的镜像订阅走 lingerMirrorComposerOf",
    text.includes("lingerMirrorComposerOf(_0x32aa35.active_session)")
  );

  // 时间分桶：(afterTs, beforeTs]，wait_for_user_input 工具步滤掉——
  // 它就是聊天气泡本身，每个回合都画一行「等待用户输入」纯属噪音。
  const at = (iso) => Date.parse(iso);
  const stepAt = (id, iso, extra) => ({ bubbleId: id, kind: "think", label: "思考", detail: id, _ts: at(iso), ...extra });
  const chatSnap = {
    composerId: "c1",
    totalSteps: 4,
    steps: [
      stepAt("s1", "2026-08-12T00:00:01.000Z"),
      stepAt("s2", "2026-08-12T00:00:02.000Z", { kind: "tool", label: "wait_for_user_input", status: "completed" }),
      stepAt("s3", "2026-08-12T00:00:03.000Z", { kind: "tool", label: "read_file_v2", status: "completed" }),
      stepAt("s4", "2026-08-12T00:00:04.000Z"),
    ],
  };
  const picked = api.lingerChatMirrorSteps(chatSnap, at("2026-08-12T00:00:01.000Z"), at("2026-08-12T00:00:04.000Z"));
  check("区间该是左开右闭", picked.map((s) => s.bubbleId).join() === "s3,s4", picked.map((s) => s.bubbleId).join());
  check("wait_for_user_input 是聊天气泡本身，不该再画一行",
    !api.lingerChatMirrorSteps(chatSnap, 0, Infinity).some((s) => s.label.includes("wait_for_user_input")));
  const grokWaitSnap = {
    composerId: "c1",
    totalSteps: 2,
    steps: [
      stepAt("w1", "2026-08-12T00:00:02.000Z", { kind: "tool", label: "linger__wait_for_user_input", status: "loading" }),
      stepAt("w2", "2026-08-12T00:00:03.000Z", { kind: "tool", label: "use_tool", detail: "linger__wait_for_user_input", status: "loading" }),
    ],
  };
  check("Grok 包成 use_tool 的等待也不该再画一行",
    api.lingerChatMirrorSteps(grokWaitSnap, 0, Infinity).length === 0);
  const searchWaitSnap = {
    composerId: "c1",
    totalSteps: 1,
    steps: [
      stepAt("q1", "2026-08-12T00:00:02.000Z", {
        kind: "tool",
        label: 'Search tools: "linger wait_for_user_input"',
        status: "completed",
      }),
    ],
  };
  check("搜索等待工具的那一步要留在过程里",
    api.lingerChatMirrorSteps(searchWaitSnap, 0, Infinity).length === 1);
  check("空快照该给空数组", api.lingerChatMirrorSteps(null, 0, Infinity).length === 0);

  // 历史间隙：默认折叠成一行「过程 · N 步」，点开才有行。
  const expanded = { value: false };
  const rootRef = { value: null };
  openBlocks = 0;
  const folded = api.lingerChatMirrorGapRender(chatSnap, picked, expanded, rootRef);
  check("聊天间隙渲染 block 没配平", openBlocks === 0, `剩 ${openBlocks}`);
  // 抬头对齐 Cursor 的 `Worked for 1m 7s` + `Ran 2 commands`：耗时 + 动作数，
  // 不再是干巴巴一个「N 步」。picked = [读文件(03s), 思考(04s)]，1 个命令。
  // 这一段里没有正文，也就没有回合耗时可报——第五轮真机实测：耗时只能来自
  // Cursor 自己记的 `turnDurationMs`（落在正文上），按步骤时间戳算恒等于 0。
  check("历史间隙该折叠成一行概览", textOf(folded).includes("过程 · 1 个命令"), textOf(folded));
  check("折叠时不该画步骤行", !classesOf(folded).has("linger-ui-mirror__step"));
  // 这一段里有带回合耗时的正文时，抬头就该把耗时报出来（走 lingerMirrorTurnTotal）。
  const gapWithTurn = api.lingerChatMirrorGapRender(chatSnap,
    [...picked, { bubbleId: "gt1", kind: "text", label: "回复", detail: "好了", durationMs: 67_000 }],
    { value: false }, rootRef);
  check("历史间隙里有回合耗时却没报出来",
    textOf(gapWithTurn).includes("过程 · 1分7秒 · 1 个命令"), textOf(gapWithTurn));

  expanded.value = true;
  const unfolded = api.lingerChatMirrorGapRender(chatSnap, picked, expanded, rootRef);
  check("展开后该有步骤行", classesOf(unfolded).has("linger-ui-mirror__step"));
  check("展开后工具行该按完成上色", classesOf(unfolded).has("linger-ui-mirror__step--ok"));
  check("展开态要能让箭头转过来", classesOf(unfolded).has("linger-ui-mirror__head--open"));

  // 空的间隙一个节点都不渲染——历史消息之间大多没有过程，不能一路都是空壳。
  const emptyGap = api.lingerChatMirrorGapRender(chatSnap, [], { value: false }, rootRef);
  check("没步骤的间隙该是注释节点", emptyGap && emptyGap.kind === "comment");

  // live：过程长在气泡里，不折叠、直接铺开。
  openBlocks = 0;
  const live = api.lingerChatMirrorLiveRender(chatSnap, picked, rootRef, false);
  check("live 渲染 block 没配平", openBlocks === 0, `剩 ${openBlocks}`);
  check("live 不该有折叠头", !classesOf(live).has("linger-ui-mirror__head"));
  check("live 该直接铺开步骤", classesOf(live).has("linger-ui-mirror__step"));
  check("live 要带 --live 修饰", classesOf(live).has("linger-ui-mirror--live"));
  check("气泡内那份要认得出自己在气泡里", classesOf(live).has("linger-ui-mirror--inbubble"));
  check("气泡内那份的外层容器得挂上标记",
    String(live.props.class).includes("linger-ui-mirror-live--inbubble"),
    "打字气泡靠 :has(.linger-ui-mirror-live--inbubble) 才知道要改成竖排；钩容器而不是过程块，" +
      "「只有正文没有工具」的回合里过程块根本不存在");
  check("气泡内那份不该再画一个「正在执行」抬头", !textOf(live).includes("正在执行"),
    "外壳（头像 + 正在回复 + 取消）由 Bl 提供，再画一遍就是重复");
  const solo = api.lingerChatMirrorLiveRender(chatSnap, picked, rootRef, true);
  check("独立那份要自带抬头", textOf(solo).includes("正在执行 · 1 个命令"), textOf(solo));
  check("独立那份要能转圈", classesOf(solo).has("linger-ui-mirror__spin"));
  check("独立那份要认得出自己没有外壳", classesOf(solo).has("linger-ui-mirror--solo"));
  check("没步骤也没告警时 live 该是注释节点",
    api.lingerChatMirrorLiveRender(chatSnap, [], rootRef, false).kind === "comment");

  // 最后一步是「现在在这儿」，只有 live 那一段给这个标记。
  const activeCount = (tree) => [...classesOf(tree)].filter((c) => c === "linger-ui-mirror__step--active").length;
  check("live 的最后一步该标成当前步", activeCount(live) === 1, `标了 ${activeCount(live)} 个`);
  check("历史间隙不该有当前步", activeCount(unfolded) === 0);

  // 回合结束了就别再说「正在执行」（用户报的第 ② 条：对话都完成了还一直在执行中）。
  // 判据只看**最后一步**：中间那具停在 loading 的残骸（跑到一半被打断的工具，
  // 实测真库里有）后面还有步骤，说明 Cursor 早往下走了，不该让整段一直转圈。
  const settled = [
    stepAt("d1", "2026-08-12T00:00:05.000Z", { kind: "tool", label: "run_terminal_command_v2", status: "loading" }),
    stepAt("d2", "2026-08-12T00:00:06.000Z", { kind: "tool", label: "read_file_v2", status: "completed" }),
  ];
  const doneHead = textOf(api.lingerChatMirrorLiveRender(chatSnap, settled, rootRef, true));
  const doneTree = api.lingerChatMirrorLiveRender(chatSnap, settled, rootRef, true);
  check("回合结束了抬头还写着「正在执行」", !doneHead.includes("正在执行"), doneHead);
  check("回合结束后抬头该退成「过程 · …」", doneHead.includes("过程 · 2 个命令"), doneHead);
  // 跑完就收起来（Cursor 的 `Worked for 1m 7s` 就是这个位置）：只剩抬头那一行。
  check("跑完了还把逐步摊着", !classesOf(doneTree).has("linger-ui-mirror__step"),
    "默认展开态跟着「还在跑吗」走：在跑的摊开、跑完的收成一行");
  check("回合结束了还在转圈", !classesOf(doneTree).has("linger-ui-mirror__spin"));
  check("回合结束了还把最后一步标成「现在在这儿」", activeCount(doneTree) === 0);
  check("中间那具 loading 残骸把整段拖成了「执行中」", !doneHead.includes("正在执行"), doneHead);

  // 反过来：最后一步真在跑，就必须说「正在执行」——别为了治①把②治死。
  const running = [
    settled[1],
    stepAt("d3", "2026-08-12T00:00:07.000Z", { kind: "tool", label: "edit_file_v2", status: "loading" }),
  ];
  const runTree = api.lingerChatMirrorLiveRender(chatSnap, running, rootRef, true);
  check("最后一步还在跑却不说「正在执行」", textOf(runTree).includes("正在执行 · 2 个命令"), textOf(runTree));
  const held = api.lingerChatMirrorLiveRender(chatSnap, running, rootRef, true, false, { value: {} }, true);
  check("等用户回复时抬头不该再写「正在执行」", !textOf(held).includes("正在执行"), textOf(held));
  check("等用户回复时抬头该退成「过程 · …」", textOf(held).includes("过程 · 2 个命令"), textOf(held));
  check("等用户回复时不该还在转圈", !classesOf(held).has("linger-ui-mirror__spin"));
  check("还在跑就该把逐步摊开", classesOf(runTree).has("linger-ui-mirror__step"));
  check("最后一步还在跑却不转圈", classesOf(runTree).has("linger-ui-mirror__spin"));
  check("最后一步还在跑却没标当前步", activeCount(runTree) === 1);
  check("忙着该把已完成的工具收起来", textOf(runTree).includes("已完成 1 步"));
  const nodesWith = (tree, cls) => {
    const out = [];
    const visit = (node) => {
      if (!node || typeof node !== "object") return;
      if (Array.isArray(node)) {
        node.forEach(visit);
        return;
      }
      const cs = node.props && typeof node.props.class === "string" ? node.props.class.split(/\s+/) : [];
      if (cs.includes(cls)) out.push(node);
      if (Array.isArray(node.children)) node.children.forEach(visit);
    };
    visit(tree);
    return out;
  };
  check("忙着还把已完成的 read_file 逐步摊着", !textOf(runTree).includes("read_file_v2") || (nodesWith(runTree, "linger-ui-mirror__step").length === 1),
    textOf(runTree));
  const packed = api.lingerMirrorFocusSteps(running);
  check("focus 只留还在跑的那一步", packed.focus.length === 1 && packed.hidden === 1 && packed.focus[0].bubbleId === "d3", packed);

  const thinkThenRead = [
    stepAt("thDone", "2026-08-12T00:00:06.500Z", { kind: "think", label: "思考", detail: "先看看现有实现", durationMs: 1200 }),
    stepAt("rdRun", "2026-08-12T00:00:07.500Z", { kind: "tool", label: "read_file_v2", status: "loading" }),
  ];
  const thinkRun = api.lingerChatMirrorLiveRender(chatSnap, thinkThenRead, rootRef, true);
  check("想完再读文件不该把思考正文收走", textOf(thinkRun).includes("先看看现有实现"), textOf(thinkRun));
  check("想完再读文件不该把已完成的思考算进已完成", !textOf(thinkRun).includes("已完成"), textOf(thinkRun));
  const thinkFlow = api.lingerMirrorLiveFlowFocus(thinkThenRead);
  check("live focus 该留最后一段已落定的思考",
    thinkFlow.flow.some((n) => n.type === "think" && n.text.includes("先看看现有实现")) && thinkFlow.hidden === 0,
    JSON.stringify(thinkFlow));
  const thinkToolThink = [
    stepAt("thLong", "2026-08-12T00:00:06.500Z", { kind: "think", label: "思考", detail: "先看看现有实现", durationMs: 1200 }),
    stepAt("edRun", "2026-08-12T00:00:07.500Z", { kind: "tool", label: "edit_file_v2", status: "loading" }),
    stepAt("thNew", "2026-08-12T00:00:08.000Z", { kind: "think", label: "思考", detail: "用\n\n这" }),
  ];
  const thinkToolThinkTree = api.lingerChatMirrorLiveRender(chatSnap, thinkToolThink, rootRef, true);
  check("中间插入工具不该把前面的思考收走", textOf(thinkToolThinkTree).includes("先看看现有实现"), textOf(thinkToolThinkTree));
  check("新开的短思考也该在", textOf(thinkToolThinkTree).includes("用"), textOf(thinkToolThinkTree));
  const thinkToolThinkFlow = api.lingerMirrorLiveFlowFocus(thinkToolThink);
  check("长思考+工具+短思考不该把长稿算进已完成",
    thinkToolThinkFlow.flow.filter((n) => n.type === "think").length === 2 && thinkToolThinkFlow.hidden === 0,
    JSON.stringify(thinkToolThinkFlow));
  check("已完成的工具仍该能收成一行", textOf(runTree).includes("已完成 1 步"), textOf(runTree));
  const stableRead = stepAt("stabRead", "2026-08-12T00:01:00.000Z", { kind: "tool", label: "read_file_v2", status: "completed" });
  const stableEdit = stepAt("stabEdit", "2026-08-12T00:01:01.000Z", { kind: "tool", label: "edit_file_v2", status: "loading" });
  if (api.lingerMirrorLiveFlowStable.kept) api.lingerMirrorLiveFlowStable.kept.delete("stabRead");
  const stableFirst = api.lingerChatMirrorLiveRender(chatSnap, [stableRead, stableEdit], rootRef, true);
  check("新段落第一眼仍把没露过的已完成步骤收起来",
    textOf(stableFirst).includes("已完成 1 步") && !textOf(stableFirst).includes("stabRead"), textOf(stableFirst));
  const stableSecond = api.lingerChatMirrorLiveRender(chatSnap, [
    stableRead,
    stepAt("stabEdit", "2026-08-12T00:01:01.000Z", { kind: "tool", label: "edit_file_v2", status: "completed" }),
    stepAt("stabRun", "2026-08-12T00:01:02.000Z", { kind: "tool", label: "run_terminal_command_v2", status: "loading" }),
  ], rootRef, true);
  const stableSecondText = textOf(stableSecond);
  check("已经露过的改文件完成后还留在过程里", stableSecondText.includes("stabEdit"), stableSecondText);
  check("没露过的已完成读取不会因为贴底记忆被摊开",
    stableSecondText.includes("已完成 1 步") && !stableSecondText.includes("已完成 2 步") && !stableSecondText.includes("stabRead"),
    stableSecondText);
  if (api.lingerMirrorLiveFlowStable.kept) api.lingerMirrorLiveFlowStable.kept.delete("gapRead");
  const gapRead = stepAt("gapRead", "2026-08-12T00:02:00.000Z", { kind: "tool", label: "read_file_v2", status: "completed" });
  const gapEdit = stepAt("gapEdit", "2026-08-12T00:02:01.000Z", { kind: "tool", label: "edit_file_v2", status: "loading" });
  const gapBusy = api.lingerChatMirrorLiveRender(chatSnap, [gapRead, gapEdit], rootRef, false);
  check("气泡里的过程先把没露过的已完成步骤收起来",
    textOf(gapBusy).includes("已完成 1 步") && textOf(gapBusy).includes("gapEdit") && !textOf(gapBusy).includes("gapRead"),
    textOf(gapBusy));
  const gapIdle = api.lingerChatMirrorLiveRender(chatSnap, [
    gapRead,
    stepAt("gapEdit", "2026-08-12T00:02:01.000Z", { kind: "tool", label: "edit_file_v2", status: "completed" }),
  ], rootRef, false);
  const gapIdleText = textOf(gapIdle);
  check("两步之间不把已经收起的步骤摊开再收回",
    gapIdleText.includes("已完成 1 步") && gapIdleText.includes("gapEdit") && !gapIdleText.includes("gapRead"),
    gapIdleText);
  const gapNext = api.lingerChatMirrorLiveRender(chatSnap, [
    gapRead,
    stepAt("gapEdit", "2026-08-12T00:02:01.000Z", { kind: "tool", label: "edit_file_v2", status: "completed" }),
    stepAt("gapRun", "2026-08-12T00:02:02.000Z", { kind: "tool", label: "run_terminal_command_v2", status: "loading" }),
  ], rootRef, false);
  const gapNextText = textOf(gapNext);
  check("下一步开始后已经露过的步骤还在，没露过的仍收着",
    gapNextText.includes("gapEdit") && gapNextText.includes("gapRun") && gapNextText.includes("已完成 1 步") && !gapNextText.includes("gapRead"),
    gapNextText);
  const pin = api.lingerMirrorPinDelta;
  const pinShrunk = pin(1000, 400, 800, 400, 80);
  check("内容变矮不把视口往上拽", pinShrunk.top === 400 && pinShrunk.moved === false, pinShrunk);
  const pinClamp = pin(1000, 600, 800, 400, 80);
  check("滚动位置超出新底才钳回去", pinClamp.top === 400 && pinClamp.moved === true, pinClamp);
  const pinFollow = pin(800, 400, 1000, 400, 80);
  check("贴底时长高要跟到新底", pinFollow.top === 600 && pinFollow.moved === true, pinFollow);
  const pinReading = pin(2000, 100, 2200, 400, 80);
  check("在看上文时变高不跟", pinReading.top === 100 && pinReading.moved === false, pinReading);
  const pinFirst = pin(0, 100, 2000, 400, 80);
  check("第一帧离底远就停住", pinFirst.top === 100 && pinFirst.moved === false, pinFirst);
  const pinChase = pin(800, 100, 1200, 400, 80, true);
  check("追着过程时暂时离底也继续往下跟", pinChase.top === 800 && pinChase.moved === true, pinChase);
  const pinChaseClamp = pin(1000, 600, 800, 400, 80, true);
  check("追着过程时变矮不把目标改到上面", pinChaseClamp.top === 600 && pinChaseClamp.moved === false, pinChaseClamp);
  const easeTop = new Function(`${extract("lingerMirrorEaseTop")}\nreturn lingerMirrorEaseTop;`)();
  check("小步长直接到位", easeTop(100, 110) === 110 && easeTop(100, 112) === 112);
  const easeFar = easeTop(100, 400);
  check("大步长只往下走一截", easeFar > 100 && easeFar < 400, easeFar);
  check("丝滑跟随不往上拉", easeTop(400, 100) === 400 && easeTop(400, 400) === 400);
  const holdLive = new Function(`${extract("lingerMirrorHoldLive")}\nreturn lingerMirrorHoldLive;`)();
  const holdEl = { style: { minHeight: "" }, offsetHeight: 500 };
  check("过程还在跑就记下内容高度", holdLive(holdEl, 0, true) === 500 && holdEl.style.minHeight === "");
  holdEl.style.minHeight = "900px";
  holdEl.offsetHeight = 420;
  check("过程变矮就收回多出来的高度，下面不留空", holdLive(holdEl, 900, true) === 420 && holdEl.style.minHeight === "");
  const holeBox = { scrollTop: 800, scrollHeight: 500, clientHeight: 200 };
  const holeEl = { style: { minHeight: "900px" }, offsetHeight: 120, closest() { return holeBox; } };
  check("停在空白里才收到真实底部", holdLive(holeEl, 900, true) === 120 && holeEl.style.minHeight === "" && holeBox.scrollTop === 300);
  const midBox = { scrollTop: 40, scrollHeight: 500, clientHeight: 200 };
  const midEl = { style: { minHeight: "" }, offsetHeight: 100, closest() { return midBox; } };
  check("还在内容里就不改滚动位置", holdLive(midEl, 100, true) === 100 && midBox.scrollTop === 40);
  const hiddenBox = { scrollTop: 400, scrollHeight: 0, clientHeight: 0 };
  const hiddenEl = { style: { minHeight: "" }, offsetHeight: 80, closest() { return hiddenBox; } };
  check("列表还没高度时不把滚动位置打到顶", holdLive(hiddenEl, 80, true) === 80 && hiddenBox.scrollTop === 400);
  check("这一轮结束就放开高度", holdLive(holdEl, 420, false) === 0 && holdEl.style.minHeight === "");
  check("create_plan 悬停用 markdown",
    api.lingerMirrorHoverKind({ label: "create_plan" }, { type: "plan", op: "plan", path: "计划" }, "") === "markdown");
  check("普通改文件悬停用 diff",
    api.lingerMirrorHoverKind({ label: "edit_file_v2" }, { type: "file", op: "edit", path: "src/a.ts", fullPath: "src/a.ts" }, "") === "diff");
  check("计划模式里的 markdown 用 markdown 编辑器",
    api.lingerMirrorHoverKind({ label: "edit" }, { type: "file", op: "edit", path: "notes.md", fullPath: "notes.md" }, "plan") === "markdown");
  check("普通模式改 markdown 直接预览",
    api.lingerMirrorHoverKind({ label: "edit" }, { type: "file", op: "edit", path: "readme.md", fullPath: "readme.md" }, "") === "markdown");
  const planRow = api.lingerChatMirrorStepRow({
    bubbleId: "plan1", kind: "tool", label: "create_plan", status: "completed", detail: "镜像悬浮",
  }, false, "cx");
  check("计划步画成计划卡", classesOf(planRow).has("linger-ui-mirror__filecard--plan") && textOf(planRow).includes("查看计划"), textOf(planRow));
  check("计划卡提示用 Markdown 查看", textOf(planRow).includes("悬停用 Markdown 查看计划"), textOf(planRow));
  const chipThinks = "格移已还正保先开正将仅正p".split("").map((ch, i) =>
    stepAt("thChip" + i, "2026-08-12T00:00:09." + String(i).padStart(3, "0") + "Z", {
      kind: "think",
      label: "思考",
      detail: ch,
    }));
  const chipFlow = api.lingerMirrorLiveFlow(chipThinks);
  check("一串单字思考该合成一块", chipFlow.length === 1 && chipFlow[0].type === "think" && chipFlow[0].text === "格移已还正保先开正将仅正p",
    JSON.stringify(chipFlow));
  const chipJoined = api.lingerMirrorLiveThinkStep(chipFlow[0]);
  check("合成思考的正文该是接上的一段", chipJoined.detail === "格移已还正保先开正将仅正p", chipJoined.detail);
  const chipTree = api.lingerChatMirrorLiveRender(chatSnap, chipThinks, rootRef, false);
  const chipText = textOf(chipTree);
  check("一串单字思考不该叠许多「正在思考」", (chipText.match(/正在思考/g) || []).length === 1, chipText);
  const chipsThenText = chipThinks.concat([
    stepAt("txLive", "2026-08-12T00:00:10.000Z", { kind: "text", label: "回复", detail: "正在写", live: true }),
  ]);
  const chipsThenTextTree = api.lingerChatMirrorLiveRender(chatSnap, chipsThenText, rootRef, false);
  const chipsThenTextText = textOf(chipsThenTextTree);
  check("后面已有正文空壳时单字思考仍该合成一块",
    (chipsThenTextText.match(/正在思考/g) || []).length === 1, chipsThenTextText);
  const longThenChip = api.lingerMirrorLiveFlow([
    stepAt("thPara", "2026-08-12T00:00:06.500Z", { kind: "think", label: "思考", detail: "先看看现有实现", durationMs: 1200 }),
    stepAt("thChipX", "2026-08-12T00:00:08.000Z", { kind: "think", label: "思考", detail: "用" }),
  ]);
  check("落定长思考和后面短思考之间该空一行",
    longThenChip.length === 1 && longThenChip[0].text === "先看看现有实现\n\n用",
    JSON.stringify(longThenChip));
  const joinedThink = api.lingerMirrorLiveThinkStep({
    type: "think",
    text: "第一段\n\n第二段更长的思考",
    busy: false,
    steps: [
      { bubbleId: "a", kind: "think", label: "思考", detail: "第一段", expandable: false },
      { bubbleId: "b", kind: "think", label: "思考", detail: "第二段更长的思考", expandable: false },
    ],
  });
  check("合成思考该用拼好的全文", joinedThink.detail.includes("第一段") && joinedThink.detail.includes("第二段"));
  check("合成思考超过行内上限该能点开", api.lingerMirrorLiveThinkStep({
    type: "think",
    text: "钉".repeat(401),
    busy: false,
    steps: [{ bubbleId: "c", kind: "think", label: "思考", detail: "钉".repeat(401), expandable: false }],
  }).expandable === true);
  check("库空时点开该留下更长的合成稿",
    api.lingerMirrorPreferThinkBody({ kind: "think", text: "先看看现有实现" }, { kind: "none" }).text === "先看看现有实现");

  // 助手正文落地 = 这一轮说完了。正文步永远不算「在跑」，所以抬头必须收。
  const replied = [
    settled[1],
    stepAt("d4", "2026-08-12T00:00:08.000Z", { kind: "text", label: "回复", detail: "改好了" }),
  ];
  check("助手正文都出来了还说「正在执行」",
    !textOf(api.lingerChatMirrorLiveRender(chatSnap, replied, rootRef, true)).includes("正在执行"));
  // 落定的思考（有时长）同样不算在跑。
  const thought = [stepAt("d5", "2026-08-12T00:00:09.000Z", { durationMs: 1200 })];
  check("思考已经想完了还说「正在执行」",
    !textOf(api.lingerChatMirrorLiveRender(chatSnap, thought, rootRef, true)).includes("正在执行"));

  // 任务③：用户发言是回合边界。用户那条得跳出助手的过程气泡、成为时间线上独立一条；
  // 它前面那些步骤归上一轮（抬头退成「过程 · N 步」），后面的开新一段。
  const stackedThinks = [
    stepAt("th1", "2026-08-12T00:00:11.000Z", { kind: "think", label: "思考", detail: "\n\n" }),
    stepAt("th2", "2026-08-12T00:00:12.000Z", { kind: "think", label: "思考", detail: "" }),
    stepAt("th3", "2026-08-12T00:00:13.000Z", { kind: "think", label: "思考", detail: "   " }),
  ];
  const stackedTree = api.lingerChatMirrorLiveRender(chatSnap, stackedThinks, rootRef, true);
  check("连着几条空思考还叠成多块", nodesWith(stackedTree, "linger-ui-mirror__step--think").length === 1, textOf(stackedTree));
  check("空思考流还在画 detail", !classesOf(stackedTree).has("linger-ui-mirror__detail"));
  check("空思考流没标成一行抬头", classesOf(stackedTree).has("linger-ui-mirror__step--think-bare"));

  const youStep = { bubbleId: "u9", kind: "user", label: "你", detail: "先看看这个", _ts: at("2026-08-12T00:00:10.000Z") };
  const mixedSteps = [settled[1], youStep, running[1]];
  const segs = api.lingerChatMirrorSegments(mixedSteps);
  check("用户发言该把过程切成两段", segs.length === 3, `切出 ${segs.length} 段`);
  check("切段后用户那条该自己一段，不许跟过程挤在一起",
    segs[0].steps.length === 1 && segs[1].user === youStep && segs[1].steps === null && segs[2].steps.length === 1);
  check("没有用户发言时不该白切一刀", api.lingerChatMirrorSegments(settled).length === 1);
  check("连着两条用户发言该各自成段", api.lingerChatMirrorSegments([youStep, youStep]).length === 2);
  check("最后一条用户发言的下标要找得准",
    api.lingerChatMirrorLastUserAt(mixedSteps) === 1 && api.lingerChatMirrorLastUserAt(settled) === -1);

  // 结构：用户气泡是过程块的**兄弟**，不能长在块里面（块 = 助手气泡那个盒子）。
  const mixed = api.lingerChatMirrorLiveRender(chatSnap, mixedSteps, rootRef, true);
  check("外层容器没接上", classesOf(mixed).has("linger-ui-mirror-live"));
  const blocks = nodesWith(mixed, "linger-ui-mirror");
  check("用户发言前后没各自成块", blocks.length === 2, `块数 ${blocks.length}`);
  check("用户消息还画在过程块里面——它该跳出助手气泡单独成行",
    blocks.every((b) => nodesWith(b, "linger-ui-mirror__you").length === 0));
  check("用户气泡没挂在外层容器上",
    (mixed.children || []).some((n) => n && n.props && String(n.props.class || "").includes("linger-ui-mirror__you")));
  check("用户发言之前那段没收成「过程 · …」", textOf(mixed).includes("过程 · 1 个命令"), textOf(mixed));
  check("用户发言之后那段还在跑，就得说「正在执行」", textOf(mixed).includes("正在执行 · 1 个命令"), textOf(mixed));
  check("每段各算自己的数（别把整段的数摊到每个抬头上）", !textOf(mixed).includes("2 个命令"), textOf(mixed));

  // 最后一步是用户消息 = 对面在等我们，不是在跑。抬头绝不能显示「正在执行」——
  // 哪怕前面留着一具停在 loading 的工具残骸（settled[0] 就是）。
  const waiting = api.lingerChatMirrorLiveRender(chatSnap, [settled[0], youStep], rootRef, true);
  check("最后一步是用户消息还说「正在执行」", !textOf(waiting).includes("正在执行"), textOf(waiting));
  check("最后一步是用户消息还在转圈", !classesOf(waiting).has("linger-ui-mirror__spin"));
  check("最后一步是用户消息还标着当前步", activeCount(waiting) === 0);
  check("只有一条用户消息时也该画出来（别退化成空白）",
    textOf(api.lingerChatMirrorLiveRender(chatSnap, [youStep], rootRef, true)).includes("先看看这个"));

  // 两份同时在场（前缀归独立那份、当前回合归气泡内那份）时，告警只报一次。
  const quietSolo = api.lingerChatMirrorLiveRender(
    { composerId: "c1", drift: "Cursor 可能升级过", steps: [] }, [youStep], rootRef, true, true);
  check("两份同时在场时漂移报了两遍", !textOf(quietSolo).includes("Cursor 可能升级过"), textOf(quietSolo));

  // ── 第四轮：结论也要镜像 + UI 向 Cursor 看齐 ────────────────────────────

  // 抬头那一句：耗时 + 动作数。耗时不到 1 秒不说——250ms 一轮给不出更细的数，
  // 编一个「0s」出来比不说更糟。
  check("不到 1 秒不该硬凑一个耗时", api.lingerMirrorSpanText(400) === "", api.lingerMirrorSpanText(400));
  check("秒该说成 Ns", api.lingerMirrorSpanText(12_000) === "12s", api.lingerMirrorSpanText(12_000));
  check("过分钟该说成 N分M秒", api.lingerMirrorSpanText(67_000) === "1分7秒", api.lingerMirrorSpanText(67_000));
  check("整分钟也别掉了秒那一位", api.lingerMirrorSpanText(120_000) === "2分0秒", api.lingerMirrorSpanText(120_000));
  const sumSteps = [
    stepAt("m1", "2026-08-12T00:00:00.000Z", { kind: "tool", label: "read_file_v2", status: "completed" }),
    stepAt("m2", "2026-08-12T00:01:07.000Z", { kind: "tool", label: "edit_file_v2", status: "completed" }),
  ];
  check("概览该给耗时 + 命令数（对齐 Cursor 的 Worked for / Ran N commands）",
    api.lingerMirrorRunSummary(sumSteps, false, 67_000) === "过程 · 1分7秒 · 2 个命令",
    api.lingerMirrorRunSummary(sumSteps, false, 67_000));
  check("在跑的时候该说「正在执行」", api.lingerMirrorRunSummary(sumSteps, true, 67_000).startsWith("正在执行 · "));
  check("一个命令都没有才退回步数",
    api.lingerMirrorRunSummary([stepAt("m3", "2026-08-12T00:00:00.000Z")], false, 0) === "过程 · 1 步",
    api.lingerMirrorRunSummary([stepAt("m3", "2026-08-12T00:00:00.000Z")], false, 0));
  // 第五轮：耗时**只能由调用方给**。真机实测 44 段里 40 段的段内 createdAt 跨度
  // 不到 1 秒（Cursor 把一批工具气泡在同一次刷盘里写下），自己按步骤时间戳算的话
  // 这个位置永远是空的——这条断言就是钉死「别再回去自己算」。
  check("没给耗时就不许自己从步骤时间戳里编一个出来",
    api.lingerMirrorRunSummary(sumSteps, false) === "过程 · 2 个命令",
    api.lingerMirrorRunSummary(sumSteps, false));

  // 回合耗时挂到过程块上：Cursor 一个回合报一个数，我们切段比它细，
  // 所以只挂给紧邻那条正文的过程块，且不许越过用户发言（那是回合边界）。
  const turnReply = { bubbleId: "tr1", kind: "text", label: "回复", detail: "改完了", durationMs: 67_000 };
  const turnSegs = api.lingerChatMirrorSegments([
    stepAt("tt1", "2026-08-12T00:00:00.000Z", { kind: "tool", label: "read_file_v2", status: "completed" }),
    turnReply,
  ]);
  check("回合耗时该挂到紧邻正文的那个过程块上",
    turnSegs[0].ms === 67_000, `拿到 ${turnSegs[0].ms}`);
  check("带上耗时之后抬头才是「过程 · 时长 · N 个命令」",
    api.lingerMirrorRunSummary(turnSegs[0].steps, false, turnSegs[0].ms) === "过程 · 1分7秒 · 1 个命令",
    api.lingerMirrorRunSummary(turnSegs[0].steps, false, turnSegs[0].ms));
  // 回合边界：用户发言之前那段是上一轮的事，不该被这一轮的耗时染上。
  const acrossTurn = api.lingerChatMirrorSegments([
    stepAt("tt2", "2026-08-12T00:00:00.000Z", { kind: "tool", label: "read_file_v2", status: "completed" }),
    youStep,
    stepAt("tt3", "2026-08-12T00:02:00.000Z", { kind: "tool", label: "edit_file_v2", status: "completed" }),
    turnReply,
  ]);
  check("回合耗时翻过了用户发言，染到上一轮的过程块上",
    acrossTurn[0].ms === 0 && acrossTurn[2].ms === 67_000,
    `上一轮 ${acrossTurn[0].ms} / 这一轮 ${acrossTurn[2].ms}`);
  // 同一回合里更靠前的过程块没有自己的耗时，不许把回合总时长复制过去——
  // 那等于每一段都声称自己跑了 1 分 7 秒。
  const twoRuns = api.lingerChatMirrorSegments([
    stepAt("tt4", "2026-08-12T00:00:00.000Z", { kind: "tool", label: "read_file_v2", status: "completed" }),
    { bubbleId: "tr0", kind: "text", label: "回复", detail: "先看一眼" },
    stepAt("tt5", "2026-08-12T00:01:00.000Z", { kind: "tool", label: "edit_file_v2", status: "completed" }),
    turnReply,
  ]);
  check("回合总时长被复制给了同一回合里的每一个过程块",
    twoRuns[0].ms === 0 && twoRuns[2].ms === 67_000,
    `前一段 ${twoRuns[0].ms} / 后一段 ${twoRuns[2].ms}`);
  // 历史间隙那一路只有一个抬头罩着整段，跨了几个回合就该报几个回合的和。
  check("历史间隙该报整段的耗时之和",
    api.lingerMirrorTurnTotal([turnReply, { ...turnReply, bubbleId: "tr2", durationMs: 3_000 }]) === 70_000,
    String(api.lingerMirrorTurnTotal([turnReply, { ...turnReply, bubbleId: "tr2", durationMs: 3_000 }])));
  check("没有耗时的正文不该往总和里掺 NaN",
    api.lingerMirrorTurnTotal([{ bubbleId: "tr3", kind: "text", detail: "无" }]) === 0);

  // 助手正文：走聊天消息那条 Markdown 链（沙箱里 dl 是加哨兵的桩），
  // 而不是自己拼 HTML 或原样塞进 innerHTML。
  api.lingerMirrorReplyCache.clear();
  const replyStep = { bubbleId: "t1", kind: "text", label: "回复", detail: "**好了**\n\n- 一\n- 二" };
  const replyRow = api.lingerChatMirrorStepRow(replyStep, false);
  check("正文该按 Markdown 渲染，不能当普通一行画",
    String(replyRow.props.class).includes("linger-ui-mirror__reply"), String(replyRow.props.class));
  check("正文没走聊天消息那条 Markdown 链",
    replyRow.props.innerHTML === "<md>**好了**\n\n- 一\n- 二</md>", String(replyRow.props.innerHTML));
  check("正文该复用应用自己的 Markdown 样式（那套全局规则挂在 linger-ui-bubble-body 上）",
    String(replyRow.props.class).includes("linger-ui-bubble-body"), String(replyRow.props.class));
  check("正文不该再走状态点那一套", !String(replyRow.props.class).includes("linger-ui-mirror__step"));
  // 渲染一次就该进缓存：这一块每 250 ms 重画一次，一屏二十几条正文全量重算太贵。
  check("正文该缓存，别每帧重算 Markdown",
    api.lingerMirrorReplyCache.get("t1") && api.lingerMirrorReplyCache.get("t1").src === replyStep.detail);
  // 正文变了（流式写入）就得重算，不能拿旧的糊弄。
  const grown = api.lingerChatMirrorStepRow({ ...replyStep, detail: "**好了**\n\n- 一\n- 二\n- 三" }, false);
  check("正文变了还在用缓存里那份", String(grown.props.innerHTML).includes("- 三"), String(grown.props.innerHTML));

  // 正文得跳出灰盒子：盒子装过程，结论摊在盒子外面（Cursor 就是这么排的）。
  const withReply = [settled[1], replyStep];
  const replySegs = api.lingerChatMirrorSegments(withReply);
  check("正文该自己成段，不跟过程挤在一个盒子里",
    replySegs.length === 2 && replySegs[0].steps.length === 1 && replySegs[1].text === replyStep,
    `切出 ${replySegs.length} 段`);
  const replyTree = api.lingerChatMirrorLiveRender(chatSnap, withReply, rootRef, true);
  check("正文还关在过程块里",
    nodesWith(replyTree, "linger-ui-mirror").every((b) => nodesWith(b, "linger-ui-mirror__reply").length === 0),
    "灰盒子是「过程」的标记，正文套进去就又变成一条日志了");
  check("正文没挂在外层容器上",
    (replyTree.children || []).some((n) => n && n.props && String(n.props.class || "").includes("linger-ui-mirror__reply")));

  // 折叠：跑完的段收起来，点一下能展开；用户点过就以用户为准。
  const openRef = { value: {} };
  const foldedRun = api.lingerChatMirrorLiveRender(chatSnap, settled, rootRef, true, false, openRef);
  check("跑完的段该默认收起", !classesOf(foldedRun).has("linger-ui-mirror__step"));
  const headBtn = nodesWith(foldedRun, "linger-ui-mirror__live-head")[0];
  check("抬头该是个能按的按钮", headBtn && headBtn.tag === "button" && typeof headBtn.props.onClick === "function",
    "键盘要 Tab 得到、回车要按得动");
  check("收起时该报 aria-expanded=false（读屏念不出开合状态）",
    headBtn.props["aria-expanded"] === "false", String(headBtn.props["aria-expanded"]));
  headBtn.props.onClick();
  const openedRun = api.lingerChatMirrorLiveRender(chatSnap, settled, rootRef, true, false, openRef);
  check("点开之后该铺出逐步", classesOf(openedRun).has("linger-ui-mirror__step"));
  check("点开之后箭头该转过来", classesOf(openedRun).has("linger-ui-mirror__live-head--open"));
  check("展开后 aria-expanded 该跟着翻成 true",
    nodesWith(openedRun, "linger-ui-mirror__live-head")[0].props["aria-expanded"] === "true");
  // 反过来：在跑的那段默认摊开，用户手动收起也要认。
  const openRef2 = { value: {} };
  const runOpen = api.lingerChatMirrorLiveRender(chatSnap, running, rootRef, true, false, openRef2);
  check("在跑的段该默认摊开", classesOf(runOpen).has("linger-ui-mirror__step"));
  nodesWith(runOpen, "linger-ui-mirror__live-head")[0].props.onClick();
  check("在跑的段用户收起了还硬摊着",
    !classesOf(api.lingerChatMirrorLiveRender(chatSnap, running, rootRef, true, false, openRef2)).has("linger-ui-mirror__step"));

  // 去重：正文同时是 wait_for_user_input 的 message（= 聊天气泡本身）时只留一份。
  // 实测（40 个最大的对话 / 13508 条正文 / 1032 对相邻 wait）整体 3 对重复，
  // 但那 3 对全在同一个对话里且那个对话 3 对全中——看会话怎么用，不是「几乎不发生」。
  check("指纹该只留字母数字与汉字（两边一个带 Markdown 标记就判不出来了）",
    api.lingerMirrorEchoPrint("**好了**——打包在 17:33:52 就完成了") ===
      api.lingerMirrorEchoPrint("好了，打包在 17:33:52 就完成了"),
    api.lingerMirrorEchoPrint("**好了**——打包在 17:33:52 就完成了"));
  check("太短的话不该拿来当指纹（「好的」满世界都是）", api.lingerMirrorEchoPrint("好的") === "");
  const echoBody = "打包早在 17:33:52 就完成了，是我断错了：那个后台任务的状态显示卡在 17:29";
  const session = { messages: [{ role: "assistant", body: echoBody }, { role: "user", body: "好了么" }] };
  const echoes = api.lingerMirrorChatEchoes(session);
  check("聊天气泡的指纹该收进来", echoes.has("a:" + api.lingerMirrorEchoPrint(echoBody)),
    [...echoes].join());
  check("短用户句该进 exact 键（Linger 发过的「可行」也要滤掉镜像那一只）",
    echoes.has("u:exact:好了么"), [...echoes].join());
  check("短用户句不该当成长指纹", !echoes.has("u:" + api.lingerMirrorEchoPrint("好了么")));
  const echoStep = { bubbleId: "t9", kind: "text", label: "回复", detail: echoBody };
  const keptStep = { bubbleId: "t8", kind: "text", label: "回复", detail: "这是另一段完全不同的回答内容，不该被滤掉" };
  const dropped = api.lingerMirrorDropEchoes([settled[1], echoStep, keptStep], echoes);
  check("同一段话画了两遍（一遍聊天气泡、一遍镜像正文）",
    !dropped.includes(echoStep), dropped.map((s) => s.bubbleId).join());
  check("不相干的正文被误滤了", dropped.includes(keptStep));
  check("工具步不该被去重碰到", dropped.includes(settled[1]));
  // 这条比去重本身更要紧：用户直接在 Cursor 里对话、根本没调 MCP 工具时，
  // linger 侧一条消息都没有，镜像是**唯一**来源，一步都不许滤。
  const noChat = api.lingerMirrorChatEchoes({ messages: [] });
  check("没有聊天消息时镜像是唯一来源，不许滤",
    api.lingerMirrorDropEchoes([echoStep, keptStep], noChat).length === 2);
  check("会话压根没 messages 时也不许滤",
    api.lingerMirrorDropEchoes([echoStep], api.lingerMirrorChatEchoes(null)).length === 1);
  check("一条都没摘就该把原数组还回去（省一次白 diff）",
    api.lingerMirrorDropEchoes([keptStep], echoes) !== null &&
      api.lingerMirrorDropEchoes([keptStep], echoes).length === 1);
  const userEchoBody = "红色框中的输入框周围有黑色的线条去掉，这是一句够长的用户话";
  const userSession = { messages: [{ role: "user", body: userEchoBody }] };
  const userEchoes = api.lingerMirrorChatEchoes(userSession);
  const userStep = { bubbleId: "u-echo", kind: "user", label: "你", detail: userEchoBody };
  const otherUser = { bubbleId: "u-keep", kind: "user", label: "你", detail: "这是另一句完全不同的用户话，不该被滤掉" };
  const shortUser = { bubbleId: "u-short", kind: "user", label: "你", detail: "好了么" };
  const droppedUsers = api.lingerMirrorDropEchoes([userStep, otherUser, shortUser, echoStep], userEchoes);
  check("落库用户句还在镜像里再画一遍", !droppedUsers.includes(userStep), droppedUsers.map((s) => s.bubbleId).join());
  check("不相干的用户步被误滤了", droppedUsers.includes(otherUser));
  check("短用户句没对上 exact 键也被滤了", droppedUsers.includes(shortUser));
  check("用户去重不该把助手正文误滤", droppedUsers.includes(echoStep));
  const shortOnly = api.lingerMirrorChatEchoes({ messages: [{ role: "user", body: "好了么" }] });
  check("短用户句对上 exact 就该滤",
    api.lingerMirrorDropEchoes([shortUser], shortOnly).length === 0);
  const leakBody = "当前展开折叠图标样式美化一下";
  check("user_query 包裹该剥成净句",
    api.lingerMirrorUserPlain("<user_query>\n" + leakBody + "\n</user_query>") === leakBody,
    api.lingerMirrorUserPlain("<user_query>\n" + leakBody + "\n</user_query>"));
  check("普通用户句剥壳就是 trim", api.lingerMirrorUserPlain("  " + leakBody + "  ") === leakBody);
  const mentionQuery = "为什么 <user_query> 那种消息会显示出来？";
  check("正文中间提到 user_query 不该剥", api.lingerMirrorUserPlain(mentionQuery) === mentionQuery);
  const leakSession = { messages: [{ role: "user", body: leakBody }] };
  const leakEchoes = api.lingerMirrorChatEchoes(leakSession);
  check("长用户句也该进 exact 键（只靠指纹会对不上带标签的镜像）",
    leakEchoes.has("u:exact:" + leakBody), [...leakEchoes].join());
  const leakStep = { bubbleId: "u-leak", kind: "user", label: "你", detail: leakBody };
  const leakWrapped = {
    bubbleId: "u-wrap",
    kind: "user",
    label: "你",
    detail: "<user_query>\n" + leakBody + "\n</user_query>"
  };
  const leakOther = { bubbleId: "u-other", kind: "user", label: "你", detail: "另一句完全不同的用户话不该被滤" };
  const leakDropped = api.lingerMirrorDropEchoes([leakStep, leakWrapped, leakOther], leakEchoes);
  check("截图那句还在镜像里再画一遍", !leakDropped.includes(leakStep), leakDropped.map((s) => s.bubbleId).join());
  check("带 user_query 包裹的同一句没摘掉", !leakDropped.includes(leakWrapped), leakDropped.map((s) => s.bubbleId).join());
  check("不相干的用户步被这句误滤了", leakDropped.includes(leakOther));
  const imagePlain = "可以提供邮箱的refreshid、邮箱token";
  const imageBody = "![shot.png](data:image/png;base64,QUJD)\n\n" + imagePlain;
  check("带图落盘该剥成净句",
    api.lingerMirrorUserPlain(imageBody) === imagePlain,
    api.lingerMirrorUserPlain(imageBody));
  check("图行夹在两句中间只丢掉图行",
    api.lingerMirrorUserPlain("先看这句\n![shot.png](data:image/png;base64,QUJD)\n再看这句")
      === "先看这句\n再看这句");
  const imageEchoes = api.lingerMirrorChatEchoes({ messages: [{ role: "user", body: imageBody }] });
  const imageStep = { bubbleId: "u-img", kind: "user", label: "你", detail: imagePlain };
  const imageOther = { bubbleId: "u-img-keep", kind: "user", label: "你", detail: "另一句完全不同的用户话不该被滤" };
  const imageDropped = api.lingerMirrorDropEchoes([imageStep, imageOther], imageEchoes);
  check("落盘是图加净句时镜像净句还在再画一遍",
    !imageDropped.includes(imageStep), imageDropped.map((s) => s.bubbleId).join());
  check("带图去重不该把另一句用户步误滤", imageDropped.includes(imageOther));
  // 指纹集合按会话记一份：消息之间每个间隙都是一个组件，各自重扫一遍
  // 就是按「间隙数 × 消息数」收费。
  const memoSession = { messages: [{ id: "m1", role: "assistant", body: echoBody }] };
  const first = api.lingerMirrorEchoesFor(memoSession);
  check("同一份消息该复用同一个指纹集合", api.lingerMirrorEchoesFor(memoSession) === first,
    "每个间隙各算一遍就是按「间隙数 × 消息数」收费");
  memoSession.messages.push({ id: "m2", role: "assistant", body: "又说了一段全新的内容在这里" });
  check("来了新消息还在用旧的指纹集合", api.lingerMirrorEchoesFor(memoSession) !== first);
  check("新消息的指纹该收进来", api.lingerMirrorEchoesFor(memoSession).size === 2);
  // 最后一条被改写（流式写入时会）也得重算——只看条数会漏掉这一种。
  const beforeGrow = api.lingerMirrorEchoesFor(memoSession);
  memoSession.messages[1].body += "，而且还补了一大段后续";
  check("最后一条被改写了还在用旧的指纹集合",
    api.lingerMirrorEchoesFor(memoSession) !== beforeGrow);

  // 进行中要转圈：工具没落定、思考没时长都算还在跑。
  check("loading 的工具还在跑", api.lingerMirrorStepBusy({ kind: "tool", status: "loading" }) === true);
  check("completed 的工具不该再转", api.lingerMirrorStepBusy({ kind: "tool", status: "completed" }) === false);
  check("error 的工具不该再转", api.lingerMirrorStepBusy({ kind: "tool", status: "error" }) === false);
  check("没时长的思考算还在想", api.lingerMirrorStepBusy({ kind: "think" }) === true);
  check("有时长的思考已经想完了", api.lingerMirrorStepBusy({ kind: "think", durationMs: 1200 }) === false);
  check("正文不转圈", api.lingerMirrorStepBusy({ kind: "text" }) === false);

  // 工具名翻成人话（只在渲染这一层翻，过滤跑在前面看到的还是原名）。
  const toolStep = (label) => ({ kind: "tool", label, bubbleId: "x", detail: "d", status: "completed" });
  check("工具名该显示成人话", api.lingerMirrorToolLabel(toolStep("read_file_v2")) === "读取");
  check("跑命令该显示成人话", api.lingerMirrorToolLabel({
    kind: "tool", label: "run_terminal_command_v2", bubbleId: "x", detail: "", status: "completed",
  }) === "运行");
  check("MCP 工具该只留尾段那个工具名",
    api.lingerMirrorToolLabel(toolStep("mcp-linger-wait_for_user_input")) === "MCP · wait_for_user_input",
    api.lingerMirrorToolLabel(toolStep("mcp-linger-wait_for_user_input")));
  check("认不出的工具该原样显示，不许瞎猜一个名字",
    api.lingerMirrorToolLabel(toolStep("some_tool_cursor_adds_next_month")) === "some_tool_cursor_adds_next_month");
  // 第五轮真机自检补的：这几个原先没名字，过程行上顶着 `update_current_step` 这种原名，
  // 后端也没有摘要映射，于是整份参数 JSON 铺在右边。真库频次 376/106/53/46/14/8。
  for (const [raw, want] of [
    ["update_current_step", "进度"],
    ["web_search", "联网搜索"],
    ["web_fetch", "抓网页"],
    ["search_conversations", "查历史对话"],
    ["create_plan", "写计划"],
    ["switch_mode", "切模式"],
  ]) {
    check(`${raw} 该显示成人话`, api.lingerMirrorToolLabel(toolStep(raw)) === want,
      api.lingerMirrorToolLabel(toolStep(raw)));
  }
  check("思考/正文不该被工具名表碰",
    api.lingerMirrorToolLabel({ kind: "think", label: "思考" }) === "思考" &&
    api.lingerMirrorToolLabel({ kind: "text", label: "回复" }) === "回复");
  // 翻译只能发生在渲染层：过滤 wait_for_user_input 那一步靠的是原名，不能被翻掉。
  check("翻人话不能把 wait_for_user_input 的过滤搞坏",
    !api.lingerChatMirrorSteps(chatSnap, 0, Infinity).some((s) => s.label.includes("wait_for_user_input")));
  const named = api.lingerChatMirrorStepRow(toolStep("read_file_v2"), false);
  check("行里该画人话名", textOf(named).includes("读取"), textOf(named));
  check("原名要挂在 title 上，别把「跑了哪个工具」弄丢", named.props && named.props.title === "read_file_v2",
    JSON.stringify(named.props));
  const busyRow = api.lingerChatMirrorStepRow({ bubbleId: "b", kind: "tool", label: "edit_file_v2", status: "loading", detail: "" }, false);
  check("进行中的行要挂 --busy（转圈全靠它）", classesOf(busyRow).has("linger-ui-mirror__step--busy"));

  // 任务②：在 Cursor 里敲的消息与 Linger 用户气泡同一套皮（头像 + 「你」+ 时间）。
  const youRow = api.lingerChatMirrorStepRow({ bubbleId: "u1", kind: "user", label: "你", detail: "当前等待用户时间是多少？" }, false);
  check("用户步该走右侧气泡", classesOf(youRow).has("linger-ui-mirror__you"));
  check("用户步该挂聊天气泡同行类", classesOf(youRow).has("linger-ui-msg-row") && classesOf(youRow).has("user"));
  check("用户步该有气泡本体", classesOf(youRow).has("linger-ui-mirror__you-bubble") && classesOf(youRow).has("linger-ui-bubble-wrap"));
  check("用户步不该再混进左侧步骤行", !classesOf(youRow).has("linger-ui-mirror__step"));
  check("用户步该画「你」", textOf(youRow).includes("你"), textOf(youRow));
  check("用户步的正文要还在", textOf(youRow).includes("当前等待用户时间是多少？"));
  let youAvatar = null;
  walk(youRow, (n) => {
    if (n.tag === "img" && n.props && n.props.class === "linger-ui-avatar") youAvatar = n;
  });
  check("用户步该有头像", !!(youAvatar && youAvatar.props.src === "/avatars/linger-01.svg"), JSON.stringify(youAvatar && youAvatar.props));
  const youTimed = api.lingerChatMirrorStepRow({
    bubbleId: "u2", kind: "user", label: "你", detail: "带时间", _ts: 1_720_000_000_000,
  }, false);
  check("有 _ts 时该画出相对时间", textOf(youTimed).includes("相对时间"), textOf(youTimed));

  // 文件修改的 +N −M。后端取不到就给 null——那时候一个徽标都不该画。
  const withDiff = api.lingerChatMirrorStepRow(
    { bubbleId: "e1", kind: "tool", label: "edit_file_v2", status: "completed", detail: "a.rs", added: 12, removed: 3 }, false);
  check("文件修改该显示加了多少行", textOf(withDiff).includes("+12"), textOf(withDiff));
  check("文件修改该显示删了多少行", textOf(withDiff).includes("−3"), textOf(withDiff));
  check("减号得用 U+2212，不是 hyphen", textOf(withDiff).includes("−") && !textOf(withDiff).includes("-3"));
  check("徽标要有自己的类名", classesOf(withDiff).has("linger-ui-mirror__diff"));
  const noDiff = api.lingerChatMirrorStepRow(
    { bubbleId: "e2", kind: "tool", label: "read_file_v2", status: "completed", detail: "a.rs" }, false);
  check("没行数就别画徽标", !classesOf(noDiff).has("linger-ui-mirror__diff"));
  check(
    "行数是 null 时画成了 +0——Number(null) 是 0，这会把「没数据」说成「一行都没改」",
    api.lingerMirrorDiffBadge({ added: null, removed: null }) === null
  );
  check("只有加没有删也要画", textOf(api.lingerChatMirrorStepRow(
    { bubbleId: "e3", kind: "tool", label: "edit_file_v2", detail: "", added: 7, removed: null }, false)).includes("+7"));
  check("0 行也要画出来（改了文件但净增 0 行 ≠ 没数据）",
    textOf(api.lingerChatMirrorStepRow({ bubbleId: "e4", kind: "tool", label: "edit_file_v2", detail: "", added: 0, removed: 0 }, false)).includes("+0"));

  // 漂移 / 读库失败报在 live 那一份上（历史间隙静默），且绝不能退化成空白——
  // 空白会被读成「这个会话没干活」。
  const driftLive = api.lingerChatMirrorLiveRender({ composerId: "c1", drift: "Cursor 可能升级过", steps: [] }, [], rootRef, false);
  check("live 的漂移要报出来", textOf(driftLive).includes("Cursor 可能升级过"), textOf(driftLive));
  const quietGap = api.lingerChatMirrorGapRender({ composerId: "c1", drift: "Cursor 可能升级过", steps: [] }, [], { value: false }, rootRef);
  check("历史间隙不重复报漂移", quietGap && quietGap.kind === "comment");
  const errLive = api.lingerChatMirrorLiveRender({ composerId: "c1", error: "database is locked", steps: [] }, [], rootRef, false);
  check("live 的读库失败要报出来", textOf(errLive).includes("database is locked"));

  // 当前回合顶到窗口开头时提示省略数——历史间隙报不出对得上号的数，不报。
  const windowSnap = { ...chatSnap, totalSteps: 210 };
  const fromStart = api.lingerChatMirrorSteps(windowSnap, 0, Infinity);
  const withMore = api.lingerChatMirrorLiveRender(windowSnap, fromStart, rootRef, false);
  check("live 顶到窗口开头该提示省略", textOf(withMore).includes("已省略"), textOf(withMore));
  const midLive = api.lingerChatMirrorLiveRender(windowSnap, picked, rootRef, false);
  check("没顶到窗口开头就不该报省略", !textOf(midLive).includes("已省略"), textOf(midLive));

  // 当前回合从哪儿开始：最后一条消息的 ts。`Bl` 内部拿不到模板那份可见消息数组，
  // 组件自己从 store 取，这个取法必须和模板那份一致。
  check("最后一条消息的 ts 就是当前回合的起点",
    api.lingerChatMirrorLastTs({ messages: [{ ts: 100 }, { ts: 300 }] }) === 300);
  check("没消息时整段都算当前回合", api.lingerChatMirrorLastTs({ messages: [] }) === 0);
  check("没会话也不该炸", api.lingerChatMirrorLastTs(null) === 0);
  check("助手收尾后只有思考是孤儿",
    api.lingerChatMirrorOrphanAfterAssistant(
      { messages: [{ role: "assistant", ts: 10 }] },
      [{ kind: "think", bubbleId: "t1" }]
    ) === true);
  check("镜像里有 user 步不是孤儿",
    api.lingerChatMirrorOrphanAfterAssistant(
      { messages: [{ role: "assistant", ts: 10 }] },
      [{ kind: "user", bubbleId: "u1" }, { kind: "think", bubbleId: "t1" }]
    ) === false);
  check("最后一条是 user 不是孤儿",
    api.lingerChatMirrorOrphanAfterAssistant(
      { messages: [{ role: "user", ts: 10 }] },
      [{ kind: "think", bubbleId: "t1" }]
    ) === false);
  check("没有消息不是孤儿",
    api.lingerChatMirrorOrphanAfterAssistant({ messages: [] }, [{ kind: "think", bubbleId: "t1" }]) === false);
  check("没会话也不是孤儿",
    api.lingerChatMirrorOrphanAfterAssistant(null, [{ kind: "think", bubbleId: "t1" }]) === false);
  check("回复落地后还挂着的 use_tool 是收尾等待",
    api.lingerChatMirrorClosingWait([
      { kind: "think", bubbleId: "t1", durationMs: 1, detail: "call wait" },
      { kind: "tool", bubbleId: "u1", label: "use_tool", status: "loading" },
    ]) === true);
  check("回复落地后还有别的工具就不是收尾等待",
    api.lingerChatMirrorClosingWait([
      { kind: "tool", bubbleId: "r1", label: "read_file", status: "loading" },
    ]) === false);
  const waitRuntime = { status: "waitingUser" };
  check("等待中且最后一条是助手，过程尾该让开",
    api.lingerChatMirrorHoldForWait({ messages: [{ role: "assistant" }] }, waitRuntime) === true);
  check("回复中不该按等待把过程藏起来",
    api.lingerChatMirrorHoldForWait({ messages: [{ role: "assistant" }] }, { status: "replying" }) === false);
  check("最后一条是用户时过程还要留着",
    api.lingerChatMirrorHoldForWait({ messages: [{ role: "user" }] }, waitRuntime) === false);
  check("Grok Bot 在线空闲不是等人回",
    api.lingerChatMirrorHoldForWait({ id: "grokbot-1", messages: [{ role: "assistant" }] }, waitRuntime) === false);
  check("idleOnline 不按等待藏过程",
    api.lingerChatMirrorHoldForWait({ messages: [{ role: "assistant" }] }, { status: "waitingUser", idleOnline: true }) === false);
  check("没有运行态不藏过程",
    api.lingerChatMirrorHoldForWait({ messages: [{ role: "assistant" }] }, null) === false);
  const lateTurn = [
    { role: "user", ts: 100 },
    { role: "assistant", ts: 200 },
    { role: "user", ts: 300 },
  ];
  const lateGap = api.lingerChatMirrorGapBounds(lateTurn, 1);
  check("回复和下一次提问之间的过程收到回复上面",
    lateGap && lateGap.afterTs === 100 && lateGap.beforeTs === 300 && lateGap.ownTs === 200);
  check("紧跟回复的用户消息不再垫同一段",
    api.lingerChatMirrorGapBounds(lateTurn, 2) === null);
  check("最后一条是回复时过程伸到末尾",
    api.lingerChatMirrorGapBounds([
      { role: "user", ts: 100 },
      { role: "assistant", ts: 200 },
    ], 1).beforeTs === Infinity);
  check("回复后面没有新的用户步时尾巴让给上面的间隙",
    api.lingerChatMirrorReplyOwnsTail(
      { messages: [{ role: "assistant", ts: 200 }] },
      [{ kind: "tool", bubbleId: "g1", label: "read_file", status: "completed", _ts: 250 }]
    ) === true);
  check("回复后面有用户步时尾巴还要画",
    api.lingerChatMirrorReplyOwnsTail(
      { messages: [{ role: "assistant", ts: 200 }] },
      [{ kind: "user", bubbleId: "u1", _ts: 250 }]
    ) === false);
  check("不足半秒不写成 0s", api.lingerMirrorStepDuration(1) === "");
  check("够半秒才写时长", api.lingerMirrorStepDuration(800) === " · 0.8s");

  // 渲染层的静态锚点：消息 v-for 里接了间隙组件、消息列表不读快照、
  // live 间隙排在「正在回复」指示器前面、工具条挂了开关。
  const codeOnly = text.replace(/^[ \t]*\/\/.*$/gm, "");
  const msgLoop = codeOnly.indexOf("_0x1d25d8(_0x2eff87(_0x5b1033)");
  check("找不到消息列表的 v-for，锚点得跟着新符号重接", msgLoop >= 0);
  const msgLoopEnd = codeOnly.indexOf("responding_sessions.has", msgLoop);
  const msgRegion = msgLoop >= 0 && msgLoopEnd > msgLoop ? codeOnly.slice(msgLoop, msgLoopEnd) : "";
  check("消息 v-for 里没接间隙组件", msgRegion.includes("LingerChatMirrorGap"));
  check(
    "消息列表的渲染里读起了聊天镜像快照——快照每 250ms 一变，整张消息列表都会重渲染",
    msgRegion !== "" && !msgRegion.includes("ChatMirrorFeed.snap")
  );
  // 独立那份必须排在打字指示器**前面**：它画的是「到最后一条用户消息为止」那一截，
  // 用户气泡靠这个顺序才落在当前回合的过程气泡上方（时间线顺序）。
  check("live 那一份没排在打字指示器前面", msgRegion.includes("chat-mirror-tail"));
  // 两份 live 的分工：以最后一条用户消息为界一刀切开，谁也不画对方那一截。
  const liveAt = codeOnly.indexOf("lingerChatMirrorLastTs(_0xstore");
  // 等待让开那一支插在孤儿判断前面，窗口跟着加长，旧锚点仍要落在同一段里。
  const liveBody = liveAt >= 0 ? codeOnly.slice(liveAt, liveAt + 4200) : "";
  check("找不到 live 组件的取步骤处，锚点得跟着新符号重接", liveAt >= 0);
  check("live 那两份没按最后一条用户消息分工——用户消息会留在助手气泡里，或者同一段画两遍",
    liveBody.includes("lingerChatMirrorLastUserAt") &&
    liveBody.includes("slice(0, _0xcut + 1)") &&
    liveBody.includes("slice(_0xcut + 1)"));
  check("solo 非 typing 没挡住助手气泡后的孤儿思考",
    liveBody.includes("lingerChatMirrorOrphanAfterAssistant"));
  check("离线/非回复中时不该用残留 loading 步画 solo 忙碌态",
    liveBody.includes('status === "replying"') &&
    liveBody.includes("lingerChatMirrorHasLiveProcess") &&
    liveBody.includes("lingerChatMirrorClosingWait"));
  check("等待回复时没把已经落地的助手气泡下面的过程尾让开",
    liveBody.includes("lingerChatMirrorHoldForWait"));
  check("回复上面的间隙没把落盘之后的步骤收回去",
    liveBody.includes("lingerChatMirrorReplyOwnsTail"));
  check("工具条没挂过程镜像开关", codeOnly.indexOf("LingerChatMirrorToggle)") >= 0);

  // 过程要长在「正在回复」那个气泡**内部**：注入点在 linger-ui-typing-bubble 的子数组里，
  // 而且必须排在三个点（linger-ui-typing-inner）**前面**——点留在最下面才读得出「还在跑」。
  // 这一段是编译产物里的 SFC，extract() 捞不出来，只有静态锚点能守。
  {
    const bubble = codeOnly.indexOf("linger-ui-bubble-wrap linger-ui-typing-bubble");
    const dots = codeOnly.indexOf("linger-ui-typing-inner", bubble);
    const injected = codeOnly.indexOf("LingerChatMirrorLive", bubble);
    check("找不到打字气泡，锚点得跟着新符号重接", bubble >= 0 && dots > bubble);
    check("过程没长在「正在回复」气泡里", injected > bubble && injected < dots,
      `bubble=${bubble} injected=${injected} dots=${dots}`);
    check("注入的得是组件 vnode（createVNode 才会进 dynamicChildren，元素 vnode 不一定）",
      codeOnly.indexOf("_0x534225(LingerChatMirrorLive)") >= 0);
    // 取消只能点底部命中层。handler 若还挂在气泡 props 上，过程里点文件会冒泡成取消。
    const caret = codeOnly.indexOf("linger-ui-bubble-caret", bubble);
    const bubbleProps = caret > bubble ? codeOnly.slice(bubble, caret) : "";
    for (const on of ["onMouseenter", "onMouseleave", "onClick"]) {
      check(`打字气泡 props 上不该再有 ${on}——过程点文件会误触取消`, !bubbleProps.includes(on));
    }
    const hit = codeOnly.indexOf("linger-ui-typing-cancel-hit", bubble);
    check("找不到取消命中层", hit >= 0);
    const hitSlice = hit >= 0 && dots > hit ? codeOnly.slice(hit, dots) : "";
    for (const on of ["onMouseenter", "onMouseleave", "onClick"]) {
      check(`取消命中层上的 ${on} 没了——取消回复会失灵`, hitSlice.includes(on));
    }
    check("命中层必须在过程后面，过程不能包进取消控件", hit > injected);
  }

  // 样式真有人写：结构类在 linger-panel.css，动效在 linger-motion.css，都是全局加载的。
  {
    const panelCss = fs.readFileSync(path.join(__dirname, "..", "frontend", "assets", "linger-panel.css"), "utf8");
    for (const cls of [
      "linger-ui-mirror__head", "linger-ui-mirror__step", "linger-ui-mirror__notice", "linger-ui-mirror--live",
      "linger-ui-mirror--inbubble", "linger-ui-mirror--solo", "linger-ui-mirror__you", "linger-ui-mirror__you-bubble",
      "linger-ui-mirror__diff", "linger-ui-mirror__plus", "linger-ui-mirror__minus", "linger-ui-mirror__spin",
      "linger-ui-mirror__live-head", "linger-ui-mirror__name", "linger-ui-mirror-live",
      "linger-ui-mirror-live--solo", "linger-ui-mirror-live--inbubble",
      "linger-ui-mirror__live-head--open", "linger-ui-mirror__done-more", "linger-ui-mirror__reply", "linger-ui-mirror__reply--plain",
      // 分形态展现（8e2 / 8k 那批）。
      "linger-ui-mirror__icon", "linger-ui-mirror__step--expandable", "linger-ui-mirror__step--open",
      "linger-ui-mirror__ebody", "linger-ui-mirror__ebody-cut", "linger-ui-mirror__diffview",
      "linger-ui-mirror__diffline--add", "linger-ui-mirror__diffline--del", "linger-ui-mirror__diffno",
      "linger-ui-mirror__diffsign", "linger-ui-mirror__difftext",
      "linger-ui-mirror__term", "linger-ui-mirror__term-cmd", "linger-ui-mirror__term-out",
      "linger-ui-mirror__term--inline", "linger-ui-mirror__term-bin", "linger-ui-mirror__term-out--peek",
      "linger-ui-mirror__term-out--running", "linger-ui-mirror__term-foot", "linger-ui-mirror__file",
      "linger-ui-mirror__pattern", "linger-ui-mirror__meta",
      "linger-ui-mirror__filecard", "linger-ui-mirror__filecard--inline", "linger-ui-mirror__filecard-path",
      "linger-ui-mirror__filecard-path--open",
      "linger-ui-mirror__searchcard", "linger-ui-mirror__searchcard--inline", "linger-ui-mirror__searchcard-pattern",
      "linger-ui-mirror__quote", "linger-ui-mirror__quote-text", "linger-ui-mirror__result",
      "linger-ui-mirror__step--think-bare",
    ]) {
      check(`渲染里挂了 .${cls}，样式表里却没有它`, panelCss.indexOf(cls) >= 0);
    }
    // 差异行不能 trim：后端特意保住缩进，样式再 pre 才真到屏幕上。
    check("差异行没保住缩进（white-space: pre）",
      /\.linger-ui-mirror__difftext\s*\{[^}]*white-space:\s*pre\b/.test(panelCss));
    // 展开块得有高度上限，不然一个 200 行的 diff 会把整段过程顶出屏。
    check("差异块没有高度上限", /\.linger-ui-mirror__diffview\s*\{[^}]*max-height/.test(panelCss));
    check("终端输出没有高度上限", /\.linger-ui-mirror__term-out\s*\{[^}]*max-height/.test(panelCss));
    check("过程卡片还有高度上限", !/\.linger-ui-mirror--live\s*\{[^}]*max-height/.test(panelCss));
    check("过程卡片还能自己滚", !/\.linger-ui-mirror--live\s*\{[^}]*overflow-y:\s*auto/.test(panelCss));
    check("live 里差异还在自己滚",
      /\.linger-ui-mirror--live \.linger-ui-mirror__diffview[\s\S]*?max-height:\s*none/.test(panelCss));
    check("live 文件卡差异不再自己滚",
      /\.linger-ui-mirror--live \.linger-ui-mirror__filecard \.linger-ui-mirror__diffview[\s\S]*?\{[^}]*overflow:\s*hidden/.test(panelCss));
    check("悬浮编辑器样式丢了", panelCss.includes("linger-ui-mirror-hover") && panelCss.includes("linger-ui-mirror-hover--plan"));
    check("过程卡片自己又加上了纵向滚动", !/\.linger-ui-mirror--live\s*\{[^}]*overflow-y\s*:/.test(panelCss));
    check("文件卡没有 hover",
      /\.linger-ui-mirror__filecard--inline:hover\s*\{/.test(panelCss));
    check("思考摘要仍被限制为三行",
      /\.linger-ui-mirror--live \.linger-ui-mirror__step--think:not\(\.linger-ui-mirror__step--open\) \.linger-ui-mirror__detail\s*\{[^}]*max-height:\s*none/.test(panelCss)
      && /\.linger-ui-mirror--live \.linger-ui-mirror__step--think:not\(\.linger-ui-mirror__step--open\) \.linger-ui-mirror__detail\s*\{[^}]*overflow:\s*visible/.test(panelCss));
    check("live 文件预览加载时还会一高一矮",
      /\.linger-ui-mirror--live \.linger-ui-mirror__filecard \.linger-ui-mirror__file-reveal-clip\s*\{[^}]*min-height:\s*120px/.test(panelCss));
    check("live 终端输出还会把列表撑高又缩回去",
      /\.linger-ui-mirror--live \.linger-ui-mirror__term-out--peek,\s*\.linger-ui-mirror--live \.linger-ui-mirror__term-out--running\s*\{[^}]*min-height:\s*120px/.test(panelCss)
      && /\.linger-ui-mirror--live \.linger-ui-mirror__term-out--running\s*\{[^}]*max-height:\s*120px/.test(panelCss));
    check("有过程的打字气泡还在裁切",
      /\.linger-ui-bubble-wrap\.linger-ui-typing-bubble:has\(\.linger-ui-mirror-live--inbubble\)\s*\{[^}]*overflow:\s*visible/.test(panelCss));
    check("有过程的打字气泡还在跟着字涨宽",
      /\.linger-ui-bubble-wrap\.linger-ui-typing-bubble:has\(\.linger-ui-mirror-live--inbubble\)\s*\{[^}]*width:\s*100%/.test(panelCss));
    check("有过程的打字气泡按下还会缩",
      /\.linger-ui-bubble-wrap\.linger-ui-typing-bubble:has\(\.linger-ui-mirror-live--inbubble\):active\s*\{[^}]*transform:\s*none/.test(panelCss));
    check("命令文本没让出折行宽度",
      /\.linger-ui-mirror__term-cmd-text\s*\{[^}]*flex:\s*1/.test(panelCss));
    // 字号：11.846px 铺满一屏读不了（用户明说的第二条）。三档拉开层级——
    // 正文 fs-13（与聊天气泡同档）> 过程 fs-12 > 细节 fs-11。
    const ruleOf = (sel) => {
      const at = panelCss.indexOf(sel + " {");
      return at < 0 ? "" : panelCss.slice(at, panelCss.indexOf("}", at));
    };
    check("行内终端块缩进不是 18px", /18px/.test(ruleOf(".linger-ui-mirror__term--inline")),
      ruleOf(".linger-ui-mirror__term--inline"));
    check("行内文件块缩进不是 18px", /18px/.test(ruleOf(".linger-ui-mirror__filecard--inline")),
      ruleOf(".linger-ui-mirror__filecard--inline"));
    check("行内搜索块缩进不是 18px", /18px/.test(ruleOf(".linger-ui-mirror__searchcard--inline")),
      ruleOf(".linger-ui-mirror__searchcard--inline"));
    check("名字行没允许 chip 换行", /flex-wrap:\s*wrap/.test(ruleOf(".linger-ui-mirror__label")),
      ruleOf(".linger-ui-mirror__label"));
    check("npx 着色类没有暖黄", /#e3b341/.test(ruleOf(".linger-ui-mirror__term-bin")),
      ruleOf(".linger-ui-mirror__term-bin"));
    check("过程还在用 fs-11 铺满", /font-size:\s*var\(--linger-ui-fs-12\)/.test(ruleOf(".linger-ui-mirror")),
      ruleOf(".linger-ui-mirror"));
    check("正文没跟聊天气泡同档（fs-13）", /font-size:\s*var\(--linger-ui-fs-13\)/.test(ruleOf(".linger-ui-mirror__reply")),
      ruleOf(".linger-ui-mirror__reply"));
    check("细节没压到正文下面一档", /font-size:\s*var\(--linger-ui-fs-11\)/.test(ruleOf(".linger-ui-mirror__detail")),
      ruleOf(".linger-ui-mirror__detail"));
    // 正文不该套灰盒子：那是「过程」的标记，套上去它就又变成一条日志了。
    check("正文套了背景，跟过程块混成一样", !/background/.test(ruleOf(".linger-ui-mirror__reply")),
      ruleOf(".linger-ui-mirror__reply"));
    // 抬头是按钮，得把浏览器那套默认样式拆掉，否则一行灰底带边框的按钮。
    check("折叠按钮没拆掉浏览器默认样式", /border:\s*none/.test(ruleOf(".linger-ui-mirror__live-head")),
      ruleOf(".linger-ui-mirror__live-head"));
    // 打字气泡本体是别人的 scoped 样式（min-width/居中/一行三个点）。有过程时得改成
    // 竖排，否则过程会跟三个点挤在同一行。`:has()` 是应用自己的 CSS 里已经在用的。
    // 钩外层容器而不是过程块：这一轮正文成了容器的兄弟，「只有一段回答、
    // 一个工具都没跑」的回合里过程块根本不存在，钩它就会把整段 Markdown
    // 塞进那颗居中的小药丸。容器只要镜像在渲染就一定在。
    check("没有把打字气泡改成竖排——过程会跟三个点挤成一行",
      /linger-ui-typing-bubble[^{]*:has\([^)]*linger-ui-mirror-live--inbubble/.test(panelCss));
    check("竖排的钩子挂在过程块上——只有正文没有工具的那种回合会漏",
      !/linger-ui-typing-bubble[^{]*:has\(\s*\.linger-ui-mirror--inbubble\s*\)/.test(panelCss));
    check("有过程时打字气泡还是手型——点过程像能取消",
      /\.linger-ui-bubble-wrap\.linger-ui-typing-bubble:has\([^)]*linger-ui-mirror-live--inbubble\)\s*\{[^}]*cursor:\s*default/.test(panelCss));
    check("取消命中层没有手型",
      /\.linger-ui-typing-cancel-hit\s*\{[^}]*cursor:\s*pointer/.test(panelCss));
    check("靠右那一支得真的靠右",
      /\.linger-ui-mirror__you\.linger-ui-msg-row\s*\{[^}]*flex-direction:\s*row-reverse/.test(panelCss),
      "任务②：镜像用户行要跟聊天气泡一样 row-reverse");
    const youBubble = ruleOf(".linger-ui-mirror__you-bubble");
    check("镜像「你」气泡还写死 GitHub 蓝", !/#58a6ff/.test(youBubble), youBubble);
    const shapeCss = fs.readFileSync(path.join(__dirname, "..", "frontend", "assets", "linger-shape.css"), "utf8");
    const shapeYou = (() => {
      const at = shapeCss.search(/\.linger-ui-msg-row\.user(?:\.user)? \.linger-ui-bubble-wrap(?:\.linger-ui-bubble-wrap)? \{/);
      return at < 0 ? "" : shapeCss.slice(at, shapeCss.indexOf("}", at));
    })();
    check("用户气泡没吃主题 accent", /--linger-ui-accent/.test(shapeYou), shapeYou);
    check("镜像用户行没吃用户气泡字色",
      /--linger-ui-user-bubble-text/.test(ruleOf(".linger-ui-mirror__you .linger-ui-bubble-wrap")),
      ruleOf(".linger-ui-mirror__you .linger-ui-bubble-wrap"));
    // 镜像正文里的图片：Cursor 库里的本机路径过不了消毒白名单，src 被摘掉后
    // 浏览器会画一个破图图标（真机实测两处 651×24 的破图行）。
    // `visibility: hidden` 是灭图标唯一管用的一招——display / font-size 都试过，图标照在。
    check("没有把没 src 的图收掉——正文里会留一行破图",
      /\.linger-ui-mirror__reply img:not\(\[src\]\)\s*\{[^}]*visibility:\s*hidden/.test(panelCss),
      "镜像正文里的 <img> 会被消毒摘掉 src");
    check("图标灭了，作者写的说明也跟着没了",
      /\.linger-ui-mirror__reply img:not\(\[src\]\)::after\s*\{[^}]*content:\s*"图："\s*attr\(alt\)/.test(panelCss),
      "alt 是作者写的说明，得留下");
    check("::after 忘了把 visibility 翻回来，说明也看不见",
      /\.linger-ui-mirror__reply img:not\(\[src\]\)::after\s*\{[^}]*visibility:\s*visible/.test(panelCss));
    check("思考还是三列工具行", /\.linger-ui-mirror__step--think\s*\{[^}]*flex-direction:\s*column/.test(panelCss),
      "思考应改成竖排引文块");
    check("思考块没有左边线", /\.linger-ui-mirror__step--think\s*\{[^}]*border-left/.test(panelCss));
    check("思考正文没斜排", /\.linger-ui-mirror__step--think \.linger-ui-mirror__detail\s*\{[^}]*font-style:\s*italic/.test(panelCss));
    check("工具行还是三列网格", /\.linger-ui-mirror__step\s*\{[^}]*flex-direction:\s*column/.test(panelCss),
      "工具行应改成上下叠");
    check("工具名还在 700 喊", /\.linger-ui-mirror__label\s*\{[^}]*font-weight:\s*500/.test(panelCss));
    check("结果行没有单独样式", /\.linger-ui-mirror__result\s*\{[^}]*linger-ui-text-muted/.test(panelCss));

    const motionCss = fs.readFileSync(path.join(__dirname, "..", "frontend", "assets", "linger-motion.css"), "utf8");
    for (const cls of ["linger-ui-mirror__step--busy", "linger-ui-mirror__step--active", "linger-ui-mirror__chevron", "linger-ui-mirror__term-chevron", "linger-ui-mirror__ebody"]) {
      check(`渲染里挂了 .${cls}，动效表里却没有它`, motionCss.indexOf(cls) >= 0);
    }
    check("新步骤没有进入动画", motionCss.includes("lingerMirrorStepIn"));
    check("进行中没有转圈动画", motionCss.includes("lingerMirrorSpin"));
    // 动的只能是 opacity / transform：这一块每 250ms 重画一次，动尺寸会把整张消息列表
    // 一起 reflow。同时关键帧里不许出现会触发布局的属性。
    const frames = motionCss.slice(motionCss.indexOf("@keyframes lingerMirrorStepIn"));
    check("步骤动画动了会触发重排的属性", !/@keyframes lingerMirror[\s\S]{0,400}?(height|width|margin|padding|top:|left:)\s*:/.test(frames));
    check("没照顾「减少动态效果」", motionCss.includes("prefers-reduced-motion"));
  }
}

// 9) 纯函数
check("valid 应为 ok 徽标", api.lingerTokenBadge({ verdict: "valid" }).tone === "ok");
check("unknown 不该报红", api.lingerTokenBadge({ verdict: "unknown" }).tone === "warn");
check("invalid 应报红", api.lingerTokenBadge({ verdict: "invalid" }).tone === "bad");
check("没填时应为 off", api.lingerTokenBadge(null).tone === "off");
check("查不到余额该给破折号", api.lingerBalanceText({}) === "剩余 —");
check("空状态该给空串", api.lingerRefundStatusText(null) === "");

// 10) 输入框上方那两个队列：身份必须分得开，每条等待要标出挂了多久。
//
// 病灶：两个面板的根类名原本一模一样（都是 `linger-ui-composer__queue`），主样式里也只有
// 这一组规则，于是「助手挂起的提问」和「我打的待发内容」长得没有区别——用户把前者
// 读成后者，以为自己的输入被错误入队。下面这一组钉死「它们不能再一样」。
{
  const waits = api.lingerQueueWaitsProps.class;
  const outbox = api.lingerQueueOutboxProps.class;
  const words = (s) => String(s).split(/\s+/).filter(Boolean);
  check("两个队列面板的类名又变成一样的了", waits !== outbox, `${waits} / ${outbox}`);
  // 基类丢了 = 主样式那组 flex 布局全掉，面板会塌成一行。
  check("等待面板丢了基类", words(waits).includes("linger-ui-composer__queue"), waits);
  check("待发面板丢了基类", words(outbox).includes("linger-ui-composer__queue"), outbox);
  check("等待面板缺 --waits 修饰类", words(waits).includes("linger-ui-composer__queue--waits"), waits);
  check("待发面板缺 --outbox 修饰类", words(outbox).includes("linger-ui-composer__queue--outbox"), outbox);

  const t0 = 1700000000000;
  const age = api.lingerWaitAgeText;
  check("0 秒该给 00:00", age(t0, t0) === "00:00", age(t0, t0));
  check("59 秒不该进位", age(t0, t0 + 59000) === "00:59", age(t0, t0 + 59000));
  check("42 分半该给 42:30", age(t0, t0 + 2550000) === "42:30", age(t0, t0 + 2550000));
  check("过一小时要进位成 h:mm:ss", age(t0, t0 + 3661000) === "1:01:01", age(t0, t0 + 3661000));
  // 没有 enqueuedAt 时宁可什么都不显示，也不能把 NaN:NaN 摆到界面上。
  for (const bad of [undefined, null, 0, "", NaN, "abc"]) {
    check(`enqueuedAt=${String(bad)} 该给空串`, age(bad, t0) === "", age(bad, t0));
  }
  // 快照比本地时钟新（机器刚校过时）：夹到 0，不能冒出负号。
  check("时钟回拨该夹到 00:00", age(t0 + 5000, t0) === "00:00", age(t0 + 5000, t0));

  check("阈值不是用户拍板的 10 分钟", api.LINGER_WAIT_STALE_MS === 600000, String(api.LINGER_WAIT_STALE_MS));
  check("刚来的那条不该算超龄", api.lingerWaitIsStale(t0, t0 + 30000) === false);
  check("挂满 10 分钟该算超龄", api.lingerWaitIsStale(t0, t0 + api.LINGER_WAIT_STALE_MS) === true);
  check("差一毫秒不该算超龄", api.lingerWaitIsStale(t0, t0 + api.LINGER_WAIT_STALE_MS - 1) === false);
  check("enqueuedAt 缺失不该算超龄", api.lingerWaitIsStale(null, t0) === false);

  // tooltip 是这一轮唯一告诉用户「怎么办」的地方。只说「已等待很久」等于没说。
  check("普通 tooltip 要带时长", api.lingerWaitAgeTitle(t0, t0 + 60000).includes("01:00"),
    api.lingerWaitAgeTitle(t0, t0 + 60000));
  const staleTitle = api.lingerWaitAgeTitle(t0, t0 + 2520000);
  check("超龄 tooltip 没教人怎么办", staleTitle.includes("移除"), staleTitle);
  check("没时长就不该给 tooltip", api.lingerWaitAgeTitle(null, t0) === "");

  const codeOnly = text.replace(/^[ \t]*\/\/.*$/gm, "");
  check("阈值常量的源码声明被改了", codeOnly.indexOf("var LINGER_WAIT_STALE_MS = 10 * 60 * 1000;") >= 0);
  // 渲染那一侧真的接上了没有：接不上的表现是时长永远不出现，而两个函数照样全绿。
  check("queue-item 没接上 lingerWaitIsStale",
    /"linger-ui-composer__queue-item--stale": lingerWaitIsStale\(/.test(codeOnly));
  check("时长没接上 lingerWaitAgeText", codeOnly.indexOf("lingerWaitAgeText(_0x1f291f.enqueuedAt") >= 0);
  check("tooltip 没接上 lingerWaitAgeTitle", codeOnly.indexOf("lingerWaitAgeTitle(_0x1f291f.enqueuedAt") >= 0);
  // 不读一下 tick，秒数就只在别的东西变化时才跳——看着像卡住了。
  check("渲染函数没读 tick，时长不会自己走秒", codeOnly.indexOf("_0x184aa4.tick;") >= 0);

  {
    const queueCss = fs
      .readFileSync(path.join(__dirname, "..", "frontend", "assets", "linger-queue.css"), "utf8")
      .replace(/\/\*[\s\S]*?\*\//g, "");
    const html = fs.readFileSync(path.join(__dirname, "..", "frontend", "index.html"), "utf8");
    check("index.html 没挂上 linger-queue.css，两个面板还是一个样", html.indexOf("linger-queue.css") >= 0);
    // 主样式那组带 [data-v-…]，是 (0,2,0)；裸类名 (0,1,0) 压不过。
    check("--stale 写成了裸类名(0,1,0)，压不过主样式的 (0,2,0)",
      /\.linger-ui-composer__queue-item--stale\.linger-ui-composer__queue-item--stale/.test(queueCss));
    check("时长写成了裸类名(0,1,0)",
      /\.linger-ui-composer__queue-age\.linger-ui-composer__queue-age/.test(queueCss));
    check("样式里写死了颜色，7 套主题里至少有几套会不对",
      !/:\s*(#[0-9a-f]{3,8}|rgba?\(|hsla?\()/i.test(queueCss), queueCss.match(/:[^;]*#[0-9a-f]{3,8}/i));
  }
}

// 8k) 点开一步：取数一次、缓存命中不重取、失败明说、点在展开体里不算开合。
async function checkStepExpand() {
  stepBodyBridge.calls.length = 0;
  const step = { bubbleId: "sx1", kind: "tool", label: "edit_file_v2", detail: "a.rs", expandable: true };
  stepBodyBridge.reply = { kind: "diff", lines: [{ t: "+", n: 1, s: "hello" }], total: 1, truncated: false };

  let row = api.lingerChatMirrorStepRow(step, false, "cs1");
  check("初始不该是展开态", !classesOf(row).has("linger-ui-mirror__step--open"));
  row.props.onClick({ target: null });
  check("点开没进集合", api.lingerMirrorOpenSteps.value.has("cs1/sx1"));
  check("点开那一下没去取数", stepBodyBridge.calls.join() === "cs1/sx1", stepBodyBridge.calls.join());

  await new Promise((r) => setImmediate(r));
  row = api.lingerChatMirrorStepRow(step, false, "cs1");
  check("取数落地后行没进开态", classesOf(row).has("linger-ui-mirror__step--open"));
  check("展开体没画成差异块", classesOf(row).has("linger-ui-mirror__diffview"));
  check("取数完成没拨 tick——安静会话里那一行会永远停在载入中", api.lingerMirrorBodyTick.value > 0);

  row.props.onClick({ target: null });
  check("再点没收起", !api.lingerMirrorOpenSteps.value.has("cs1/sx1"));
  api.lingerChatMirrorStepRow(step, false, "cs1").props.onClick({ target: null });
  await new Promise((r) => setImmediate(r));
  check("缓存命中还重取", stepBodyBridge.calls.length === 1, stepBodyBridge.calls.join());

  const thinkStep = { bubbleId: "tk1", kind: "think", label: "思考", detail: "先看看现有实现", durationMs: 1200, expandable: true };
  stepBodyBridge.reply = { kind: "none" };
  api.lingerChatMirrorStepRow(thinkStep, false, "cs1").props.onClick({ target: null });
  await new Promise((r) => setImmediate(r));
  const thinkOpen = api.lingerChatMirrorStepRow(thinkStep, false, "cs1");
  check("库空时点开思考不该把行内稿藏掉", textOf(thinkOpen).includes("先看看现有实现"), textOf(thinkOpen));

  // 取数失败要明说，不是空白。
  const bad = { bubbleId: "sx2", kind: "tool", label: "edit_file_v2", detail: "b.rs", expandable: true };
  stepBodyBridge.reply = new Error("bridge down");
  api.lingerChatMirrorStepRow(bad, false, "cs1").props.onClick({ target: null });
  await new Promise((r) => setImmediate(r));
  const errRow = api.lingerChatMirrorStepRow(bad, false, "cs1");
  check("取数失败没明说", textOf(errRow).includes("取不到这一步的数据"));

  // 点在展开体内部（选文本、拖滚动条）不算开合。
  const wasOpen = api.lingerMirrorOpenSteps.value.has("cs1/sx1");
  api.lingerChatMirrorStepRow(step, false, "cs1").props.onClick({
    // 真 DOM 的 closest 认逗号选择器。桩按每一段来认，展开体、文件卡、差异块都算内部。
    target: {
      closest: (sel) => String(sel).split(",").some((part) => part.trim() === ".linger-ui-mirror__ebody") ? {} : null,
    },
  });
  check("点在展开体里被当成开合", api.lingerMirrorOpenSteps.value.has("cs1/sx1") === wasOpen);

  // 悬停预览：有差异用差异，没有差异才读文件；删除和大文件不读盘。
  stepBodyBridge.calls.length = 0;
  invokeBridge.calls.length = 0;
  invokeBridge.impl = null;
  stepBodyBridge.reply = { kind: "diff", lines: [{ t: "+", n: 3, s: "let n = 1;" }], total: 1, truncated: false };
  await api.lingerMirrorEnsureFileBody("cx", { bubbleId: "pv1", kind: "tool" }, {
    type: "file", op: "edit", path: "a.js", fullPath: "C:/a.js",
  });
  const diffBody = api.lingerMirrorBodyCache.get("cx/pv1");
  check("有差异时不该再读整文件",
    diffBody && diffBody.kind === "diff" && diffBody.lang === "js" && invokeBridge.calls.length === 0,
    JSON.stringify(diffBody) + " invoke=" + invokeBridge.calls.join());

  const many = [];
  for (let i = 0; i < 12; i++) many.push("line_" + i + " = " + i + ";");
  invokeBridge.impl = async (cmd) => {
    if (cmd === "inspect_path") return { exists: true, is_dir: false, is_file: true, is_image: false, size: 80, ext: "rs", name: "a.rs" };
    if (cmd === "read_file_content") return many.join("\n") + "\n";
    return { exists: false };
  };
  stepBodyBridge.reply = { kind: "none" };
  await api.lingerMirrorEnsureFileBody("cx", { bubbleId: "pv2", kind: "tool" }, {
    type: "file", op: "read", path: "a.rs", fullPath: "C:/a.rs",
  });
  const snip = api.lingerMirrorBodyCache.get("cx/pv2");
  check("没差异时该按文件预览",
    snip && snip.kind === "snippet" && snip.lang === "rs" && snip.text.includes("line_0"),
    JSON.stringify(snip));
  const peek = api.lingerMirrorFilePreview({ detail: "" }, { op: "read", path: "a.rs", fullPath: "C:/a.rs" }, snip, false, false);
  const opened = api.lingerMirrorFilePreview({ detail: "" }, { op: "read", path: "a.rs", fullPath: "C:/a.rs" }, snip, true, false);
  check("悬停只露前几行", textOf(peek).includes("line_0") && !textOf(peek).includes("line_11"), textOf(peek));
  check("展开后应看到更多行", textOf(opened).includes("line_11"), textOf(opened));
  check("展开块点进去不该收起", classesOf(opened).has("linger-ui-mirror__ebody"));

  invokeBridge.readBig = false;
  invokeBridge.impl = async (cmd) => {
    if (cmd === "inspect_path") return { exists: true, is_dir: false, is_file: true, is_image: false, size: 9000000, ext: "js", name: "big.js" };
    if (cmd === "read_file_content") {
      invokeBridge.readBig = true;
      return "x";
    }
    return { exists: false };
  };
  stepBodyBridge.reply = { kind: "none" };
  await api.lingerMirrorEnsureFileBody("cx", { bubbleId: "pv3", kind: "tool" }, {
    type: "file", op: "read", path: "big.js", fullPath: "C:/big.js",
  });
  const big = api.lingerMirrorBodyCache.get("cx/pv3");
  check("大文件不该整篇读", big && big.kind === "note" && String(big.text).includes("较大") && !invokeBridge.readBig, JSON.stringify(big));

  invokeBridge.calls.length = 0;
  invokeBridge.impl = null;
  await api.lingerMirrorEnsureFileBody("cx", { bubbleId: "pv4", kind: "tool" }, {
    type: "file", op: "delete", path: "gone.rs", fullPath: "C:/gone.rs",
  });
  const gone = api.lingerMirrorBodyCache.get("cx/pv4");
  check("删除不该读盘", gone && gone.text === "将删除此文件" && invokeBridge.calls.length === 0, JSON.stringify(gone));

  // 缓存上限：塞 40 个只留 32，按插入序淘汰。前面的文件预览已经钉住，先松开再测这 32。
  api.lingerMirrorFilePinned.clear();
  api.lingerMirrorPinComposer = "";
  for (let i = 0; i < 40; i++) api.lingerMirrorBodyRemember("k" + i, { kind: "none" });
  check("展开体缓存没设上限", api.lingerMirrorBodyCache.size <= 32, String(api.lingerMirrorBodyCache.size));

  // 屏幕上的文件预览不跟这 32 条抢。抢掉就会重新读，卡片在代码和「加载中」之间闪。
  api.lingerMirrorFilePinned.clear();
  for (let i = 0; i < 4; i++) {
    api.lingerMirrorPinFileBody("cx", "pin" + i);
    api.lingerMirrorBodyRemember("pin" + i, { kind: "snippet", text: "kept" + i });
  }
  for (let i = 0; i < 40; i++) api.lingerMirrorBodyRemember("bulk" + i, { kind: "none" });
  const keptPins = [0, 1, 2, 3].every((i) => {
    const body = api.lingerMirrorBodyCache.get("pin" + i);
    return body && body.kind === "snippet" && body.text === "kept" + i;
  });
  check("钉住的文件预览被 32 上限挤掉了", keptPins);
  check("钉住之后没钉的展开体不再按 32 淘汰", api.lingerMirrorBodyCache.size <= 4 + 32, String(api.lingerMirrorBodyCache.size));
}

// 8l) 用户头像：两个 chunk 共用的那几个纯函数（`linger-avatar.js`）。它本来就是个独立
// ESM 模块，抄成 .mjs 真 import 进来跑，不走 extract()。`lingerAvatarFromFile` 要 canvas，
// 归 `tools/avatar-smoke.cjs`（真渲染）管。后半段把两个 chunk 里的接线钉成字面量：
// 「气泡走 lingerResolveAvatar 而不是 `??`」这种事，渲染树抽不出来，只能看源码。
async function checkAvatar() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "linger-avatar-"));
  const probe = path.join(dir, "linger-avatar.mjs");
  fs.writeFileSync(probe, fs.readFileSync(AVATAR_SRC, "utf8"));
  let mod;
  try {
    mod = await import(require("url").pathToFileURL(probe).href);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
  const {
    lingerAvatarDefault, lingerBuiltinAvatarCount, lingerBuiltinAvatarPath,
    lingerResolveAvatar, lingerAvatarIsCustom, lingerAvatarOnError,
  } = mod;

  check("默认头像不是内置第一张", lingerAvatarDefault === lingerBuiltinAvatarPath(1), lingerAvatarDefault);
  check("内置路径没补零", lingerBuiltinAvatarPath(7) === "/avatars/linger-07.svg" && lingerBuiltinAvatarPath(24) === "/avatars/linger-24.svg");

  // 磁盘上真有这么多张：张数对不上，选择框里就有一格是裂图。
  const avatarsDir = path.join(__dirname, "..", "frontend", "avatars");
  const onDisk = fs.existsSync(avatarsDir) ? fs.readdirSync(avatarsDir).filter((f) => /^linger-\d\d\.svg$/.test(f)) : [];
  check("frontend/avatars 里的张数与 lingerBuiltinAvatarCount 不一致", onDisk.length === lingerBuiltinAvatarCount, `${onDisk.length} vs ${lingerBuiltinAvatarCount}`);
  const missing = [];
  for (let i = 1; i <= lingerBuiltinAvatarCount; i++) {
    const name = path.posix.basename(lingerBuiltinAvatarPath(i));
    if (!fs.existsSync(path.join(avatarsDir, name))) missing.push(name);
  }
  check("内置头像文件缺失", missing.length === 0, missing.join(", "));

  // 空 / 非字符串 → 默认。后端默认就是空串，`??` 那条老路会渲染成 src=""。
  check("空串没归默认", lingerResolveAvatar("") === lingerAvatarDefault);
  check("undefined 没归默认", lingerResolveAvatar(undefined) === lingerAvatarDefault);
  check("null 没归默认", lingerResolveAvatar(null) === lingerAvatarDefault);
  check("纯空白没归默认", lingerResolveAvatar("   ") === lingerAvatarDefault);
  check("非字符串没归默认", lingerResolveAvatar(42) === lingerAvatarDefault);
  // 原版遗留：那 76 张不在包里，本机 settings.json 里存的正是 avatar_29。
  check("原版 /avatars/avatar_29.jpeg 没归默认", lingerResolveAvatar("/avatars/avatar_29.jpeg") === lingerAvatarDefault);
  check("原版 .jpg 变体没归默认", lingerResolveAvatar("/avatars/avatar_3.jpg") === lingerAvatarDefault);
  check("原版大写扩展名没归默认", lingerResolveAvatar("/avatars/avatar_10.JPEG") === lingerAvatarDefault);
  // 其余原样。
  check("内置路径被改写", lingerResolveAvatar("/avatars/linger-07.svg") === "/avatars/linger-07.svg");
  check("首尾空白没剪", lingerResolveAvatar("  /avatars/linger-07.svg ") === "/avatars/linger-07.svg");
  const dataUri = "data:image/webp;base64,UklGRg==";
  check("data URI 被改写（原版归一化会拼成 /avatars/data:…）", lingerResolveAvatar(dataUri) === dataUri);
  check("http 地址被改写", lingerResolveAvatar("https://x.test/a.png") === "https://x.test/a.png");
  check("非遗留命名的 /avatars/ 路径被误归默认", lingerResolveAvatar("/avatars/avatar_x.jpeg") === "/avatars/avatar_x.jpeg");

  check("data URI 没判成自定义", lingerAvatarIsCustom(dataUri) === true);
  check("data:image/png 没判成自定义", lingerAvatarIsCustom("data:image/png;base64,AAAA") === true);
  check("内置路径判成了自定义", lingerAvatarIsCustom("/avatars/linger-07.svg") === false);
  check("非 image 的 data URI 判成了自定义", lingerAvatarIsCustom("data:text/plain,hi") === false);
  check("非字符串判成了自定义", lingerAvatarIsCustom(null) === false);

  // onError：换默认；默认自己失败不再换（再换只会再触发一次 error）；没有 target 不炸。
  const img = {
    attrs: { src: "/avatars/linger-13.svg" },
    sets: 0,
    getAttribute(k) { return this.attrs[k]; },
    setAttribute(k, v) { this.attrs[k] = v; this.sets++; },
  };
  lingerAvatarOnError({ target: img });
  check("加载失败没换成默认", img.attrs.src === lingerAvatarDefault);
  lingerAvatarOnError({ target: img });
  check("默认自己失败还在反复换", img.sets === 1, String(img.sets));
  let threw = false;
  try {
    lingerAvatarOnError(null);
    lingerAvatarOnError({});
  } catch (e) {
    threw = true;
  }
  check("没有 target 时炸了", !threw);

  // 接线钉死。
  check("AppShell 用户气泡的 computed 没走 lingerResolveAvatar", /lingerResolveAvatar\(_0x4a9d4a\.settings\?\.avatar\)/.test(text));
  check("AppShell 还留着 `settings?.avatar ??` 那条老路", !/settings\?\.avatar \?\?/.test(text));
  check("AppShell 消息行 <img> 没挂 onError 兜底",
    /class: "linger-ui-avatar",\s*src: _0x2eff87\(_0x2601c7\),\s*alt: "avatar",\s*onError: _0x664e86\[12\] \|\|= lingerAvatarOnError\s*\}, null, 40, wl\)/.test(text));
  check("AppShell 没有 import linger-avatar.js", /import \{ lingerResolveAvatar, lingerAvatarOnError \} from "\.\/linger-avatar\.js";/.test(text));
  const settingsText = fs.readFileSync(SETTINGS_SRC, "utf8");
  check("SettingsModal 还在引用 BaseTooltip 那个归一化函数 _0x3bba12", !settingsText.includes("_0x3bba12"));
  check("SettingsModal 还写着原版 /avatars/avatar_N.jpeg", !settingsText.includes("/avatars/avatar_"));
  check("SettingsModal 初始化没先读 settings.avatar",
    /lingerResolveAvatar\(_0x2eabd3\?\.\["avatar"\] \|\| _0x2d7d6f\["my_avatar"\]\)/.test(settingsText));
  check("SettingsModal 保存没走 lingerResolveAvatar", /_0x2707c5 = lingerResolveAvatar\(_0x4d2ae0\["value"\]\)/.test(settingsText));
  check("SettingsModal 保存时 data URI 仍会同步到聊天室", /_0x2707c5 !== _0x43c7b8 && !lingerAvatarIsCustom\(_0x2707c5\)/.test(settingsText));
  check("选择框网格没换成内置张数", /_0x568791\(lingerBuiltinAvatarCount, /.test(settingsText));
  check("选择框里自定义那一格没有当前值时也渲染了", /lingerAvatarIsCustom\(_0x556ea1\(_0x55ac01\)\) \? \(_0x59b006\(\), _0x108af6\("img", \{\s*'key': "custom"/.test(settingsText));
}

// 8m) 聊天区顶栏的会话名。原来那格画的是 `#短ID`，标题只在悬停提示里；现在与侧栏行同源
//     （sessionDisplay 的 `n()`：有标题用标题、标题还是那串 id 就退回短 ID），短 ID 降成
//     标题后面一枚弱化的 `#短ID`。逻辑整块在模块级 `lingerMainSessionHead`，渲染函数只展开
//     它的返回值，所以这里能用**真的** `n / r / t` 真跑一遍。
//     见 docs/plans/2026-09-08-main-header-session-title.md。
{
  const { lingerMainSessionHead, lingerMainSessionIdProps, Xp } = api;
  const { n, r, t } = sessionDisplay;
  const UUID = "6841d733-1a2b-4c3d-9e8f-0011c99a443bd";

  // 返回值必须是**固定两格**：第二格是 v-if 编译形态（block 或注释占位），不是「有就 push」。
  // 块树优化下子节点数量一变，切会话时 DOM 会错位——这是形状断言存在的理由。
  openBlocks = 0;
  const named = lingerMainSessionHead({ id: "mcp-1234-1", title: "智能体详情·作品列表" });
  check("顶栏 block 没配平", openBlocks === 0, `剩 ${openBlocks}`);
  check("顶栏不是固定两格", Array.isArray(named) && named.length === 2, String(named && named.length));
  const [title0, id0] = named;
  check("第一格不是 span.linger-ui-main__session-title",
    title0 && title0.kind === "vnode" && title0.tag === "span" && title0.props.class === "linger-ui-main__session-title");
  check("第一格画的不是侧栏那份标题", title0 && title0.children === "智能体详情·作品列表", title0 && String(title0.children));
  check("第一格的 patchFlag 不是 TEXT|PROPS(9)，标题变了不会重画", title0 && title0.patchFlag === 9, title0 && String(title0.patchFlag));
  check("第一格的 dynamicProps 不是 Xp（[\"title\"]）", title0 && title0.dynamicProps === Xp && Xp.length === 1 && Xp[0] === "title");
  check("第一格的悬停提示不是 r()：标题 / 短 ID / 完整 ID 三行",
    title0 && title0.props.title === r("智能体详情·作品列表", "mcp-1234-1")
      && /^智能体详情·作品列表\n短 ID：mcp-1234-1\n完整 ID：mcp-1234-1$/.test(title0.props.title), title0 && title0.props.title);
  check("第二格不是 block span.linger-ui-main__session-id",
    id0 && id0.kind === "block" && id0.tag === "span" && id0.props === lingerMainSessionIdProps && id0.props.class === "linger-ui-main__session-id");
  check("第二格的 v-if 分支没有 key", id0 && id0.props && id0.props.key !== undefined);
  check("第二格画的不是 #短ID", id0 && id0.children === "#" + t("mcp-1234-1"), id0 && String(id0.children));
  check("第二格的 patchFlag 不是 TEXT(1)，切会话不会重画", id0 && id0.patchFlag === 1, id0 && String(id0.patchFlag));

  // 没名字的会话：标题就是那串 id。第一格退回短 ID（中间省略，不是 36 个字符原样），
  // 第二格不能再画一遍同一串。
  openBlocks = 0;
  const unnamed = lingerMainSessionHead({ id: UUID, title: UUID });
  check("没名字时 block 没配平", openBlocks === 0, `剩 ${openBlocks}`);
  check("没名字时不是固定两格", Array.isArray(unnamed) && unnamed.length === 2);
  check("没名字时第一格没退回短 ID", unnamed[0] && unnamed[0].children === t(UUID), unnamed[0] && String(unnamed[0].children));
  check("UUID 标题原样 36 字符画进了顶栏",
    unnamed[0] && unnamed[0].children.length < UUID.length && unnamed[0].children.includes("…"), unnamed[0] && String(unnamed[0].children));
  check("没名字的会话画了两遍 ID", unnamed[1] && unnamed[1].kind === "comment", unnamed[1] && unnamed[1].kind);
  check("没名字时悬停提示丢了完整 ID", unnamed[0] && unnamed[0].props.title.includes("完整 ID：" + UUID));

  // 全空白标题：后端保证 title 非空，但 `n()` 的 trim 兜底得一起钉住。
  const blank = lingerMainSessionHead({ id: "mcp-7-3", title: "   " });
  check("空白标题没退回短 ID", blank[0].children === t("mcp-7-3") && blank[0].children === "mcp-7-3", String(blank[0].children));
  check("空白标题时画了两遍 ID", blank[1].kind === "comment");

  // 标题恰好是另一串 id 形状的字：这是用户起的名字，照画，第二格照出。
  const idLike = lingerMainSessionHead({ id: "mcp-1-1", title: "mcp-9-9" });
  check("id 形状的标题被当成没名字", idLike[0].children === "mcp-9-9" && idLike[1].kind === "block");
  // 与侧栏行同源：有名字时两边逐字相同。
  check("顶栏与 n() 不同源", named[0].children === n("智能体详情·作品列表", "mcp-1234-1"));

  // 接线钉死：import 别名、渲染处的展开调用、旧写法已死、两个字面量与源码一致。
  check("AppShell 没把 n 以 lingerSessionName 之名 import 进来",
    text.includes('import { n as lingerSessionName, r as _0x4b6a83, t as _0x344903 } from "./sessionDisplay-BCt9wAD1.js";'));
  check("顶栏渲染没展开 lingerMainSessionHead(active_session)",
    text.includes("...lingerMainSessionHead(_0x2eff87(_0x81d9c1).active_session)"));
  check("顶栏还留着旧的 \"#\" + t(active_session.id)",
    !text.includes('"#" + _0x16d010(_0x2eff87(_0x344903)(_0x2eff87(_0x81d9c1).active_session.id))'));
  check("源码里 Xp 的声明与沙箱字面量不一致", text.includes('var Xp = ["title"];'));
  check("源码里 lingerMainSessionIdProps 的声明与沙箱字面量不一致",
    /var lingerMainSessionIdProps = \{\s*key: 0,\s*class: "linger-ui-main__session-id"\s*\};/.test(text));
  // 图标那一格原样在前：渲染处应是 `[icon, ...head]`，不是把图标也搬进 helper。
  check("顶栏渲染处图标不在展开之前",
    /class: "linger-ui-main__session-icon"\s*\}\), \.\.\.lingerMainSessionHead\(_0x2eff87\(_0x81d9c1\)\.active_session\), _0x534225\(LingerSessionBranch/.test(text));

  // 样式：标题那格复用主样式里已有的 600 字重规则（本方案倚赖它，主样式换了得知道）；
  // 溢出处理与短 ID 的两条在 linger-panel.css 新节里。
  const mainCss = fs.readFileSync(path.join(__dirname, "..", "frontend", "assets", "style-dvEcO-n1.css"), "utf8");
  check("主样式里 .linger-ui-main__session-title 的 600 字重规则没了",
    mainCss.includes(".linger-ui-main__session-title[data-v-97b06a54]{font-weight:600}"));
  const panelCss = fs.readFileSync(path.join(__dirname, "..", "frontend", "assets", "linger-panel.css"), "utf8");
  const headMark = panelCss.indexOf("[linger-main-head]");
  check("linger-panel.css 里没有 [linger-main-head] 一节", headMark >= 0);
  // 标记长在小节首段注释里，切片要从那个 `/*` 起，否则下面剥注释时这一段剥不掉。
  const headStart = headMark < 0 ? -1 : panelCss.lastIndexOf("/*", headMark);
  const headSection = headStart < 0 ? "" : panelCss.slice(headStart, panelCss.indexOf("/* ── 隐藏「牛马交流圈」", headStart));
  check("顶栏新节没落在「隐藏牛马交流圈」之前", headSection.length > 0);
  // 下面查的是规则不是注释：注释里提了主样式那条 `font-weight:600`，不剥掉会误报。
  const headCss = headSection.replace(/\/\*[\s\S]*?\*\//g, "");
  const ruleOf = (sel) => {
    const at = headCss.indexOf(sel + " {");
    return at < 0 ? "" : headCss.slice(at, headCss.indexOf("}", at));
  };
  const titleRule = ruleOf(".linger-ui-main__session-info .linger-ui-main__session-title");
  check("标题那格没有溢出处理规则", titleRule.length > 0);
  check("标题那格没有 min-width: 0，flex 子项不肯缩", /min-width:\s*0\b/.test(titleRule));
  check("标题那格没有省略号收尾", /text-overflow:\s*ellipsis/.test(titleRule) && /overflow:\s*hidden/.test(titleRule) && /white-space:\s*nowrap/.test(titleRule));
  const idRule = ruleOf(".linger-ui-main__session-info .linger-ui-main__session-id");
  check("短 ID 那格没有 flex-shrink: 0，会被切成半截", /flex-shrink:\s*0\b/.test(idRule));
  check("没有在 700px 以下先收掉短 ID 的容器查询",
    /@container\s*\(width\s*<=\s*700px\)\s*\{[\s\S]*?\.linger-ui-main__session-info \.linger-ui-main__session-id\s*\{[^}]*display:\s*none/.test(headCss));
  for (const cls of ["linger-ui-main__session-title", "linger-ui-main__session-id"]) {
    const bare = new RegExp(`(^|[,}])\\s*\\.${cls}[\\s,{:]`, "m").test(headCss);
    check(`.${cls} 写成了裸类名(0,1,0)，压不过主样式带 [data-v-…] 的 (0,2,0)`, !bare);
  }
  check("顶栏新节写死了颜色", !/:[^;{}]*(#[0-9a-f]{3,8}|rgba?\(|hsla?\()/i.test(headCss), headCss.match(/:[^;{}]*(#[0-9a-f]{3,8}|rgba?\(|hsla?\()/i));
  check("顶栏新节动了字号 / 字重（应只做溢出与挤压）", !/font-(size|weight|family)/.test(headCss));
  // 侧栏那段「第二行去噪」注释把顶栏算作 ID 的常驻位之一，事实变了注释要跟着变。
  const sidebarCss = fs.readFileSync(path.join(__dirname, "..", "frontend", "assets", "linger-sidebar.css"), "utf8");
  check("linger-sidebar.css 的去噪注释还写着「聊天区顶栏的 #短ID」", !sidebarCss.includes("聊天区顶栏的 #短ID。"));
  check("linger-sidebar.css 的去噪注释没提顶栏标题后面那枚短 ID", sidebarCss.includes("聊天区顶栏标题后面的 #短ID"));
}

async function checkComposerQueue() {
  const grok = { id: "mcp-1-1", platform: "grok" };
  const bot = { id: "grokbot-1", platform: "grok-bot" };
  const cursor = { id: "mcp-2-1" };
  check("回复中的 Grok 该进待发队列", api.lingerComposerShouldQueue(grok, null, "replying") === true);
  check("等待还没挂上 front 的 Grok 也该进队列", api.lingerComposerShouldQueue(grok, null, "waitingUser") === true);
  check("已经有等待的 Grok 该直接发出去", api.lingerComposerShouldQueue(grok, { requestId: "r1" }, "waitingUser") === false);
  check("断线挂起的等待先进队列", api.lingerComposerShouldQueue(grok, { requestId: "r1", parked: true }, "waitingUser") === true);
  check("过程还在跑、状态却空了的 Grok 也该进队列", api.lingerComposerShouldQueue(grok, null, "", true) === true);
  check("有等待时过程还在跑也不进队列", api.lingerComposerShouldQueue(grok, { requestId: "r1" }, "", true) === false);
  check("空闲的 Grok 不该被队列拦住", api.lingerComposerShouldQueue(grok, null, "") === false);
  check("回复中的 Grok Bot 该进队列", api.lingerComposerShouldQueue(bot, null, "replying") === true);
  check("在线空闲的 Grok Bot 不该进队列", api.lingerComposerShouldQueue(bot, null, "waitingUser") === false);
  check("Cursor 不走这条旁路", api.lingerComposerShouldQueue(cursor, null, "replying") === false);
  check("断线挂起的等待改走待发队列", api.lingerComposerShouldQueue(grok, { requestId: "r1", parked: true }, "waitingUser") === true);
  check("过程还在跑、状态字掉了也进队列", api.lingerComposerShouldQueue(grok, null, "", true) === true);
  check("等待已挂上时过程还在跑也不进队列", api.lingerComposerShouldQueue(grok, { requestId: "r1" }, "waitingUser", true) === false);
  check("收尾的等待工具不算还在回复", /function lingerGrokMirrorStillRunning[\s\S]{0,1200}lingerChatMirrorClosingWait/.test(text));
  check("点开会话先在本地切换", /function lingerActivateSession\(store, id\)/.test(text) && text.includes('classList.add("linger-session-opening")') && text.includes("store.active_session_id = id"));
  check("点开会话的保护要守到切换命令回来", /until: Date\.now\(\) \+ 8000/.test(text) && text.includes("deferred.revision !== lingerFrameRevision") && text.includes("if (lingerHold.until < keep)") && !text.includes("lingerHold.until = Date.now() + 1500"));
  check("同一版本的状态帧不能换活动会话", text.includes("rev === lingerAcceptedRevision && lingerAcceptedId && id !== lingerAcceptedId"));
  check("活动会话的版本号订在状态帧上", text.includes("ct as lingerOnDesktopState") && text.includes("lingerOnDesktopState(lingerNoteStateFrame)") && !text.includes("_0x3dfa8b(lingerNoteStateFrame)"));
  check("回复弹框点进来会把最后一条补进会话再切换", text.includes("function lingerInstallOpenedReply(store, payload)") && text.includes("lingerOnOpenSession("));
  const installReply = new Function(
    // Client routing is covered by notification-client-navigation-smoke.cjs.
    grabFn(text, "lingerInstallOpenedReply") + "\nfunction lingerSyncOpenedReplyClient(){}\nfunction lingerActivateSession(store, id){ store.active_session_id = id; store.opened = id; }\nreturn lingerInstallOpenedReply;"
  )();
  const openedStore = {
    active_session_id: "other",
    sessions: [{ id: "s", messages: [{ id: "m1", role: "user", ts: 1, body: "问" }] }]
  };
  installReply(openedStore, {
    sessionId: "s",
    lastMessage: { id: "m2", role: "assistant", ts: 2, body: "最新回复" }
  });
  check("弹框点进去立刻带上最新回复并切到该会话",
    openedStore.active_session_id === "s" && openedStore.sessions[0].messages.length === 2 && openedStore.sessions[0].messages[1].body === "最新回复");
  check("切换会话立刻跳到底，不再平滑滚过整段记录", /function lingerSnapSessionOpen\(el\)/.test(text) && text.includes("el.scrollTop = el.scrollHeight") && !/active_session_id, async \(_0x269a83, _0x5147ca\) => \{[\s\S]{0,2600}?behavior: "smooth"/.test(text));
  const stillFollowing = new Function(`${extract("lingerMsgsStillFollowing")}\nreturn lingerMsgsStillFollowing;`)();
  const stickTop = new Function(`${extract("lingerMsgsStickTop")}\nreturn lingerMsgsStickTop;`)();
  check("离底不到阈值时继续贴着最新", stillFollowing(0, 200) === true && stillFollowing(199, 200) === true);
  check("人翻上去之后不再跟着回复拽回底部", stillFollowing(200, 200) === false && stillFollowing(800, 200) === false);
  check("贴底目标是内容底部", stickTop(1800, 500) === 1300 && stickTop(120, 500) === 0);
  check("回复长高前就记住要跟着，渲染后瞬时拉到底", /_0x4ed5f2\(_0x206eca, async \(\) => \{\s*let follow = lingerMsgsFollowLatest;/.test(text) && text.includes("box.scrollTop = top;") && !/_0x4ed5f2\(_0x206eca[\s\S]{0,500}behavior: "smooth"/.test(text));
  const panelCss = fs.readFileSync(path.join(__dirname, "..", "frontend", "assets", "linger-panel.css"), "utf8");
  check("消息列表关掉滚动锚定，回复重排时视口不再乱跳", panelCss.includes(".linger-ui-main__body.linger-ui-main__body.linger-ui-msgs") && panelCss.includes("overflow-anchor: none") && panelCss.includes("scrollbar-gutter: stable") && panelCss.includes("scroll-behavior: auto"));
  check("过程变高时页面逐帧往下溜，不一帧砸到底", text.includes("function lingerMirrorEaseTop(") && text.includes("lingerMirrorEaseTo(") && !/function lingerMirrorEaseTo\([\s\S]{0,900}behavior:\s*"smooth"/.test(text));
  check("过程跟随不把滚动位置改小", !/if \(_0xnext\.top \+ 1 < _0xbox\.scrollTop\) \{[\s\S]{0,280}_0xbox\.scrollTop = _0xnext\.top/.test(text));
  check("过程跟随只在更下面才开缓动", /let _0xdest = _0xcurTop;[\s\S]{0,280}if \(_0xnext\.moved && _0xnext\.top > _0xdest\)/.test(text) && !text.includes("_0xbox.scrollTop = _0xnext.top"));
  check("贴底守高度不按这一帧没在忙清掉", text.includes("lingerMirrorHoldLive(_0xrootEl, _0xholdPx, true)"));
  check("安静超过一会才放开过程高度", /_0xholdTimer = setTimeout\(\(\) => \{[\s\S]{0,180}_0xreleaseHeight\(\);\s*\}, 1800\)/.test(text));
  check("被钳上去之后只往下追回", /_0xmax - _0xcurTop < 80[\s\S]{0,700}_0xseenTop > _0xcurTop \+ 1/.test(text));
  check("换切片时丢掉上一份高度", text.includes('? "prefix" : "all"'));
  check("空步骤先结束占位", /if \(!_0xsteps\.length\) \{[\s\S]{0,180}_0xendHold\(\)/.test(text));
  check("滚动条和翻页键也会停下跟随", text.includes('addEventListener("pointerdown", _0xpointerBreak)') && text.includes("function lingerMirrorNoteUserLeave("));
  const ease = new Function(`
    var lingerMsgsScrollLock = 0;
    var lingerMsgsUserBreak = false;
    var lingerMsgsUserPaused = false;
    var lingerMirrorEaseRaf = 0;
    var lingerMirrorEaseHeld = false;
    var lingerMirrorEaseBox = null;
    var lingerMirrorEaseTarget = 0;
    var lingerMirrorEaseDones = [];
    var lingerMirrorLeaveEpoch = 0;
    var queued = [];
    var requestAnimationFrame = (fn) => { queued.push(fn); return queued.length; };
    var cancelAnimationFrame = () => {};
    ${extract("lingerMirrorEaseTop")}
    ${extract("lingerMsgsWithScrollLock")}
    ${extract("lingerMirrorEaseAddDone")}
    ${extract("lingerMirrorEaseFlush")}
    ${extract("lingerMirrorEaseCancel")}
    ${extract("lingerMirrorNoteUserLeave")}
    ${extract("lingerMirrorEaseTo")}
    function pump() {
      let guard = 0;
      while (guard++ < 40) {
        let fn = queued.find(Boolean);
        if (!fn) break;
        queued[queued.indexOf(fn)] = null;
        fn();
      }
    }
    return { to: lingerMirrorEaseTo, leave: lingerMirrorNoteUserLeave, pump, lock: () => lingerMsgsScrollLock };
  `)();
  const easeBox = { isConnected: true, scrollTop: 0 };
  let easeA = 0;
  let easeB = 0;
  ease.to(easeBox, 100, () => { easeA++; });
  ease.to(easeBox, 200, () => { easeB++; });
  check("两份缓动还没跑完时都不收尾", easeA === 0 && easeB === 0 && easeBox.scrollTop === 0, { easeA, easeB, top: easeBox.scrollTop });
  ease.pump();
  check("两份缓动结束时两个回调都走到", easeA === 1 && easeB === 1 && easeBox.scrollTop === 200, { easeA, easeB, top: easeBox.scrollTop });
  check("缓动结束后滚动锁放开", ease.lock() === 0, ease.lock());
  easeBox.scrollTop = 0;
  easeA = 0;
  easeB = 0;
  ease.to(easeBox, 100, () => { easeA++; });
  ease.leave();
  check("人离开时先发起的那份也会收尾", easeA === 1 && easeBox.scrollTop === 0, { easeA, top: easeBox.scrollTop });
  easeBox.scrollTop = 0;
  easeA = 0;
  easeB = 0;
  ease.to(easeBox, 80, () => { easeA++; });
  ease.to(easeBox, 8, () => { easeB++; });
  check("短一步到位也会通知上一份", easeA === 1 && easeB === 1 && easeBox.scrollTop === 8, { easeA, easeB, top: easeBox.scrollTop });
  check("跟人往下溜时滚动事件不当成用户离开", text.includes("lingerMsgsScrollLock") && /lingerMsgsUserPaused && !lingerMsgsScrollLock/.test(text));
  check("打开会话不再把整段消息区打成半透明", !/html\.linger-session-opening \.linger-ui-main__body[\s\S]{0,180}opacity:\s*0\.45/.test(panelCss));
  check("打开会话不再盖「正在打开会话」遮罩", !panelCss.includes('content: "正在打开会话"'));
  check("切会话不再用多段定时器反复拽滚动", /function lingerSnapSessionOpen\(el\)/.test(text) && !/function lingerSnapSessionOpen\(el\) \{[\s\S]{0,900}setTimeout\(pin/.test(text));
  check("气泡重画前先保住高度，避免整页往上跳", /function lingerHoldBubble\(vnode, html\)/.test(text) && text.includes("onVnodeBeforeUpdate: _0xv => lingerHoldBubble(_0xv, _0x2eff87(_0x1dbbd1))"));
  const motionCss = fs.readFileSync(path.join(__dirname, "..", "frontend", "assets", "linger-motion.css"), "utf8");
  check("过程行不再从透明度 0 淡入", /\/\* 步骤行、用户行不再做进场淡入[\s\S]{0,280}\.linger-ui-mirror__step,\s*\.linger-ui-mirror__you \{\s*animation:\s*none;/.test(motionCss));
  const mobileJs = fs.readFileSync(path.join(__dirname, "..", "src-tauri", "src", "mobile", "web", "app.js"), "utf8");
  check("手机同一条气泡写长时，贴底的人落到新的底部", /if \(same\) \{[\s\S]{0,700}if \(nearBottom\) box\.scrollTop = box\.scrollHeight;/.test(mobileJs));
  check("手机正在回复时不落到长气泡开头", /function viewIsReplying\(\) \{[\s\S]{0,240}status === 'replying'/.test(mobileJs) && /if \(viewIsReplying\(\)\) \{\s*stickBoxToLatest\(box\);/.test(mobileJs));
  check("刚点开的会话在全量帧回来前不松开贴底", /openFrameWait = openToken/.test(mobileJs) && /if \(!openFrameWait\) releaseChatSnap\(view, box\)/.test(mobileJs));
  check("人滚动消息区就不再被晚到的全量帧拽回贴底", /function releaseOpenSnap\(\)/.test(mobileJs) && /\$\('messages'\)\.addEventListener\('wheel', releaseOpenSnap/.test(mobileJs));
  check("手机点开回复中的会话会跟到等待回复", /let replyStickId = ''/.test(mobileJs) && /if \(snap && viewIsReplying\(\)\) replyStickId = view;/.test(mobileJs) && /const nearBottom = replyStick \|\| \(!snap &&/.test(mobileJs) && /function settleReplyStick\(/.test(mobileJs));
  check("手机从回复中点进去答完要回等待列表",
    /function lingerMobileShouldReturnToWaitingList\(/.test(mobileJs)
    && /function armReplyingListReturn\(/.test(mobileJs)
    && /armReplyingListReturn\(id\)/.test(mobileJs)
    && /lingerMobileShouldReturnToWaitingList\(statusFilter, replyListReturnId, view, kind\)/.test(mobileJs)
    && /revealTurnSessions\(\[view\]\);\s*backToList\(\)/.test(mobileJs)
    && /statusFilter = waiting \? 'waitingUser' : 'all'/.test(mobileJs)
    && /syncReplyingListReturn\(turned\);\s*render\(\)/.test(mobileJs));
  check("手机手指碰上就放开这一轮跟随", /function releaseOpenSnap\(\) \{\s*chatSnapSessionId = '';\s*anchorEpoch \+= 1;\s*releaseReplyStick\(\);/.test(mobileJs));
  check("点开已在看的会话仍会贴到最新回复", text.includes('new CustomEvent("linger-stick-latest")') && text.includes('addEventListener("linger-stick-latest"'));
  check("点开回复中的会话会跟到这一轮结束", text.includes("function lingerArmReplyStick(") && text.includes("lingerArmReplyStick(_0x32aa35.active_session_id") && text.includes("lingerReplyStickHolds(_0x32aa35.active_session_id)"));
  check("点开回复中会落到正在输出的那一截",
    text.includes("function lingerMessageIsLiveOutput(")
    && text.includes("function lingerLiveOutputScrollTop(")
    && text.includes("function lingerScrollToLiveOutput(")
    && /function lingerSnapSessionOpen\(el\) \{[\s\S]{0,900}lingerScrollToLiveOutput\(el\)/.test(text)
    && text.includes("el.scrollTop = el.scrollHeight"));
  check("正在写的助手气泡不收成开头那一截", /let lingerLiveKept = lingerMessageIsLiveOutput\(/.test(text) && text.includes("lingerScrollToLiveOutput(_0xbox, false)"));
  check("回复结束仍贴到等待回复", /async on => \{\s*let id = _0x32aa35\.active_session_id;[\s\S]{0,1400}回复结束。点开时还在回复的这一轮/.test(text) && !/async on => \{\s*if \(!on \|\| !lingerMsgsFollowLatest\)/.test(text));
  check("人滚动就放开回复跟随", /lingerOpenStickUntil = 0;\s*lingerReleaseReplyStick\(\);/.test(text));
  check("发送先把用户气泡画出来", text.includes("function lingerInstallOptimisticSend(") && text.includes("lingerInstallOptimisticSend(_0x32aa35)") && text.includes("lingerPendingExtras(_0x32aa35.active_session_id, messages, lingerPendingSends)"));
  const pendingSend = new Function(
    `var lingerPendingSends = [];
     var lingerPendingSendRev = { value: 0 };
     ${extract("lingerBumpPendingSends")}
     ${extract("lingerPendingSendBody")}
     ${extract("lingerMatchPendingSend")}
     ${extract("lingerPendingExtras")}
     ${extract("lingerPushPendingSend")}
     ${extract("lingerDropPendingSend")}
     ${extract("lingerSweepPendingSends")}
     ${extract("lingerInstallOptimisticSend")}
     ${extract("lingerNewDeliveryId")}
     return {
       pending: () => lingerPendingSends,
       lingerPendingSendBody,
       lingerPendingExtras,
       lingerPushPendingSend,
       lingerDropPendingSend,
       lingerSweepPendingSends,
       lingerInstallOptimisticSend
     };`
  )();
  check("纯文字气泡就是这句话", pendingSend.lingerPendingSendBody("下一句", []) === "下一句");
  check("图片气泡和落盘的 markdown 一样", pendingSend.lingerPendingSendBody("看图", [{ name: "a.png", mimeType: "image/png", data: "AAAA" }]) === "![a.png](data:image/png;base64,AAAA)\n\n看图");
  {
    const old = [{ id: "m1", role: "user", body: "旧的一句" }];
    const localId = pendingSend.lingerPushPendingSend("s", "旧的一句", [], { m1: true });
    const shown = pendingSend.lingerPendingExtras("s", old, pendingSend.pending());
    check("同样的旧气泡不会把新发送吃掉", localId && shown.length === 1 && shown[0].body === "旧的一句");
    const arrived = old.concat([{ id: "m2", role: "user", body: "旧的一句" }]);
    check("真实消息到了就撤掉先画的气泡", pendingSend.lingerSweepPendingSends("s", arrived) === true && pendingSend.pending().length === 0);
    const store = {
      sessions: [{ id: "s", messages: [{ id: "m9", role: "user", body: "在" }] }],
      async submitReply() { return false; },
      async submitReplyPayload() { return true; }
    };
    pendingSend.lingerInstallOptimisticSend(store);
    const rejected = store.submitReply("s", "没发出去");
    check("调用一发出气泡就在", pendingSend.lingerPendingExtras("s", store.sessions[0].messages, pendingSend.pending()).some(item => item.body === "没发出去"));
    await rejected;
    check("发送没被接受就把先画的气泡拿掉", !pendingSend.pending().some(item => item.body === "没发出去"));
    const accepted = store.submitReplyPayload("s", "图", [{ name: "b.png", mimeType: "image/png", data: "BBBB" }]);
    check("带图的发送也先画出来", pendingSend.pending().some(item => item.body.indexOf("![b.png](data:image/png;base64,BBBB)") === 0));
    await accepted;
    check("接受了的发送留着，等真实消息来替换", pendingSend.pending().some(item => item.body.indexOf("看图") === -1 && item.body.indexOf("BBBB") >= 0));
  }
  const grokWake = new Function(
    `${extract("lingerSessionIsGrokBot")}
     ${extract("lingerSessionIsGrok")}
     ${extract("lingerPendingSendBody")}
     ${extract("lingerMatchPendingSend")}
     ${extract("lingerPendingExtras")}
     ${extract("lingerGrokWakePending")}
     return { lingerGrokWakePending, lingerPendingExtras };`
  )();
  {
    const grok = { id: "grok-1", platform: "grok" };
    const bot = { id: "grokbot-1" };
    const cursor = { id: "mcp-1" };
    const pending = [{ id: "opt-1", sessionId: "grok-1", role: "user", body: "下一句", seen: {} }];
    const botPending = [{ id: "opt-2", sessionId: "grokbot-1", role: "user", body: "下一句", seen: {} }];
    check("Grok 气泡已画出、还没回复中时要等唤起", grokWake.lingerGrokWakePending(grok, [], pending, new Set()) === true);
    check("已经回复中就交给打字气泡", grokWake.lingerGrokWakePending(grok, [], pending, new Set(["grok-1"])) === false);
    check("真实消息到了就不再显示唤起", grokWake.lingerGrokWakePending(grok, [{ id: "m2", role: "user", body: "下一句" }], pending, new Set()) === false);
    check("Cursor 发送不走 Grok 唤起", grokWake.lingerGrokWakePending(cursor, [], [{ id: "opt-3", sessionId: "mcp-1", role: "user", body: "下一句", seen: {} }], new Set()) === false);
    check("Grok Bot 同样在唤起前等待", grokWake.lingerGrokWakePending(bot, [], botPending, new Set()) === true);
    check("已经挂着等待就不是在唤起", grokWake.lingerGrokWakePending(grok, [], pending, new Set(), { requestId: "r1" }, "") === false);
    check("侧栏已是等待回复就不显示唤起", grokWake.lingerGrokWakePending(grok, [], pending, new Set(), null, "waitingUser") === false);
    check("已经回复中的状态字也不显示唤起", grokWake.lingerGrokWakePending(grok, [], pending, new Set(), null, "replying") === false);
  }
  check("手机冷启动也先亮已有的回复中",
    mobileJs.includes("const grokCold = !hadFront")
    && /\?\s*armOutgoingReply\(sessionId,\s*previousUserKey\)/.test(mobileJs)
    && !mobileJs.includes("shouldShowGrokWake")
    && !mobileJs.includes("msg-wake")
    && !mobileJs.includes("正在唤起"));
  check("唤起空隙复用同一条打字气泡", (() => {
    const codeOnly = text.replace(/^[ \t]*\/\/.*$/gm, "");
    const tail = codeOnly.indexOf('key: "chat-mirror-tail:"');
    const wake = codeOnly.indexOf("lingerGrokWakeVisible(", tail);
    const typing = codeOnly.indexOf("responding_sessions.has", wake);
    const bubble = codeOnly.indexOf("_0x16edba(Bl,", typing);
    const key = codeOnly.indexOf("key: 1", bubble);
    return tail >= 0 && wake > tail && typing > wake && bubble > typing && key > bubble
      && !codeOnly.includes("LingerGrokWake")
      && !codeOnly.includes('key: "grok-wake"')
      && !codeOnly.includes("正在唤起");
  })());
  check("不再单独画唤起气泡", !panelCss.includes(".linger-grok-wake") && !fs.readFileSync(path.join(__dirname, "..", "src-tauri", "src", "mobile", "web", "app.css"), "utf8").includes("msg-wake"));
  const replyStick = new Function(
    `var lingerReplyStickId = "";
     ${extract("lingerSessionReplying")}
     ${extract("lingerArmReplyStick")}
     ${extract("lingerReplyStickHolds")}
     ${extract("lingerReleaseReplyStick")}
     return { lingerSessionReplying, lingerArmReplyStick, lingerReplyStickHolds, lingerReleaseReplyStick, id: () => lingerReplyStickId };`
  )();
  check("回复中才记这一轮跟随", replyStick.lingerArmReplyStick("s", new Set(["s"]), {}) === true && replyStick.id() === "s" && replyStick.lingerReplyStickHolds("s") === true);
  check("同一条变成等待回复时不提前拆掉跟随", replyStick.lingerArmReplyStick("s", new Set(), { s: { status: "waitingUser" } }) === false && replyStick.lingerReplyStickHolds("s") === true);
  check("换到别的会话就放下这一轮跟随", replyStick.lingerArmReplyStick("other", new Set(), {}) === false && replyStick.id() === "" && replyStick.lingerReplyStickHolds("s") === false);
  replyStick.lingerArmReplyStick("s", new Set(), { s: { status: "replying" } });
  replyStick.lingerReleaseReplyStick();
  check("人滚动后不再锁在这一轮", replyStick.id() === "" && replyStick.lingerSessionReplying("s", new Set(), { s: { status: "waitingUser" } }) === false);
  function grabFn(source, name) {
    const start = source.indexOf("function " + name + "(");
    if (start < 0) throw new Error("missing " + name);
    let i = source.indexOf("{", start);
    let depth = 0;
    for (let j = i; j < source.length; j++) {
      if (source[j] === "{") depth++;
      else if (source[j] === "}") {
        depth--;
        if (depth === 0) return source.slice(start, j + 1);
      }
    }
    throw new Error("unclosed " + name);
  }
  const prefer = new Function(
    ["lingerMobileStateFrameTs", "lingerMobileTranscriptCount", "lingerMobilePreferStateFrame"]
      .map((name) => grabFn(mobileJs, name))
      .join("\n") + "\nreturn lingerMobilePreferStateFrame;"
  )();
  const older = { ts: 10, activeSession: { id: "s", messages: [1] } };
  const newer = { ts: 20, activeSession: { id: "s", messages: [1, 2] } };
  check("旧快照不能盖住已经画上的回复", prefer(newer, older) === false);
  check("更新的快照能换上回复", prefer(older, newer) === true);
  check("同一时刻消息更多的那帧留下", prefer(
    { ts: 10, activeSession: { id: "s", messages: [1, 2] } },
    { ts: 10, activeSession: { id: "s", messages: [1] } }
  ) === false);
  check("晚到正文不能回退更新的列表状态，正文由详情缓存接收", prefer(
    { ts: 30 },
    { ts: 10, activeSession: { id: "s", messages: [1, 2] } }
  ) === false);
  const withLatest = new Function(
    ["lingerMobileFollowupTexts", "lingerMobileApplyTailFollowups", "lingerMobileSessionWithLatest"]
      .map((name) => grabFn(mobileJs, name))
      .join("\n") + "\nreturn lingerMobileSessionWithLatest;"
  )();
  const cachedBeforeReply = { id: "s", messages: [{ id: "m1", role: "user", ts: 1, body: "问" }] };
  const replyMeta = { id: "s", title: "这轮", lastMessage: { id: "m2", role: "assistant", ts: 2, body: "最新回复" } };
  const opened = withLatest(cachedBeforeReply, replyMeta);
  check("点进等待回复时，缓存里没有的最新回复会补上",
    opened.messages.length === 2 && opened.messages[1].id === "m2" && opened.messages[1].body === "最新回复");
  const firstOpen = withLatest(null, replyMeta);
  check("没进过的会话也能先画出最新回复",
    firstOpen && firstOpen.messages.length === 1 && firstOpen.messages[0].body === "最新回复");
  const withImage = {
    id: "s",
    messages: [{ id: "m2", role: "assistant", ts: 2, body: "最新回复\n![a](data:image/png;base64,QQQ)" }],
  };
  const kept = withLatest(withImage, replyMeta);
  check("列表上更短的尾巴不会盖住已经带图的正文", kept.messages[0].body.indexOf("base64") >= 0);
  const grown = withLatest(
    { id: "s", messages: [{ id: "m2", role: "assistant", ts: 1, body: "短" }] },
    { id: "s", lastMessage: { id: "m2", role: "assistant", ts: 3, body: "更长的最新回复" } }
  );
  check("同一条被写长时换成新正文", grown.messages[0].body === "更长的最新回复");
  check("已经在缓存里的最后一条不重复",
    withLatest(cachedBeforeReply, { id: "s", lastMessage: { id: "m1", role: "user", ts: 1, body: "问" } }) === cachedBeforeReply);
  const awaitingTranscript = new Function(
    grabFn(mobileJs, "lingerMobileChatAwaitingTranscript") + "\nreturn lingerMobileChatAwaitingTranscript;"
  )();
  check("等待列表只有最后一条时，详情还在加载",
    awaitingTranscript({ sessionId: "s", activeSession: null, messageCount: 12, cachedCount: 0 }) === true);
  check("全量帧到了就不再转圈",
    awaitingTranscript({
      sessionId: "s",
      activeSession: { id: "s", messages: [{ id: "m1" }] },
      messageCount: 12,
      cachedCount: 0,
    }) === false);
  check("缓存已经盖住条数就不必再转圈",
    awaitingTranscript({ sessionId: "s", activeSession: null, messageCount: 2, cachedCount: 2 }) === false);
  check("空会话不转圈",
    awaitingTranscript({ sessionId: "s", messageCount: 0, cachedCount: 0 }) === false);
  const mobileHtml = fs.readFileSync(path.join(__dirname, "..", "src-tauri", "src", "mobile", "web", "index.html"), "utf8");
  const mobileCss = fs.readFileSync(path.join(__dirname, "..", "src-tauri", "src", "mobile", "web", "app.css"), "utf8");
  check("从列表进详情时，正文未到就盖住动态加载",
    /setChatLoading\(true, true\)/.test(mobileJs)
    && mobileHtml.includes('class="chat-load-skel"')
    && /#chat-loading\.is-cover/.test(mobileCss));
  const waitForSession = new Function(
    ["lingerMobileListedFront", "lingerMobileWaitForSession"].map((name) => grabFn(mobileJs, name)).join("\n")
      + "\nreturn lingerMobileWaitForSession;"
  )();
  const listedWait = waitForSession({
    viewSessionId: null,
    waitSnapshot: {
      front: null,
      pendingWaits: [],
      sessionQueueCounts: { s1: 1 },
      sessionFronts: {
        s1: { requestId: "r1", followups: ["这样就可以"], expiresAt: 99, pendingCount: 1 },
        other: { requestId: "r9", followups: ["别条"] },
      },
    },
  }, "s1", "s1");
  check("从等待列表点进来，全量帧之前就有这条的推荐",
    !!(listedWait && listedWait.front && listedWait.front.requestId === "r1"
      && listedWait.front.followups[0] === "这样就可以"
      && listedWait.pendingWaits.length === 1));
  check("列表摘要不会把别的会话的等待借过来",
    waitForSession({
      viewSessionId: null,
      waitSnapshot: { sessionFronts: { other: { requestId: "r9", followups: ["x"] } } },
    }, "s1", "s1") === null);
  const arrived = waitForSession({
    viewSessionId: "s1",
    waitSnapshot: {
      front: null,
      pendingWaits: [],
      sessionFronts: { s1: { requestId: "old", followups: ["别显示"] } },
    },
  }, "s1", "s1");
  check("全量帧到了且已经没有等待，就不再用列表上的旧推荐", arrived && arrived.front == null);
  const feed = api.lingerChatMirrorFeed;
  feed.openId.value = "mcp-1-1";
  feed.snap.value = {
    steps: [
      { kind: "user", label: "问" },
      { kind: "tool", label: "read_file", status: "completed" },
      { kind: "tool", label: "linger__wait_for_user_input", status: "in_progress" }
    ]
  };
  check("答复已经挂上等待时，做完的工具不算还在回复", api.lingerGrokMirrorStillRunning(grok) === false);
  check("答复已经挂上等待时，发送直接进这一轮", api.lingerComposerShouldQueue(grok, { requestId: "r1" }, "waitingUser") === false);
  for (const status of ["replying", "waitingUser", ""]) {
    check("ChatGPT 回复中先进队列，其余状态直接由后端核对：" + status,
      api.lingerComposerShouldQueue({ id: "chatgpt-stale-display", platform: "chatgpt" }, null, status, true) === (status === "replying"));
  }
  check("ChatGPT 已有可投递等待时直接发送", api.lingerComposerShouldQueue(
    {id:"chatgpt-ready",platform:"chatgpt"}, {requestId:"ready",parked:false}, "replying") === false);
  feed.snap.value = {
    steps: [
      { kind: "user", label: "问" },
      { kind: "think", label: "还在想" },
      { kind: "tool", label: "read_file", status: "in_progress" },
      { kind: "tool", label: "linger__wait_for_user_input", status: "in_progress" }
    ]
  };
  check("等待旁边还有没做完的工具，仍算在回复", api.lingerGrokMirrorStillRunning(grok) === true);
  check("等待旁边还有没做完的工具，有 front 仍直接发出去", api.lingerComposerShouldQueue(grok, { requestId: "r1" }, "waitingUser") === false);
  feed.openId.value = "";
  feed.snap.value = null;
  const queued = [];
  const store = {
    enqueueAction(id, item) {
      queued.push({ id, item });
    }
  };
  check("入队要带上正文", api.lingerQueueComposerSend(store, "mcp-1-1", "先别发", []) === true);
  check("入队条目是 text", queued.length === 1 && queued[0].item.type === "text" && queued[0].item.draft === "先别发");
  check("空内容不入队", api.lingerQueueComposerSend(store, "mcp-1-1", "  ", []) === false);
  check("回复中占位不再写进当前这一轮", text.indexOf("发送会写进当前这一轮") < 0);
  check("回复中占位改回加入队列", text.indexOf("助手正在回复中，发送内容将加入队列") >= 0);
  check("发送和快捷回复都问了要不要入队", text.split("lingerComposerShouldQueue").length - 1 >= 3);

  const botStore = {
    sessions: [bot],
    session_runtime_statuses: { "grokbot-1": { status: "waitingUser" } },
    outbox_by_session: { "grokbot-1": [{ type: "text", draft: "等回复完", _key: "ob-1" }] },
    isOutboxHeadEditing() { return false; },
    dequeueOutboxHead(id) {
      const [head, ...rest] = this.outbox_by_session[id];
      this.outbox_by_session[id] = rest;
      return head;
    },
    removeOutboxItem(id, key) {
      this.outbox_by_session[id] = this.outbox_by_session[id].filter(item => item._key !== key);
    },
    async submitReply(_id, body) {
      this.sent = body;
      return true;
    }
  };
  check("Bot 空闲后把队列发出去", await api.lingerFlushIdleGrokBotOutbox(botStore) === true && botStore.sent === "等回复完");
  botStore.session_runtime_statuses["grokbot-1"].status = "replying";
  botStore.outbox_by_session["grokbot-1"] = [{ type: "text", draft: "还在回复", _key: "ob-2" }];
  botStore.sent = "";
  check("Bot 回复中先留在队列", await api.lingerFlushIdleGrokBotOutbox(botStore) === false && botStore.sent === "" && botStore.outbox_by_session["grokbot-1"].length === 1);
  const grokStore = {
    sessions: [grok],
    session_runtime_statuses: { "mcp-1-1": { status: "" } },
    outbox_by_session: { "mcp-1-1": [{ type: "text", draft: "留给下一次等待", _key: "ob-3" }] },
    dequeueOutboxHead() { throw new Error("Grok CLI 不该在回复结束时被 Bot 冲刷冲掉"); },
    async submitReply() { throw new Error("Grok CLI 不该被 Bot 冲刷发出"); }
  };
  check("Grok CLI 的队列不靠 Bot 冲刷", await api.lingerFlushIdleGrokBotOutbox(grokStore) === false);
}

{
  const split = new Function(`${extract("lingerSplitQuestionBody")}\n${extract("lingerEmbeddedImageLine")}\nreturn lingerSplitQuestionBody;`)();
  const plain = split("把重发加上");
  check("重发只留提问文字", plain.text === "把重发加上" && plain.images.length === 0);
  const wrapped = split("<user_query>\n当前问题\n</user_query>");
  check("重发剥掉整段 user_query", wrapped.text === "当前问题" && wrapped.images.length === 0);
  const withImage = split("![图](data:image/png;base64,QQ==)\n\n看这张");
  check("重发把图片从正文拆开", withImage.text === "看这张" && withImage.images.length === 1 && withImage.images[0].mimeType === "image/png" && withImage.images[0].data === "QQ==" && withImage.images[0].name === "图");
  const onlyImage = split("![图](data:image/png;base64,QQ==)");
  check("只有图也能重发", onlyImage.text === "" && onlyImage.images.length === 1);
  check("用户行挂了重发按钮", text.includes('class: _0xfe3be8(["linger-resend"') && text.includes('title: "用这条提问重新发送"') && text.includes("onResend: lingerOnResend"));
  const panelCss = fs.readFileSync(path.join(__dirname, "..", "frontend", "assets", "linger-panel.css"), "utf8");
  const resendBlock = (panelCss.match(/\.linger-ui-msg-row\.user \.linger-resend \{[^}]*\}/) || [""])[0];
  check("悬停才把重发展开", text.includes("onPointerenter: lingerRowHotOn") && text.includes("onPointerleave: lingerRowHotOff") && text.includes('"is-hot": lingerRowHot.value') && /\.linger-ui-msg-row\.user \.linger-resend\.is-hot/.test(panelCss) && /opacity:\s*0/.test(resendBlock) && /visibility:\s*hidden/.test(resendBlock) && !/\.linger-ui-msg-row\.user:hover \.linger-resend/.test(panelCss) && !/\.linger-ui-msg-row\.user:focus-within \.linger-resend/.test(panelCss));
}

{
  const vm = require("vm");
  const viewSrc = fs.readFileSync(path.join(__dirname, "..", "frontend", "assets", "linger-image-view.js"), "utf8");
  const listeners = new Map();
  function listenKey(type, capture) {
    return type + (capture ? ":c" : ":b");
  }
  function create(tag) {
    const node = {
      tagName: String(tag).toUpperCase(),
      nodeType: 1,
      className: "",
      children: [],
      parentNode: null,
      attrs: {},
      hidden: false,
      textContent: "",
      tabIndex: -1,
      alt: "",
      src: "",
      draggable: true,
      type: "",
      focused: false,
      _ls: {},
      setAttribute(name, value) {
        this.attrs[name] = String(value);
        if (name === "src") this.src = String(value);
        if (name === "alt") this.alt = String(value);
        if (name === "tabindex") this.tabIndex = Number(value);
      },
      getAttribute(name) {
        return Object.prototype.hasOwnProperty.call(this.attrs, name) ? this.attrs[name] : null;
      },
      appendChild(child) {
        child.parentNode = this;
        this.children.push(child);
        return child;
      },
      append(...kids) {
        kids.forEach((kid) => this.appendChild(kid));
      },
      removeChild(child) {
        const at = this.children.indexOf(child);
        if (at >= 0) this.children.splice(at, 1);
        child.parentNode = null;
      },
      focus() {
        this.focused = true;
      },
      addEventListener(type, fn) {
        this._ls[type] = (this._ls[type] || []).concat(fn);
      },
      querySelector(sel) {
        return this.querySelectorAll(sel)[0] || null;
      },
      querySelectorAll(sel) {
        const wants = sel.split(",").map((part) => part.trim());
        const matches = (el) => wants.some((want) => {
          if (want.startsWith(".")) return el.className.split(/\s+/).includes(want.slice(1));
          return el.tagName === want.toUpperCase();
        });
        const out = [];
        const walk = (el) => {
          (el.children || []).forEach((child) => {
            if (matches(child)) out.push(child);
            walk(child);
          });
        };
        walk(this);
        return out;
      },
      closest(sel) {
        const wants = sel.split(",").map((part) => part.trim());
        let el = this;
        while (el) {
          const classes = (el.className || "").split(/\s+/);
          if (wants.some((want) => want.startsWith(".") && classes.includes(want.slice(1)))) return el;
          el = el.parentNode;
        }
        return null;
      }
    };
    node.classList = {
      contains(name) {
        return node.className.split(/\s+/).includes(name);
      }
    };
    return node;
  }
  const body = create("body");
  const document = {
    body,
    createElement: create,
    addEventListener(type, fn, capture) {
      const key = listenKey(type, capture);
      listeners.set(key, (listeners.get(key) || []).concat(fn));
    },
    removeEventListener() {}
  };
  function fire(target, type, extra) {
    const event = Object.assign({
      target,
      key: "",
      defaultPrevented: false,
      stopped: false,
      preventDefault() { this.defaultPrevented = true; },
      stopPropagation() { this.stopped = true; },
      stopImmediatePropagation() { this.stopped = true; this.immediate = true; }
    }, extra);
    const caps = listeners.get(listenKey(type, true)) || [];
    for (const fn of caps) {
      fn(event);
      if (event.immediate) break;
    }
    return event;
  }
  function clickNode(node) {
    const event = {
      target: node,
      preventDefault() {},
      stopPropagation() {}
    };
    (node._ls.click || []).forEach((fn) => fn(event));
  }
  const sandbox = { window: {}, document, console };
  sandbox.window.document = document;
  vm.runInNewContext(viewSrc, sandbox);
  const strip = create("div");
  strip.className = "linger-ui-composer__thumbs";
  function thumb(src, alt) {
    const box = create("span");
    box.className = "linger-ui-composer__thumb";
    const pic = create("img");
    pic.className = "linger-ui-composer__thumb-img";
    pic.setAttribute("src", src);
    pic.setAttribute("alt", alt);
    const remove = create("button");
    remove.className = "linger-ui-composer__thumb-x";
    box.append(pic, remove);
    strip.appendChild(box);
    return { box, pic, remove };
  }
  const first = thumb("data:image/png;base64,QQ==", "第一张");
  const second = thumb("data:image/png;base64,Qg==", "第二张");
  body.appendChild(strip);
  const removed = fire(first.remove, "click");
  check("点移除不该打开大图", !removed.defaultPrevented && !body.querySelector(".linger-image-view"));
  const opened = fire(first.pic, "click");
  const view = body.querySelector(".linger-image-view");
  const shown = view && view.querySelector("img");
  check("点缩略图打开原图", opened.defaultPrevented && !!view && shown && shown.src === "data:image/png;base64,QQ==" && shown.alt === "第一张");
  check("多张图有页码", view && view.querySelector(".linger-image-view__count").textContent === "1 / 2");
  clickNode(view.querySelector(".linger-image-view__nav--next"));
  check("下一张切到第二张", shown.src === "data:image/png;base64,Qg==" && view.querySelector(".linger-image-view__count").textContent === "2 / 2");
  fire(view, "keydown", { key: "ArrowLeft" });
  check("左方向键回到上一张", shown.src === "data:image/png;base64,QQ==");
  const escaped = fire(view, "keydown", { key: "Escape" });
  check("Esc 关掉大图", escaped.defaultPrevented && !body.querySelector(".linger-image-view"));
  check("空列表不打开", sandbox.window.lingerViewAttachedImages([], 0) === undefined && !body.querySelector(".linger-image-view"));
  sandbox.window.lingerViewAttachedImages([{ src: "data:image/png;base64,Qw==", alt: "单张" }], 0);
  const single = body.querySelector(".linger-image-view");
  check("只有一张时不显示翻页", !!single && single.querySelector(".linger-image-view__nav--next").hidden === true && single.querySelector(".linger-image-view__count").hidden === true);
  fire(first.box, "mouseover");
  check("缩略图补上可查看", first.box.getAttribute("role") === "button" && first.box.getAttribute("title") === "查看图片" && first.box.tabIndex === 0);
  check("输入框缩略图声明了查看", text.includes('class: "linger-ui-composer__thumb"') && text.includes('title: "查看图片"') && text.includes('role: "button"'));
  const indexHtml = fs.readFileSync(path.join(__dirname, "..", "frontend", "index.html"), "utf8");
  check("大图脚本挂上了", indexHtml.includes("linger-image-view.js"));
  const panelCss = fs.readFileSync(path.join(__dirname, "..", "frontend", "assets", "linger-panel.css"), "utf8");
  check("大图盖住输入框", panelCss.includes(".linger-image-view {") && panelCss.includes("z-index: 2147483001"));
}

{
  const chipAt = text.indexOf('class: "linger-ui-followup__chip"');
  const pickAt = text.indexOf('_0x4235bc("pick", _0x139a19)');
  check("建议文字仍直接发送", chipAt > 0 && pickAt > chipAt);
  check("推荐指令仅显示文字按钮", !text.includes("linger-ui-followup__insert") && !text.includes("linger-ui-followup__icon"));
  check("推荐指令保留填入草稿链路", text.includes("onFill: lingerEmitFollowupFill") && text.includes("onFillOnly: lingerFillFollowupDraft")
    && text.includes('.fillDraft(String(_0xtext || ""), options)'));
}

checkMirrorToggle().then(checkMirrorDelta).then(checkStepExpand).then(checkAvatar).then(checkComposerQueue).then(() => {
  if (failures.length) {
    console.error("烟测失败：\n- " + failures.join("\n- "));
    process.exit(1);
  }
  console.log("烟测通过：渲染树形状、patchFlag、掩码不回填、空快照、告知分支与订阅生命周期均正常。");
});
