/**
 * 把退款那一块渲成一张 PNG，不用重新打包就能看界面。
 *
 * 前端资源是编译进二进制的（`frontendDist`），所以改一行 `AppShell` 也得整个
 * `cargo tauri build` 才看得见——一次四分钟。这个脚本走另一条路：把**真的**渲染
 * 函数抽出来跑一遍，套上**真的**三份样式表，用无头 Edge 截图。看到的是这份代码
 * 自己画出来的东西，不是照着描的图。
 *
 * 跑法：`node tools/panel-preview.cjs [输出.png] [refund|sidebar|header|all]`（默认 all）
 *
 * **它证明不了什么**：这里没有 Vue 的响应式，也没有真实交互——输入、防抖、
 * 命令往返都不在。它只回答「这一块长什么样、文案对不对、布局有没有塌」。
 * 逻辑正确性归 `panel-smoke.cjs`，真实交互归真机。
 *
 * 桩件名（`_0x2a5422` 这些）跟着 AppShell 的混淆产物走，与 `panel-smoke.cjs`
 * 是同一批。哪天重新打包、符号换了一批，两个脚本会一起报「找不到 xxx」——
 * 那不是误报，是提醒你手改的那几块得照新符号重接一遍。
 */
const fs = require("fs");
const os = require("os");
const path = require("path");
const { spawnSync } = require("child_process");

const ROOT = path.join(__dirname, "..");
const ASSETS = path.join(ROOT, "frontend", "assets");
const SRC = path.join(ASSETS, "AppShell-BD2qs8dX.js");
/** 与 index.html 里的加载顺序逐条对齐——顺序变了，覆盖关系就变了。 */
const STYLES = [
  "style-dvEcO-n1.css",
  "perf-override.css",
  "linger-panel.css",
  "linger-motion.css",
  "linger-settings.css",
  "linger-sidebar.css",
  "linger-toast.css",
  "linger-queue.css",
  "linger-shape.css",
];

/** CSS 变量挂在 `[data-v-16f19d09]:root` 上，组件样式带 `[data-v-2cc839d6]`。 */
const ROOT_SCOPE = "data-v-16f19d09";
const PANEL_SCOPE = "data-v-2cc839d6";
/** 侧栏是另一个组件，scopeId 与面板不同（见 style-*.css 里那批 .linger-ui-sidebar__* 规则）。 */
const SIDEBAR_SCOPE = "data-v-ae6d555e";
/** 聊天区（MainChatLayout）又是一个：顶栏那批 .linger-ui-main__* 规则带的是它。 */
const MAIN_SCOPE = "data-v-97b06a54";

const BROWSERS = [
  "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
  "C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe",
  "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
  "C:\\Program Files (x86)\\Google\\Chrome\\Application\\chrome.exe",
];

const text = fs.readFileSync(SRC, "utf8");

function extract(name) {
  const marker = `function ${name}(`;
  let start = text.indexOf(marker);
  if (start < 0) throw new Error(`找不到 ${name}`);
  if (text.slice(start - 6, start) === "async ") start -= 6;
  let depth = 0;
  const i = text.indexOf("{", start);
  for (let j = i; j < text.length; j++) {
    if (text[j] === "{") depth++;
    else if (text[j] === "}" && --depth === 0) return text.slice(start, j + 1);
  }
  throw new Error(`${name} 的大括号没闭合`);
}

const FRAGMENT = Symbol("Fragment");
const node = (tag, props, children) => ({ tag, props: props || {}, children });

const stubs = {
  _0x2a5422: node,
  _0x36df42: () => {},
  _0x8f83dc: node,
  _0x16d010: (v) => (v == null ? "" : String(v)),
  _0xfe3be8: (v) => {
    if (typeof v === "string") return v;
    if (Array.isArray(v)) return v.map(stubs._0xfe3be8).filter(Boolean).join(" ");
    if (v && typeof v === "object") return Object.keys(v).filter((k) => v[k]).join(" ");
    return "";
  },
  _0x5495b8: FRAGMENT,
  _0x1d25d8: (list, fn) => (list || []).map(fn),
  _0x5cfb4b: () => null,
};

const injected = {
  lingerRefundDelayMax: 3600,
  lingerRefundModeId: "refund",
  lingerModeId: { value: "refund" },
  lingerRefund: { value: null },
};

const source = [
  extract("lingerTokenBadge"),
  extract("lingerBalanceText"),
  extract("lingerRefundStatusText"),
  extract("lingerRefundClampDelay"),
  extract("lingerRefundBodyError"),
  extract("lingerRefundBlock"),
  extract("lingerRefundBar"),
  "return { lingerRefundBlock, lingerRefundBar };",
].join("\n\n");

const api = new Function(...Object.keys(stubs), ...Object.keys(injected), source)(
  ...Object.values(stubs),
  ...Object.values(injected),
);

// -- 树 → HTML ---------------------------------------------------------------

const VOID_TAGS = new Set(["input", "br", "hr", "img"]);

function esc(v) {
  return String(v)
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

function attrs(props, scope = PANEL_SCOPE) {
  const out = [` ${scope}=""`];
  for (const [key, value] of Object.entries(props || {})) {
    // 事件处理器渲不出来，也不需要——这张图只回答「长什么样」。`key` 是 Vue 的，不是 DOM 的。
    if (key === "key" || key.startsWith("on") || value == null || value === false) continue;
    if (value === true) out.push(` ${key}`);
    else out.push(` ${key}="${esc(value)}"`);
  }
  return out.join("");
}

/** `scope` 是元素要带的 scopeId：面板那批默认 PANEL_SCOPE，顶栏那格传 MAIN_SCOPE。 */
function render(tree, scope = PANEL_SCOPE) {
  if (tree == null || tree === false) return "";
  if (Array.isArray(tree)) return tree.map((t) => render(t, scope)).join("");
  if (typeof tree !== "object") return esc(tree);
  const { tag, props, children } = tree;
  if (tag === FRAGMENT) return render(children, scope);
  // textarea 的值是文本内容，不是属性；照属性渲会得到一个空框。
  if (tag === "textarea") {
    const { value, ...rest } = props || {};
    return `<textarea${attrs(rest, scope)}>${esc(value == null ? "" : value)}</textarea>`;
  }
  if (VOID_TAGS.has(tag)) return `<${tag}${attrs(props, scope)}>`;
  return `<${tag}${attrs(props, scope)}>${render(children, scope)}</${tag}>`;
}

// -- 假数据 ------------------------------------------------------------------

const now = Date.now();
const snapshot = {
  config: {
    enabled: true,
    delaySeconds: 4,
    serviceUrl: "https://api.example.com/v1/refund/process",
    requestBody: '{\n  "token": "{{token}}",\n  "source": "linger"\n}',
  },
  secrets: {
    manualToken: { present: true, mask: "user_01A…sig" },
    card: { present: true, mask: "CARD-123…6789" },
  },
  status: { phase: "pending", message: "将在 4 秒后请求主线处理。", dueAtMs: now + 4000 },
  balance: { phase: "ok", remainingUses: 6, totalUses: 10 },
  tokenCheck: { verdict: "valid", message: "凭证有效（a@b.com）。" },
  log: [
    { seq: 1, atMs: now - 9000, tone: "info", text: "请求 https://api.example.com/v1/refund/process" },
    { seq: 2, atMs: now - 6000, tone: "progress", text: "正在提交处理请求…" },
    { seq: 3, atMs: now - 2000, tone: "ok", text: "处理完成，剩余 6 次。" },
  ],
};

/** 与后端 `modes::registry()` 里 refund 那一档逐字对齐。 */
const fields = [
  { key: "enabled", label: "自动请求" },
  { key: "delaySeconds", label: "停靠后延迟几秒请求" },
  { key: "serviceUrl", label: "退款 API 地址", placeholder: "https://…/api/v1/process" },
  { key: "requestBody", label: "请求参数（JSON）", placeholder: "留空则用出厂那份" },
  { key: "manualToken", label: "登录凭证", placeholder: "user_xxx::eyJ… 粘贴后自动保存" },
  { key: "cardCode", label: "卡密", placeholder: "粘贴卡密，自动保存" },
];

const noop = () => {};
const handlers = {};
for (const key of ["onTokenInput", "onCardInput", "onUrlInput", "onBodyInput", "onEnabled",
  "onCheckToken", "onRunNow", "onCancel", "onClearLog", "onToggleLog",
  "onDelayStep", "onDelayInput"]) {
  handlers[key] = noop;
}

function block(overrides) {
  const snap = overrides.snapshot || snapshot;
  return api.lingerRefundBlock({
    busy: false,
    snapshot: snap,
    fields,
    tokenDraft: "",
    cardDraft: "",
    urlText: snap.config.serviceUrl,
    bodyText: snap.config.requestBody,
    delayText: "4",
    disclosure: "",
    logOpen: true,
    tick: 0,
    ...handlers,
    ...overrides,
  });
}

function bar(snap) {
  injected.lingerRefund.value = snap;
  return api.lingerRefundBar();
}

// -- 侧栏按项目分组 -----------------------------------------------------------
//
// **这一格与上面几格不是一个成色，别混着信。** 退款那几块是把真的渲染函数抽出来
// 跑一遍；侧栏的会话行长在编译产物的组件里，`extract()` 只认模块级 `function`，
// 捞不出来。所以这里的做法是：分组本身走**真的** `lingerBuildGroups`，组头的标签、
// 类名与子节点顺序照 AppShell 里那段渲染逐字誊一遍，会话行只摆一个够撑出行高的
// 简版。它能回答的是「组头长什么样、粘顶盖不盖得住、三种主题下配色对不对」，
// 回答不了「渲染函数本身写对没有」——那一半归 panel-smoke.cjs 的 8g 一节。
const groupApi = new Function(
  [
    extract("lingerNormalizeGroupKey"),
    "const _0x36158c = () => ({});",
    extract("lingerProjectGroupPath"),
    extract("lingerGroupDisplayName"),
    extract("lingerLooksMintedSessionId"),
    extract("lingerWorkspaceIsAuthoritative"),
    extract("lingerSortSessionsByRecent"),
    extract("lingerBuildGroups"),
    'var lingerUngroupedGroupKey = "__ungrouped__";',
    "return { lingerBuildGroups };",
  ].join("\n\n"),
)();

const sv = ` ${SIDEBAR_SCOPE}=""`;

/**
 * 会话行的简版：类名与 AppShell 里那段 `.linger-ui-sidebar__item` 逐条对齐。
 *
 * 置顶分隔线的判据照渲染函数原样搬过来（本组这一份清单、本组内的下标）。
 * 改之前那里拿的是渲染下标去索引 `props.sessions`，搜索时就画错位置；
 * 摆进这张图是为了肉眼确认它现在落在每组自己的置顶段末尾。
 */
function sidebarRow(session, active, list, index) {
  const cls = ["linger-ui-sidebar__item"];
  if (active) cls.push("active");
  if (session.pinned) cls.push("linger-ui-sidebar__item--pinned");
  // 未读修饰类与行尾那枚圆点：位置照渲染函数（info 之后、actions 之前）。
  if (session.unread) cls.push("linger-ui-sidebar__item--unread");
  // 与 AppShell 同一判据：waitingUser 才算「在线」，replying / 重试不算离线。
  if (!session.online && !session.replying) cls.push("linger-ui-sidebar__item--offline");
  const statusCls = ["linger-ui-sidebar__item-status"];
  if (session.replying) statusCls.push("linger-ui-sidebar__item-status--replying");
  else if (session.online) statusCls.push("linger-ui-sidebar__item-status--online");
  const statusText = session.replying ? "回复中" : session.online ? "等待回复" : "离线";
  const divider = session.pinned && index < list.length - 1 && !list[index + 1].pinned;
  return `<div class="${cls.join(" ")}"${sv}>`
    + (divider ? `<div class="linger-ui-sidebar__pin-divider"${sv}></div>` : "")
    + (session.pinned ? `<i class="bx bx-pin linger-ui-sidebar__pin-icon"${sv}></i>` : "")
    + `<div class="linger-ui-sidebar__item-info"${sv}>`
    + `<span class="linger-ui-sidebar__item-title"${sv}>${esc(session.title)}</span>`
    + `<span class="linger-ui-sidebar__item-id"${sv}>`
    + `<span class="${statusCls.join(" ")}"${sv}><i class="bx bx-plug" aria-hidden="true"${sv}></i> ${esc(statusText)}</span>`
    + `<span class="linger-ui-sidebar__item-id-text"${sv}>${esc(session.id)}</span>`
    + `</span></div>`
    + (session.unread ? `<span class="linger-ui-sidebar__item-unread" aria-label="未读"${sv}></span>` : "")
    + `</div>`;
}

function sidebarStatusKind(session) {
  if (session.replying) return "replying";
  if (session.online) return "waitingUser";
  return "offline";
}

/** 芯片条：类名 / role 与 AppShell 里 lingerSidebarStatusFilterProps 对齐。计数按全量。 */
function sidebarFilterBar(sessions, on) {
  const counts = { all: 0, waitingUser: 0, replying: 0, offline: 0 };
  for (const s of sessions) {
    counts.all++;
    counts[sidebarStatusKind(s)]++;
  }
  const chips = [
    ["all", "全部"],
    ["waitingUser", "等待回复"],
    ["replying", "回复中"],
    ["offline", "离线"],
  ];
  return `<div class="linger-ui-sidebar__status-filter" role="radiogroup" aria-label="按状态过滤"${sv}>`
    + chips.map(([value, label]) => {
      const active = value === on;
      return `<button type="button" role="radio" aria-checked="${active ? "true" : "false"}"`
        + ` class="linger-ui-sidebar__status-chip${active ? " linger-ui-sidebar__status-chip--on" : ""}"${sv}>`
        + `<span class="linger-ui-sidebar__status-chip-label"${sv}>${esc(label)}</span>`
        + `<span class="linger-ui-sidebar__status-chip-count"${sv}>${counts[value]}</span>`
        + `</button>`;
    }).join("")
    + `</div>`;
}

/** 组头：标签、类名、子节点顺序与渲染函数里那段逐字一致。 */
function sidebarHead(group) {
  const cls = ["linger-ui-sidebar__group-head"];
  if (group.current) cls.push("linger-ui-sidebar__group-head--current");
  if (group.collapsed) cls.push("linger-ui-sidebar__group-head--collapsed");
  const add = group.path
    ? `<button type="button" class="linger-ui-sidebar__group-add" title="在 ${esc(group.name)} 新建会话"`
      + ` aria-label="在 ${esc(group.name)} 新建会话"${sv}>`
      + `<svg class="linger-ui-sidebar__group-add-icon" viewBox="0 0 16 16" fill="none" stroke="currentColor"`
      + ` stroke-width="1.8" stroke-linecap="round" aria-hidden="true"${sv}>`
      + `<path d="M8 3v10M3 8h10"${sv}></path></svg></button>`
    : "";
  return `<div class="${cls.join(" ")}" data-group-key="${esc(group.key)}" title="${esc(group.hint)}"${sv}>`
    + `<button type="button" class="linger-ui-sidebar__group-toggle" title="${esc(group.hint)}"`
    + ` aria-expanded="${!group.collapsed}"${sv}>`
    + `<svg class="linger-ui-sidebar__group-caret" viewBox="0 0 24 24" fill="none" stroke="currentColor"`
    + ` stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"${sv}>`
    + `<path d="M6 9L12 15L18 9"${sv}></path></svg>`
    + `<span class="linger-ui-sidebar__group-name"${sv}>${esc(group.name)}</span>`
    + `<span class="linger-ui-sidebar__group-count"${sv}>${group.count}</span>`
    + `</button>${add}</div>`;
}

function sidebarGroupsToggle(allCollapsed) {
  const top = allCollapsed ? "M7 9L12 4L17 9" : "M7 4L12 9L17 4";
  const bottom = allCollapsed ? "M7 15L12 20L17 15" : "M7 20L12 15L17 20";
  return `<button type="button" class="linger-ui-sidebar__groups-toggle"`
    + ` aria-label="${allCollapsed ? "全部展开分组" : "全部折叠分组"}"${sv}>`
    + `<svg class="linger-ui-sidebar__groups-toggle-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor"`
    + ` stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"${sv}>`
    + `<path d="${top}"${sv}></path><path d="${bottom}"${sv}></path></svg></button>`;
}

function sidebarTitleRow(count, showToggle, allCollapsed) {
  return `<div class="linger-ui-sidebar__header"${sv}>`
    + `<div class="linger-ui-sidebar__header-title"${sv}>`
    + `<span class="linger-ui-sidebar__title"${sv}>会话</span>`
    + `<span class="linger-ui-sidebar__count"${sv}>(${count})</span>`
    + (showToggle ? sidebarGroupsToggle(allCollapsed) : "")
    + `</div></div>`;
}

function sidebarShot(sessions, cwd, collapsedKeys, searching, unreadIds, filter) {
  const unread = new Set(unreadIds || []);
  sessions = sessions.map((s) => (unread.has(s.id) ? { ...s, unread: true } : s));
  const shown = !filter || filter === "all"
    ? sessions
    : sessions.filter((s) => sidebarStatusKind(s) === filter);
  const groups = groupApi.lingerBuildGroups(shown, cwd, new Set(collapsedKeys), searching);
  const body = groups
    .map((g) => (g.head ? sidebarHead(g) : "")
      + g.sessions.map((s, i) => sidebarRow(s, s.active, g.sessions, i)).join(""))
    .join("");
  const chips = filter ? sidebarFilterBar(sessions, filter) : "";
  const headed = groups.some((g) => g.head);
  const allCollapsed = headed && groups.filter((g) => g.head).every((g) => g.collapsed);
  const title = sidebarTitleRow(shown.length, headed && !searching, allCollapsed);
  return `<div class="linger-ui-sidebar"${sv}>${title}${chips}<div class="linger-ui-sidebar__list"${sv}>${body}</div></div>`;
}

const SIDEBAR_CWD = "C:\\lcc\\workspace\\empty\\linger";
const sidebarSessions = [
  { id: "mcp-45436-2", title: "会话分组 UI", workspace: "C:/lcc/workspace/empty/linger", workspace_source: "authoritative", pinned: true, online: true, active: true },
  { id: "mcp-45436-3", title: "回复中状态探针", workspace: "C:/lcc/workspace/empty/linger", workspace_source: "authoritative", replying: true },
  { id: "mcp-45436-7", title: "标题栏主题与预览", workspace: "C:/lcc/workspace/empty/linger", workspace_source: "authoritative" },
  { id: "mcp-51200-1", title: "短剧后台接口", workspace: "C:/lcc/workspace/huizhi-playlet-app", workspace_source: "authoritative", online: true },
  { id: "mcp-51200-4", title: "播放器埋点", workspace: "C:/lcc/workspace/huizhi-playlet-app", workspace_source: "authoritative" },
  { id: "mcp-64732-1", title: "设置抽屉", workspace: null },
  { id: "mcp-64732-5", title: "salak 逆向", workspace: null },
];

// 三格并排：填好的、地址与参数都填错的、还有底栏那一条的三种态。
const columns = [
  ["填好的样子", render(block({}))],
  [
    // 顺带看两步开启的中间那一步：还没开、但等着第二下确认，
    // 「开启」那格是黄虚线的「待确认」，与第一列已开启的蓝实线对照着看。
    "填错时当场就说 · 待确认",
    render(
      block({
        snapshot: { ...snapshot, config: { ...snapshot.config, enabled: false } },
        urlText: "api.example.com/v1/refund",
        bodyText: '{"token": ',
        disclosure: "开启后，等这一批全部停靠再过设定的秒数，linger 会按你填的参数把 Cursor 账号登录态发送到 https://api.example.com/v1/refund/process，由它撤销这批会话产生的用量扣费。",
      }),
    ),
  ],
  [
    "底栏三种态",
    [
      render(bar(snapshot)),
      render(bar({ ...snapshot, config: { ...snapshot.config, serviceUrl: "" } })),
      render(bar({ ...snapshot, secrets: { manualToken: {}, card: {} } })),
      render(bar({ ...snapshot, config: { ...snapshot.config, enabled: false } })),
    ].join('<div style="height:10px"></div>'),
  ],
];

// 侧栏那一排：分组的三种形态，外加折叠一组之后的样子。第四格刻意摆「全都没盖过章」
// ——真机存量会话就是这样，而它必须与改动前逐字一样（不出组头），否则一上线
// 所有人都会以为会话被归到哪儿去了。
const sidebarColumns = [
  ["按项目分组", sidebarShot(sidebarSessions, SIDEBAR_CWD, [], false)],
  ["折叠一组（计数留着）", sidebarShot(sidebarSessions, SIDEBAR_CWD, ["c:/lcc/workspace/huizhi-playlet-app"], false)],
  ["全部分组已折（一键图标改向外）", sidebarShot(sidebarSessions, SIDEBAR_CWD, [
    "c:/lcc/workspace/empty/linger",
    "c:/lcc/workspace/huizhi-playlet-app",
    "__ungrouped__",
  ], false)],
  ["搜索中：塌成平铺", sidebarShot(sidebarSessions.slice(0, 4), SIDEBAR_CWD, [], true)],
  ["全都没盖过章：不出组头", sidebarShot(sidebarSessions.slice(5), SIDEBAR_CWD, [], false)],
  // 第五格专看未读：三条未读里刻意让一条落在 active 行上——「选中 + 未读」是最容易
  // 撞色的组合（active 行本来就有 accent 底与左竖条），得肉眼确认两者分得开。
  [
    "三条未读（含 active 行）",
    sidebarShot(sidebarSessions, SIDEBAR_CWD, [], false, ["mcp-45436-2", "mcp-51200-1", "mcp-64732-5"]),
  ],
  [
    "滤离线：整行淡 + 芯片选中",
    sidebarShot(sidebarSessions, SIDEBAR_CWD, [], false, [], "offline"),
  ],
];

// -- 聊天区顶栏：会话名 + 弱化的短 ID -------------------------------------------
//
// 成色介于上两格之间：标题与短 ID 那两格是**真的** `lingerMainSessionHead` 跑出来的
// （显示名走真的 sessionDisplay `n / r / t`），外面的 header / 图标 / 工具栏三个按钮是照
// AppShell 里 MainChatLayout 那段渲染誊的简版——图标在应用里是个组件（ShellIcon），
// 这里用 boxicon 占位。容器查询挂在 `.linger-ui-main` 上（主样式给它 container-type），
// 所以外壳必须带 `.linger-ui-main` + MAIN_SCOPE，宽度由每一格自己给。
// 它能回答「标题读起来像标题、短 ID 够不够弱、窄下去谁先让位」；渲染函数写对没有归
// panel-smoke.cjs 的 8m。
const SESSION_DISPLAY_SRC = path.join(ASSETS, "sessionDisplay-BCt9wAD1.js");
const sessionDisplay = (() => {
  // 与 panel-smoke.cjs 同一招：拷成 .mjs 后同步 require（Node ≥ 22.12 的 require(esm)）。
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "linger-preview-sd-"));
  const probe = path.join(dir, "sessionDisplay.mjs");
  fs.writeFileSync(probe, fs.readFileSync(SESSION_DISPLAY_SRC, "utf8"));
  try {
    return require(probe);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
})();
const headApi = new Function(
  ...Object.keys(stubs),
  "lingerSessionName",
  "_0x4b6a83",
  "_0x344903",
  [
    'var Xp = ["title"];',
    'var lingerMainSessionIdProps = { key: 0, class: "linger-ui-main__session-id" };',
    extract("lingerMainSessionHead"),
    "return { lingerMainSessionHead };",
  ].join("\n\n"),
)(...Object.values(stubs), sessionDisplay.n, sessionDisplay.r, sessionDisplay.t);

const mv = ` ${MAIN_SCOPE}=""`;
const toolBtn = (icon, label) =>
  `<button class="linger-ui-main__tool-btn"${mv}><i class="bx ${icon}"${mv}></i><span${mv}>${esc(label)}</span></button>`;

function headerShot(session, width) {
  return `<div class="linger-ui-main"${mv} style="width:${width}px">`
    + `<header class="linger-ui-main__header"${mv}>`
    + `<div class="linger-ui-main__session-info"${mv}>`
    + `<i class="bx bx-message linger-ui-main__session-icon"${mv}></i>`
    + render(headApi.lingerMainSessionHead(session), MAIN_SCOPE)
    + `</div>`
    + `<div class="linger-ui-main__toolbar"${mv}>`
    + toolBtn("bx-broadcast", "群发消息") + toolBtn("bx-user-circle", "账号管理") + toolBtn("bx-cog", "设置")
    + `</div></header></div>`;
}

const HEAD_UUID = "6841d733-1a2b-4c3d-9e8f-0011c99a443bd";
const headerColumns = [
  ["有名字：标题 + 弱化的 #短ID（1000px）", headerShot({ id: HEAD_UUID, title: "智能体详情·作品列表" }, 1000)],
  [
    "agent 起了一整句：省略号收尾，工具栏不被顶出去（1000px）",
    headerShot({ id: HEAD_UUID, title: "把智能体详情页的作品列表改成瀑布流，并补上按时间与热度排序的两个切换按钮，顺带修一下空态文案" }, 1000),
  ],
  ["没名字（标题还是那串 id）：只画一枚短 ID（1000px）", headerShot({ id: HEAD_UUID, title: HEAD_UUID }, 1000)],
  ["640px：短 ID 先让位，标题还在", headerShot({ id: HEAD_UUID, title: "智能体详情·作品列表" }, 640)],
  ["520px：工具栏文字也收起", headerShot({ id: HEAD_UUID, title: "智能体详情·作品列表" }, 520)],
];

const SECTIONS = { refund: [1220, 1000], sidebar: [1620, 720], header: [1100, 560], all: [1620, 2280] };
const section = SECTIONS[process.argv[3]] ? process.argv[3] : "all";
const [winW, winH] = SECTIONS[section];
const show = (name) => section === "all" || section === name;

const links = STYLES.map(
  (name) => `<link rel="stylesheet" href="file:///${path.join(ASSETS, name).replace(/\\/g, "/")}">`,
).join("\n  ");

const shotBlock = (title, body, wrap) =>
  `<div class="shot ${wrap}"><h2>${esc(title)}</h2>${body}</div>`;

const refundShots = columns
  .map(([title, body]) => shotBlock(title, `<div class="ac-config" ${PANEL_SCOPE}="">${body}</div>`, "shot--panel"))
  .join("\n    ");
const sidebarShots = sidebarColumns
  .map(([title, body]) => shotBlock(title, body, "shot--sidebar"))
  .join("\n    ");
const headerShots = headerColumns
  .map(([title, body]) => shotBlock(title, body, "shot--header"))
  .join("\n    ");

const html = `<!doctype html>
<html ${ROOT_SCOPE}="">
<head>
  <meta charset="utf-8">
  ${links}
  <style>
    /* 主样式里的 @font-face 指的是 /assets/boxicons-*，绝对路径——页面从
       临时目录以 file:// 打开时它解析成 file:///C:/assets/…，必然 404，所有
       bx-* 图标都会退成豆腐块。字体文件本身在仓库里，这里按真实路径重挂一次。
       只影响这张图：应用是从 / 提供资源的，那边本来就对。 */
    @font-face {
      font-family: 'boxicons';
      font-weight: 400;
      font-style: normal;
      src: url('file:///${path.join(ASSETS, "boxicons-CeGEncwm.woff2").replace(/\\/g, "/")}') format('woff2');
    }
    /* 只为这张图服务：面板在应用里是嵌在侧栏里的，单独渲要自己给个底和宽度。 */
    body { margin: 0; padding: 20px; background: #1e1e2e; font-family: "Segoe UI", "Microsoft YaHei", sans-serif; }
    .shots { display: flex; align-items: flex-start; gap: 20px; flex-wrap: wrap; }
    .shot > h2 { margin: 0 0 10px; color: #e0e0f0; font-size: 13px; font-weight: 600; }
    .shot--panel { width: 360px; }
    .ac-config { padding: 12px; background: #252536; border: 1px solid #ffffff14; border-radius: 8px; }
    /* 侧栏在应用里由父级栅格给宽度，单独渲要自己给一个——220px 就是 AppShell 里
       那个默认值（var Li = 220）。高度压一点，好看出组头粘顶的效果。 */
    .shot--sidebar { width: 220px; }
    .shot--sidebar .linger-ui-sidebar { height: 400px; }
    .shot--sidebar .linger-ui-sidebar__list { max-height: 400px; }
    /* 顶栏那几格每格自己给宽度（.linger-ui-main 上的 inline style），竖着排一列好对比。 */
    .shots--column { flex-direction: column; }
    h1 { margin: 0 0 12px; color: #8888a0; font-size: 12px; font-weight: 600; letter-spacing: .06em; text-transform: uppercase; }
    section { margin-bottom: 28px; }
  </style>
</head>
<body>
  ${show("refund") ? `<section><h1>对话自动退款面板</h1><div class="shots">\n    ${refundShots}\n  </div></section>` : ""}
  ${show("sidebar") ? `<section><h1>侧栏 · 会话按项目分组</h1><div class="shots">\n    ${sidebarShots}\n  </div></section>` : ""}
  ${show("header") ? `<section><h1>聊天区顶栏 · 会话名与短 ID</h1><div class="shots shots--column">\n    ${headerShots}\n  </div></section>` : ""}
</body>
</html>
`;

const out = path.resolve(process.argv[2] || path.join(os.homedir(), "Downloads", "linger-refund-endpoint.png"));
const dir = fs.mkdtempSync(path.join(os.tmpdir(), "linger-preview-"));
const page = path.join(dir, "preview.html");
fs.writeFileSync(page, html, "utf8");

const browser = BROWSERS.find((p) => fs.existsSync(p));
if (!browser) {
  console.error("找不到 Edge 或 Chrome，没法截图。页面留在：" + page);
  process.exit(1);
}

const shot = spawnSync(
  browser,
  [
    "--headless=new",
    "--disable-gpu",
    "--hide-scrollbars",
    "--force-device-scale-factor=2",
    // 未读气泡有一段 300ms 的弹入：不把虚拟时钟拨过去，截图会落在半路（缩着、半透明）。
    "--virtual-time-budget=1500",
    `--window-size=${winW},${winH}`,
    `--screenshot=${out}`,
    `file:///${page.replace(/\\/g, "/")}`,
  ],
  { encoding: "utf8", windowsHide: true, timeout: 90_000 },
);

if (!fs.existsSync(out)) {
  console.error("截图没生成。\n" + (shot.stderr || shot.stdout || "").trim() + "\n页面留在：" + page);
  process.exit(1);
}
fs.rmSync(dir, { recursive: true, force: true });
console.log("预览图：" + out);
