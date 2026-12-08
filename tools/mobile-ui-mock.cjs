// 手机 UI 渲染冒烟用的 mock 后端：serve src-tauri/src/mobile/web/ 的静态资源，
// 并按真实帧形状伪造 /api/*。只在本机验证 UI 用，不进产物。
'use strict';
const http = require('http');
const fs = require('fs');
const path = require('path');

const webRoot = path.join(__dirname, '..', 'src-tauri', 'src', 'mobile', 'web');
const iconPath = path.join(__dirname, '..', 'frontend', 'assets', 'linger-icon.png');
const sharedAssets = new Map();
const mobileServer = fs.readFileSync(path.join(webRoot, '..', 'mod.rs'), 'utf8');
for (const match of mobileServer.matchAll(/"(\/format-assets\/[^"?#]+\.(?:js|css|woff2))"\s*=>[^\n]*?include_bytes!\("([^"]+)"\)/g)) {
  sharedAssets.set(match[1], path.resolve(webRoot, '..', match[2]));
}
// Omitting automation.js leaves the mirror action in the header and produces
// a layout unlike the shipped app.
for (const name of ['artifacts.js', 'artifacts.css', 'mirror-history.js', 'automation.js', 'automation.css']) {
  sharedAssets.set('/' + name, path.join(__dirname, '..', 'frontend', 'assets', 'linger-' + name));
}
const PORT = process.env.LINGER_MOBILE_MOCK_PORT == null ? 8931 : Number(process.env.LINGER_MOBILE_MOCK_PORT);

const now = Date.now();
// Opt-in navigation fixtures; routine mobile fixtures retain their original data.
const navigationFixture = process.env.LINGER_MOBILE_NAVIGATION_FIXTURE === '1'
  ? structuredClone(require('./fixtures/client-waiting-counts.cjs')) : null;
if (navigationFixture) {
  for (const [index, session] of navigationFixture.sessions.entries()) {
    const engine = session.platform || session.extra?.platform || 'grok-bot';
    session.workspace = 'C:/Navigation/z-' + engine;
    session.lastTs = now - 100000 - index;
    session.messageCount = 1;
  }
  for (let i = 0; i < 24; i++) {
    const id = 'nav-filler-' + i;
    navigationFixture.sessions.push({id,title:'Filler '+i,platform:'cursor',workspace:'C:/Navigation/a-first',lastTs:now-200000-i,messageCount:1});
    navigationFixture.statuses[id] = {status:'waitingUser',since:now-200000};
  }
}
const navigationSession = id => {
  const session = navigationFixture?.sessions.find(row => row.id === id);
  return session ? {...session,messages:[{id:'nav-'+id,role:'assistant',body:'Navigation fixture',ts:session.lastTs}]} : null;
};
let replied = false;
// 冒烟用：POST /mock/turn {sessionId} 让某个会话「回来」（进入 waitingUser 并给它一条等待）。
//
// 存 `sessionId → 那一轮的时刻`，而不是只存 id：真实后端的 `since` 是
// `entry.enqueued_at`（`wait/mod.rs:1061`），**一条等待入队时定下、此后不再变**。
// 以前这里每拼一帧就重算一次 `Date.now()`，于是同一轮等待的 `since` 每帧都在跳——
// 与真实后端不符，任何「按轮次记事」的前端逻辑在 mock 上都会表现失常（未读态就栽在这儿：
// 进会话记下了这一轮，下一帧 since 变大又算成新一轮，圆点永远灭不掉）。
const turned = new Map();
// 发送队列（与 Rust 侧 outbox 同形状）；stopped 记被「停止」的会话（不再 replying）。
const outbox = new Map();
// 手机正在改的队列 id（session → id）。队首被按住时不对接。
const outboxHold = new Map();
const stopped = new Set();
// 手机端删掉的会话 id（与 Rust 侧「进回收站」同语义：从列表消失，帧里不再出现）。
const deleted = new Set();
let queuedSeq = 0;
// 锁屏推送账：client → 订阅；测试推送请求；页面上报的可见性（client → hidden）。
const pushSubs = new Map();
const pushTests = [];
// 免打扰位：client → muted。订阅体附带的与 /api/push/mute 单独发的都记这里，冒烟据此断言门同步到了桌面。
const pushMuted = new Map();
const visibility = new Map();
// /mock/offline 设定的「桌面离线到几点」；到点前 /api/* 一律 503。
let offlineUntil = 0;
// Top-bar connection chips (MCP / CDP). Toggle via /mock/connection.
let bridgeConnected = true;
let cdpConnected = true;
let quickRev = 1;
let quickPending = true;
let quickUpdatedAt = 10;
let quickMode = 'ok';
let quickCommands = [{ id: 'c_1', text: '审查这段代码' }];
const quickLog = [];
// 下一次带 includeFrame 的 /api/view 晚这么久才回。用完即清，专门卡住「全量历史还在路上」。
let viewDelayMs = 0;
let busyAuto = {
  enabled: false,
  untilMs: 0,
  minutes: 0,
  note: '',
  skipSessionIds: [],
  draftSessionIds: [],
  sent: { s1: { used: 1, lastAssistantId: 'm1' } },
  pending: [],
  sessions: {},
};
const draftSeqSeen = new Map();
const busyAutoBase = JSON.stringify(busyAuto);
// 「全类型」助手消息用的图：仓库里真实的 PNG（与 /icon.png 同一张），data URL 形式与 Rust 侧
// markdown_body_with_images 落盘的一致——冒烟据此断言手机气泡把 base64 画成 <img> 而不是文字。
const iconBase64 = fs.readFileSync(iconPath).toString('base64');
const messagesS1 = [
  { id: 'm1', role: 'assistant', ts: now - 8 * 60000, body: '# 重构方案\n\n我梳理了 `wait/mod.rs` 的等待链，打算把 **resolve 路径** 收敛到一处：\n\n- 队首摘除与落盘合并\n- 超时统一走 ticker\n\n```rust\npub fn resolve_front(&self, session_id: &str) -> Option<String> {\n    // ...\n}\n```\n\n看下这个方向对不对？' },
  { id: 'm2', role: 'user', ts: now - 7 * 60000, body: '方向可以，注意别动 snapshot 的形状', busyAuto: true },
  // 用户消息不是 markdown（桌面 tl() 同款）：@文件 与 /技能 变 chip，`# ` 与 `**` 原样显示，换行保留。
  { id: 'm2a', role: 'user', ts: now - 6 * 60000, body: '@[src/wait/mod.rs](file:///C:/Projects/shop-api/src/wait/mod.rs) 这个文件按 /code-audit 过一遍\n# 不是标题 **不是粗体**' },
  // 助手消息「全类型」：图片 / h2 h4 / 表格 / 有序+嵌套列表 / 斜体 删除线 / 分割线 / 多行引用 / 裸 URL /
  // 带语言的代码块 / 原生 HTML（应转义）/ javascript: 链接（应无 href）。
  { id: 'm2b', role: 'assistant', ts: now - 5 * 60000, body: [
    '![shot.png](data:image/png;base64,' + iconBase64 + ')',
    '',
    '## 截图与对照表',
    '',
    '| 项 | 之前 | 之后 |',
    '|---|---|---|',
    '| 队首摘除 | 分两处 | 合一 |',
    '| 超时 | 各自计时 | ticker |',
    '',
    '#### 步骤',
    '',
    '1. 先合并落盘',
    '   - 子项 A',
    '   - 子项 B',
    '2. 再切 ticker',
    '',
    '*斜体* 与 ~~删掉的旧方案~~，详见 https://example.com/x 。',
    '',
    '---',
    '',
    '> 第一行引用',
    '> 第二行引用',
    '',
    '```rust',
    'fn tick() {}',
    '```',
    '',
    '<b>raw</b> 不应变粗，[坏链](javascript:alert(1)) 不应可点。',
  ].join('\n') },
  { id: 'm3', role: 'assistant', ts: now - 60000, body: '收到。我改完了三处调用点，`cargo test` 全绿。\n\n接下来要不要把 [计划文档](https://example.com/plan) 里的第 4 步也一起做掉？' },
];
// 初始条数。`/mock/reset` 靠它把「回复」时追加的用户消息截掉，恢复成刚启动的样子。
const messagesS1BaseLength = messagesS1.length;
const messagesS3 = [
  { id: 'y1', role: 'assistant', ts: now - 30000, body: '分组函数写完了，等你看一眼排序规则', followups: ['检查排序交互'] },
];
const messagesS3BaseLength = messagesS3.length;
// 手机「新建会话」预建出来的会话（与 Rust 侧 seed_composed_session 同形状），追加在列表末尾。
const composed = [];
const composerModes = new Map();
const sessionModels = new Map();
// 冒烟用：POST /mock/bulk 一次塞一批会话，让列表长过一屏（验「展开最后一组时滚进视野」）。
const bulk = [];
const PINNED_ID = '0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0';
// 三个项目 + 一条没盖章的：对应「多个 Cursor 窗口各开一个项目」的真实形态。
// s1（等待中）与 s2 同属 shop-api；s3 属 linger（最近有活动但没等待）；s4 没盖章 → 未归类。
const sessionsMeta = () => composed.map((c) => ({
  id: c.id, title: c.title, pinned: false, workspace: c.workspace, messageCount: 1,
  lastRole: 'user', lastTs: c.ts, lastPreview: c.text.slice(0, 120),
})).concat([
  {
    id: 's1', title: '重构订单模块', pinned: true, workspace: 'C:/Projects/shop-api', gitBranch: 'main',
    messageCount: messagesS1.length,
    lastRole: messagesS1[messagesS1.length - 1].role,
    lastTs: messagesS1[messagesS1.length - 1].ts,
    lastPreview: messagesS1[messagesS1.length - 1].body.split('\n').find(Boolean).slice(0, 120),
    lastMessage: {
      id: messagesS1[messagesS1.length - 1].id,
      role: messagesS1[messagesS1.length - 1].role,
      ts: messagesS1[messagesS1.length - 1].ts,
      body: '收到。我改完了三处调用点，cargo test 全绿。',
    },
  },
  {
    id: 's2', title: 'mcp-4132-2', pinned: false, workspace: 'c:\\Projects\\shop-api\\', gitBranch: 'main', messageCount: 1,
    lastRole: 'assistant', lastTs: now - 26 * 3600000, lastPreview: '批量任务已经全部停靠，等待复核',
  },
  {
    id: 's3', title: '手机端分组', pinned: false, workspace: 'C:/lcc/workspace/empty/linger', messageCount: 1,
    lastRole: 'assistant', lastTs: now - 30000, lastPreview: '分组函数写完了，等你看一眼排序规则',
    lastMessage: {
      id: 'y1', role: 'assistant', ts: now - 30000,
      body: '分组函数写完了，等你看一眼排序规则', followups: ['检查排序交互'],
    },
  },
  {
    id: 's4', title: 'mcp-28752-1', pinned: false, workspace: null, messageCount: 1,
    lastRole: 'assistant', lastTs: now - 3 * 24 * 3600000, lastPreview: '老会话，没盖过工作区章',
  },
]).concat(bulk, navigationFixture?.sessions || []).filter((s) => !deleted.has(s.id));

const waitSnapshot = (view) => {
  let front = !replied && view === 's1' ? {
    requestId: 'r1', sessionId: 's1', composerId: 'cmp-1',
    message: messagesS1[messagesS1.length - 1].body,
    followups: ['继续做第 4 步', '先跑一遍回归', '把改动列给我看'],
    enqueuedAt: now - 60000, deadlineMs: 600000, progressTotalMs: 0,
    expiresAt: Date.now() + 9 * 60000, renewCount: 1, images: [], index: 0,
  } : null;
  if (!front && view && turned.has(view)) {
    front = {
      requestId: 'r-' + view, sessionId: view, composerId: 'cmp-' + view.slice(1),
      message: '回来了', followups: ['好'], enqueuedAt: Date.now(), deadlineMs: 0,
      progressTotalMs: 0, expiresAt: null, renewCount: 0, images: [], index: 0,
    };
  }
  // s3 一直在「回复中」：replying 条目带 composerId（真实 snapshot 同款），手机端靠它在回复中订镜像。
  const statuses = {};
  if (navigationFixture) Object.assign(statuses, navigationFixture.statuses);
  if (!stopped.has('s3')) statuses.s3 = { status: 'replying', label: '回复中', since: now - 3 * 60000, composerId: 'cmp-3' };
  for (const c of composed) {
    if (c.draft) continue;
    statuses[c.id] = { status: 'replying', label: '回复中', since: c.ts, composerId: c.pinnedNoComposer ? null : c.id };
  }
  if (!replied) statuses.s1 = { status: 'waitingUser', label: 'Waiting for user', since: now - 60000 };
  const counts = replied ? {} : { s1: 1 };
  for (const [id, since] of turned) {
    statuses[id] = { status: 'waitingUser', label: '等待回复', since };
    counts[id] = 1;
  }
  // 列表帧也带每条会话的队首摘要（不带回复正文）。手机点进来、全量历史还在路上时靠它画等待条。
  const listed = (id, requestId, followups, pendingCount) => ({
    requestId, sessionId: id, followups,
    expiresAt: Date.now() + 9 * 60000, parked: false, index: 0, pendingCount,
  });
  const sessionFronts = {};
  if (!replied) {
    sessionFronts.s1 = listed('s1', 'r1', ['继续做第 4 步', '先跑一遍回归', '把改动列给我看'], 1);
  }
  for (const id of turned.keys()) {
    sessionFronts[id] = listed(id, 'r-' + id, ['好'], 1);
  }
  return {
    queueLength: Object.keys(counts).length,
    activeSessionId: view,
    front,
    sessionMeta: view ? { sessionId: view, createdAt: now - 30 * 60000, renewCount: 1, autoRenew: true } : null,
    pendingWaits: front ? [front] : [],
    sessionQueueCounts: counts,
    sessionRuntimeStatuses: statuses,
    cursorComposerStatuses: { s1: { composerId: 'cmp-1', found: true, status: 'waitingUser' } },
    sessionFronts,
  };
};

const normalizeMode = (raw) => {
  const mode = String(raw || '').trim();
  return mode === 'chat' || mode === 'plan' || mode === 'agent' ? mode : 'agent';
};

const composerLive = (view) => {
  const live = {};
  const ids = new Set(sessionsMeta().map((s) => s.id));
  if (view) ids.add(view);
  for (const id of ids) {
    const saved = composerModes.get(id);
    live[id] = {
      unifiedMode: saved ? normalizeMode(saved.unifiedMode) : 'agent',
      generating: saved ? !!saved.generating : (id === 's3' && !stopped.has('s3')),
    };
  }
  return live;
};

const composedSession = (view) => {
  const c = composed.find((x) => x.id === view);
  return c ? { id: c.id, title: c.title, pinned: false, workspace: c.workspace, messages: [{ id: c.id + '-m1', role: 'user', ts: c.ts, body: c.text }] } : null;
};

let workflowRuns;
let sessionClients;
const frame = (view) => ({
  ...(workflowRuns && { sessionWorkflowRuns: workflowRuns }),
  ...(sessionClients && { sessionClients }),
  sessions: sessionsMeta(),
  viewSessionId: view || null,
  activeSession: composedSession(view) || navigationSession(view) || (view === 's1'
    ? { id: 's1', title: '重构订单模块', pinned: true, workspace: 'C:/Projects/shop-api', gitBranch: 'main', messages: messagesS1 }
    : view === 's2'
      ? { id: 's2', title: 'mcp-4132-2', pinned: false, workspace: 'c:\\Projects\\shop-api\\', gitBranch: 'main', messages: [{ id: 'x1', role: 'assistant', ts: now - 26 * 3600000, body: '批量任务已经全部停靠，等待复核' }] }
      : view === 's3'
        ? { id: 's3', title: '手机端分组', pinned: false, workspace: 'C:/lcc/workspace/empty/linger', messages: messagesS3 }
        : view === 's4'
          ? { id: 's4', title: 'mcp-28752-1', pinned: false, workspace: null, messages: [{ id: 'z1', role: 'assistant', ts: now - 3 * 24 * 3600000, body: '老会话，没盖过工作区章' }] }
          : null),
  waitSnapshot: waitSnapshot(view),
  composerLive: composerLive(view),
  busyAuto,
  bridgeConnected,
  cdpConnected,
  ts: Date.now(),
  // 与 Rust 侧 attach_outbox 同形状：正在看的会话给全文，其余只给条数。
  outbox: view && outbox.has(view) ? outbox.get(view) : [],
  outboxCounts: Object.fromEntries([...outbox].filter(([, q]) => q.length).map(([k, q]) => [k, q.length])),
  quickCommandsRev: quickRev,
});

const mirrorSnapshot = (composerId) => ({
  composerId: composerId || 'cmp-1',
  order: ['b1', 'b2', 'b3'],
  steps: [
    { bubbleId: 'b1', kind: 'think', label: '思考', detail: '先看看现有实现，wait 队列的 resolve 只摘队首，需要确认多条等待并存时的行为。', status: null, durationMs: 12400, createdAt: new Date(now - 5 * 60000).toISOString() },
    { bubbleId: 'b2', kind: 'tool', label: 'read_file_v2', detail: 'src-tauri/src/wait/mod.rs', status: 'completed', durationMs: null, createdAt: new Date(now - 4 * 60000).toISOString() },
    { bubbleId: 'b3', kind: 'tool', label: 'run_terminal_command_v2', detail: 'cargo test（跑着）', status: 'loading', durationMs: null, createdAt: new Date(now - 60000).toISOString() },
  ],
  totalSteps: 3, totalBubbles: 5,
  unknown: [], drift: null, error: null,
});

const clients = new Map();
const pushAll = () => {
  for (const [id, entry] of clients) {
    entry.res.write('event: state\ndata: ' + JSON.stringify(frame(entry.view)) + '\n\n');
  }
};

const mime = (f) => f.endsWith('.html') ? 'text/html; charset=utf-8'
  : f.endsWith('.css') ? 'text/css; charset=utf-8'
  : f.endsWith('.js') ? 'text/javascript; charset=utf-8'
  : f.endsWith('.woff2') ? 'font/woff2'
  : f.endsWith('.webmanifest') ? 'application/manifest+json'
  : f.endsWith('.png') ? 'image/png' : 'application/octet-stream';

http.createServer((req, res) => {
  const u = new URL(req.url, 'http://x');
  const p = u.pathname;
  const body = (cb) => { let b = ''; req.on('data', (c) => { b += c; }); req.on('end', () => cb(b ? JSON.parse(b) : {})); };
  if (p === '/mock/session-clients' && req.method === 'POST') {
    body(clients => { sessionClients = clients; pushAll(); res.end('{"ok":true}'); });
    return;
  }
  if (p === '/mock/workflow-runs') {
    body(runs => { workflowRuns = runs; pushAll(); res.end('{"ok":true}'); });
    return;
  }

  // 模拟中继判「桌面离线」：ms 内所有 /api/* 回 503，并把挂着的 SSE 全关掉（与 linger-relay.mjs 同行为）。
  // 冒烟据此验证页面在 EventSource 被 503 打成 CLOSED 后能自己连回来。
  if (p === '/mock/offline') {
    body((b) => {
      offlineUntil = Date.now() + (Number(b.ms) || 3000);
      for (const [id, entry] of clients) { entry.res.end(); clients.delete(id); }
      res.end('{"ok":true}');
    });
    return;
  }
  if (p.startsWith('/api/') && Date.now() < offlineUntil) {
    res.statusCode = 503; res.setHeader('content-type', 'application/json'); res.end('{"ok":false,"error":"desktop offline"}'); return;
  }
  if (p === '/api/connection') { res.setHeader('content-type', 'application/json'); res.end(JSON.stringify({ok:true,workspaceId:'mock-workspace',userId:'mock-user',generation:1,capabilities:['workspace-guard-v1']})); return; }
  if (p === '/api/state') { res.setHeader('content-type', 'application/json'); res.end(JSON.stringify(frame(u.searchParams.get('view')))); return; }
  if (p === '/api/events') {
    res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' });
    const id = u.searchParams.get('client') || 'anon';
    const view = u.searchParams.get('view') || null;
    clients.set(id, { res, view });
    res.write('event: state\ndata: ' + JSON.stringify(frame(view)) + '\n\n');
    req.on('close', () => clients.delete(id));
    return;
  }
  if (p === '/api/view') {
    body((b) => {
      const id = u.searchParams.get('client') || 'anon';
      // 页面可见性（与 Rust 侧同语义：带了 hidden 才改）。
      if (typeof b.hidden === 'boolean') visibility.set(id, b.hidden);
      const view = b.sessionId || null;
      const entry = clients.get(id);
      if (entry) entry.view = view;
      res.setHeader('content-type', 'application/json');
      if (b.includeFrame) {
        // 与桌面新契约一致：HTTP 带回帧，不再经 SSE 推同一份。
        // 离线会话故意晚 700ms，方便看 loading（s1 等待 / s3 回复中立刻回）。
        // /mock/view-delay 把下一次再按住，用来断言「历史还在路上时已经是等待回复」。
        const payload = JSON.stringify({ ok: true, frame: frame(view) });
        const hold = viewDelayMs;
        viewDelayMs = 0;
        const delay = hold || (view && view !== 's1' && view !== 's3' ? 700 : 0);
        if (delay) setTimeout(() => res.end(payload), delay);
        else res.end(payload);
        return;
      }
      if (entry) entry.res.write('event: state\ndata: ' + JSON.stringify(frame(entry.view)) + '\n\n');
      res.end('{"ok":true}');
    });
    return;
  }
  // 锁屏推送：公钥用 RFC 8291 的应用服务器公钥（合法 P-256 点，浏览器 subscribe 才肯收）；
  // 订阅与测试请求只记账供冒烟断言，不真推。
  if (p === '/api/push/key') {
    res.setHeader('content-type', 'application/json');
    res.end(JSON.stringify({ ok: true, publicKey: 'BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8' }));
    return;
  }
  if (p === '/api/push/subscribe') {
    body((b) => {
      const client = u.searchParams.get('client') || 'anon';
      if (!b.endpoint || !b.keys) { res.statusCode = 400; res.end('{"ok":false,"error":"missing endpoint"}'); return; }
      pushSubs.set(client, { endpoint: b.endpoint, keys: b.keys });
      if (typeof b.muted === 'boolean') pushMuted.set(client, b.muted);
      res.end(JSON.stringify({ ok: true, count: pushSubs.size }));
    });
    return;
  }
  if (p === '/api/push/mute') {
    body((b) => {
      const client = u.searchParams.get('client') || 'anon';
      if (typeof b.muted !== 'boolean') { res.statusCode = 400; res.end('{"ok":false,"error":"missing muted"}'); return; }
      pushMuted.set(client, b.muted);
      res.end(JSON.stringify({ ok: true, muted: b.muted, changed: pushSubs.has(client) ? 1 : 0 }));
    });
    return;
  }
  if (p === '/api/push/unsubscribe') {
    body((b) => {
      let removed = false;
      for (const [client, sub] of pushSubs) if (sub.endpoint === b.endpoint) { pushSubs.delete(client); removed = true; }
      res.end(JSON.stringify({ ok: true, removed }));
    });
    return;
  }
  if (p === '/api/push/test') {
    body(() => {
      const client = u.searchParams.get('client') || 'anon';
      if (!pushSubs.has(client)) { res.statusCode = 404; res.end('{"ok":false,"error":"这台手机还没有订阅"}'); return; }
      pushTests.push(client);
      res.end(JSON.stringify({ ok: true, scheduled: true, delayMs: 5000 }));
    });
    return;
  }
  if (p === '/mock/push') {
    res.setHeader('content-type', 'application/json');
    res.end(JSON.stringify({ subscriptions: [...pushSubs.keys()], tests: pushTests, muted: Object.fromEntries(pushMuted), visibility: Object.fromEntries(visibility) }));
    return;
  }
  if (p === '/api/busy-auto') {
    body((b) => {
      if (Array.isArray(b.draftSessionIds)) {
        busyAuto.draftSessionIds = b.draftSessionIds.filter(Boolean);
      }
      const id = b.sessionId;
      const touches = typeof b.enabled === 'boolean'
        || typeof b.note === 'string'
        || typeof b.minutes === 'number'
        || b.untilManual === true
        || b.delaySeconds != null
        || b.delayMs != null
        || b.maxCount != null;
      if (id && touches && !b.skipRequestId) {
        if (!busyAuto.sessions) busyAuto.sessions = {};
        const prev = busyAuto.sessions[id] || { enabled: false, untilMs: 0, minutes: 0, note: '', delayMs: 2000 };
        const was = prev.enabled === true;
        if (typeof b.enabled === 'boolean') {
          if (b.enabled && !was) {
            if (busyAuto.sent) delete busyAuto.sent[id];
            busyAuto.pending = (busyAuto.pending || []).filter((item) => item.sessionId !== id);
          }
          if (!b.enabled) {
            busyAuto.pending = (busyAuto.pending || []).filter((item) => item.sessionId !== id);
            prev.minutes = 0;
            prev.untilMs = 0;
          }
          prev.enabled = b.enabled;
        }
        if (typeof b.minutes === 'number' && prev.enabled) {
          prev.minutes = b.minutes <= 0 ? 0 : b.minutes;
          prev.untilMs = b.minutes <= 0 ? 0 : Date.now() + b.minutes * 60000;
        }
        if (b.untilManual === true && prev.enabled) {
          prev.untilMs = 0;
          prev.minutes = 0;
        }
        if (typeof b.note === 'string') prev.note = b.note.trim().slice(0, 80);
        if (b.delaySeconds != null || b.delayMs != null) {
          let ms = b.delaySeconds != null ? Math.floor(Number(b.delaySeconds)) * 1000 : Number(b.delayMs);
          if (!Number.isFinite(ms) || ms < 0) ms = 0;
          if (ms > 60000) ms = 60000;
          prev.delayMs = ms;
        }
        if (b.maxCount != null) {
          let n = Math.floor(Number(b.maxCount));
          if (!Number.isFinite(n) || n < 0) n = 0;
          if (n > 99) n = 99;
          prev.maxCount = n;
        }
        busyAuto.sessions[id] = prev;
      }
      if (b.draftSessionId) {
        const seq = Number(b.draftSeq) || 0;
        const seen = draftSeqSeen.get(b.draftSessionId) || 0;
        if (!(seq > 0 && seq < seen)) {
          if (seq > seen) draftSeqSeen.set(b.draftSessionId, seq);
          const ids = busyAuto.draftSessionIds.filter((id) => id !== b.draftSessionId);
          if (b.draft) ids.push(b.draftSessionId);
          busyAuto.draftSessionIds = ids;
        }
      }
      pushAll();
      res.setHeader('content-type', 'application/json');
      res.end(JSON.stringify({ ok: true, busyAuto }));
    });
    return;
  }
  if (p === '/api/reply') {
    body((b) => {
      const hasWait = (b.sessionId === 's1' && !replied) || turned.has(b.sessionId);
      if (!hasWait) {
        // 没有等待 → 排队（与 Rust 侧同语义）。
        const q = outbox.get(b.sessionId) || [];
        queuedSeq += 1;
        q.push({ id: 'q' + queuedSeq, text: b.text, ts: Date.now() });
        outbox.set(b.sessionId, q);
        pushAll();
        res.end(JSON.stringify({ ok: true, queued: true, id: 'q' + queuedSeq, position: q.length }));
        return;
      }
      if (b.sessionId === 's1') {
        replied = true;
        messagesS1.push({ id: 'm' + Date.now(), role: 'user', ts: Date.now(), body: b.text });
      } else {
        turned.delete(b.sessionId);
      }
      pushAll();
      res.end('{"ok":true}');
    });
    return;
  }
  const sessionHasWait = (sessionId) => (sessionId === 's1' && !replied) || turned.has(sessionId);
  const deliverOutboxHead = (sessionId) => {
    const q = outbox.get(sessionId) || [];
    if (!q.length) return false;
    if (outboxHold.get(sessionId) === q[0].id) return false;
    if (!sessionHasWait(sessionId)) return false;
    const item = q.shift();
    if (q.length) outbox.set(sessionId, q);
    else outbox.delete(sessionId);
    if (sessionId === 's1') {
      replied = true;
      messagesS1.push({ id: 'm' + Date.now(), role: 'user', ts: Date.now(), body: item.text });
    } else if (sessionId === 's3') {
      messagesS3.push({ id: 'm' + Date.now(), role: 'user', ts: Date.now(), body: item.text });
    }
    turned.delete(sessionId);
    return true;
  };
  if (p === '/api/outbox/remove') {
    body((b) => {
      const q = outbox.get(b.sessionId) || [];
      const before = q.length;
      const next = q.filter((x) => x.id !== b.id);
      if (next.length) outbox.set(b.sessionId, next);
      else outbox.delete(b.sessionId);
      if (outboxHold.get(b.sessionId) === b.id) outboxHold.delete(b.sessionId);
      pushAll();
      res.end(JSON.stringify({ ok: true, removed: (outbox.get(b.sessionId) || []).length !== before }));
    });
    return;
  }
  if (p === '/api/outbox/hold') {
    body((b) => {
      const q = outbox.get(b.sessionId) || [];
      const holding = q.some((x) => x.id === b.id);
      if (holding) outboxHold.set(b.sessionId, b.id);
      res.end(JSON.stringify({ ok: true, holding }));
    });
    return;
  }
  if (p === '/api/outbox/release') {
    body((b) => {
      if (outboxHold.get(b.sessionId) === b.id) outboxHold.delete(b.sessionId);
      res.end(JSON.stringify({ ok: true }));
    });
    return;
  }
  if (p === '/api/outbox/update') {
    body((b) => {
      const text = String(b.text || '').trim();
      if (!text) { res.statusCode = 400; res.end(JSON.stringify({ ok: false, error: '不能改成空的' })); return; }
      const q = outbox.get(b.sessionId) || [];
      const item = q.find((x) => x.id === b.id);
      if (!item) { res.end(JSON.stringify({ ok: true, updated: false, delivered: false })); return; }
      item.text = text;
      if (outboxHold.get(b.sessionId) === b.id) outboxHold.delete(b.sessionId);
      const delivered = b.flush === true && deliverOutboxHead(b.sessionId);
      pushAll();
      res.end(JSON.stringify({ ok: true, updated: true, delivered }));
    });
    return;
  }
  if (p === '/api/outbox/flush') {
    body((b) => {
      const delivered = deliverOutboxHead(b.sessionId);
      pushAll();
      res.end(JSON.stringify({ ok: true, delivered }));
    });
    return;
  }
  if (p === '/api/stop') {
    body((b) => {
      let ids = [];
      if (Array.isArray(b.sessionIds)) {
        if (b.sessionIds.length) {
          ids = [...new Set(b.sessionIds.map((s) => String(s).trim()).filter(Boolean))];
        } else {
          const statuses = waitSnapshot(null).sessionRuntimeStatuses || {};
          ids = Object.keys(statuses).filter((id) => {
            const st = statuses[id] && statuses[id].status;
            return st === 'waitingUser' || st === 'replying';
          });
        }
      } else if (b.sessionId) {
        ids = [String(b.sessionId)];
      }
      for (const id of ids) stopped.add(id);
      pushAll();
      res.setHeader('content-type', 'application/json');
      res.end(JSON.stringify({
        ok: true,
        stopped: ids.map((sessionId) => ({ sessionId, result: { ok: true, clientId: 'win-mock' } })),
        failed: [],
      }));
    });
    return;
  }
  // 删除（单删 / 批量同一个口，与 Rust 侧同形状）：存在的进 deleted，不存在的算 missing。
  if (p === '/api/sessions/delete') {
    body((b) => {
      const ids = Array.isArray(b.sessionIds) ? [...new Set(b.sessionIds.map((s) => String(s).trim()).filter(Boolean))] : [];
      if (!ids.length) { res.statusCode = 400; res.end('{"ok":false,"error":"missing sessionIds"}'); return; }
      const known = new Set(sessionsMeta().map((s) => s.id));
      const deletedIds = ids.filter((id) => known.has(id));
      for (const id of deletedIds) { deleted.add(id); outbox.delete(id); outboxHold.delete(id); }
      pushAll();
      res.setHeader('content-type', 'application/json');
      res.end(JSON.stringify({ ok: true, deleted: deletedIds.length, missing: ids.length - deletedIds.length, deletedIds }));
    });
    return;
  }
  if (p === '/mock/deleted') { res.setHeader('content-type', 'application/json'); res.end(JSON.stringify([...deleted])); return; }
  // 新建会话：一个 Cursor Agents（glass）窗口展开成两个项目目标（shop-api 是当前项目、linger 没加载过），
  // 形状照真实 `client_summaries`：clientId 是 `<窗口>::<项目>`；模型清单两条，建完预建一条「回复中」的会话。
  if (p === '/api/clients') {
    res.setHeader('content-type', 'application/json');
    res.end(JSON.stringify({ clients: [
      // repoName 与文件夹同名时副标题不重复；不同名（goofish- vs 文件夹名）时带上，好和 Cursor 侧栏对得上。
      { clientId: 'win-agents::ws-shop', windowClientId: 'win-agents', workspaceId: 'ws-shop', title: 'shop-api', windowTitle: 'Cursor Agents', repoName: 'acme/shop-api',
        workspacePaths: ['C:/Projects/shop-api'], focused: true, active: true, materialized: true, lastUsedAt: 200, composerCount: 3, lingerManaged: false },
      { clientId: 'win-agents::ws-linger', windowClientId: 'win-agents', workspaceId: 'ws-linger', title: 'linger', windowTitle: 'Cursor Agents', repoName: 'movebrickschi/goofish-linger',
        workspacePaths: ['C:/lcc/workspace/empty/linger'], focused: false, active: false, materialized: false, lastUsedAt: 100, composerCount: 3, lingerManaged: true },
    ] }));
    return;
  }
  if (p === '/api/models') {
    // 形状照真实补丁 listModels：params 是旋钮定义、variants 是合法组合表（effort=max 时 fast 必为 false）。
    // last = 该窗口上一个对话的配置（真实来源是 composer.getStatus 的 modelConfig）。
    const bool = (id, name) => ({ id, name, tooltip: '', kind: 'boolean', values: [{ value: 'true', label: 'On' }, { value: 'false', label: 'Off' }] });
    const combo = (values, flags) => Object.assign({ values: Object.entries(values).map(([id, value]) => ({ id, value })), isMax: false, isDefaultMax: false, isDefaultNonMax: false }, flags || {});
    const gpt5 = {
      name: 'gpt-5', label: 'GPT-5', supportsMaxMode: true,
      params: [
        { id: 'effort', name: 'Effort', tooltip: '推理强度', kind: 'enum', values: [{ value: 'low', label: 'Low' }, { value: 'high', label: 'High' }, { value: 'max', label: 'Max' }] },
        bool('fast', 'Fast'),
        { id: 'context', name: 'Context', tooltip: '上下文窗口', kind: 'enum', values: [{ value: '200k', label: '200K' }, { value: '1m', label: '1M' }] },
      ],
      variants: [
        combo({ effort: 'low', fast: 'false', context: '200k' }, { isDefaultNonMax: true }),
        combo({ effort: 'high', fast: 'false', context: '200k' }),
        combo({ effort: 'high', fast: 'true', context: '200k' }),
        combo({ effort: 'max', fast: 'false', context: '200k' }),
        combo({ effort: 'high', fast: 'false', context: '1m' }, { isMax: true, isDefaultMax: true }),
        combo({ effort: 'max', fast: 'false', context: '1m' }, { isMax: true }),
      ],
    };
    const claude = {
      name: 'claude-4-sonnet', label: 'Claude 4 Sonnet', supportsMaxMode: false,
      params: [bool('thinking', 'Thinking')],
      variants: [combo({ thinking: 'true' }, { isDefaultNonMax: true }), combo({ thinking: 'false' })],
    };
    res.setHeader('content-type', 'application/json');
    res.end(JSON.stringify({
      clientId: u.searchParams.get('client') || '', reason: '', models: [gpt5, claude],
      last: { composerId: 'cmp-prev', modelName: 'gpt-5', maxMode: true, params: [{ id: 'effort', value: 'high' }, { id: 'fast', value: 'false' }, { id: 'context', value: '1m' }] },
    }));
    return;
  }
  if (p === '/api/cursor/group-session') {
    body((b) => {
      const workspace = String(b.workspace || '').trim();
      if (!workspace) {
        res.statusCode = 400;
        res.end('{"ok":false,"error":"缺少工作区路径"}');
        return;
      }
      const parts = workspace.replace(/\\/g, '/').split('/').filter(Boolean);
      const title = parts[parts.length - 1] || '新会话';
      const id = 'grp-new-' + (composed.length + 1);
      composed.push({
        id, clientId: String(b.clientId || ''), title, text: '', workspace, ts: Date.now(), draft: true,
        model: '', maxMode: false, modelParams: [], mode: 'agent',
      });
      pushAll();
      res.end(JSON.stringify({ ok: true, sessionId: id, composerId: id }));
    });
    return;
  }
  if (p === '/api/compose') {
    body((b) => {
      if (!b.text || !b.text.trim()) { res.statusCode = 400; res.end('{"ok":false,"error":"missing text"}'); return; }
      const client = b.clientId === 'win-agents::ws-linger' ? 'C:/lcc/workspace/empty/linger' : 'C:/Projects/shop-api';
      const id = 'cmp-new-' + (composed.length + 1);
      const first = b.text.split('\n').find((l) => l.trim()) || '新会话';
      composed.push({ id, clientId: b.clientId || '', title: first.trim().slice(0, 40), text: b.text.trim(), workspace: client, ts: Date.now(), model: b.model || '', maxMode: !!b.maxMode, modelParams: Array.isArray(b.modelParams) ? b.modelParams : [], mode: normalizeMode(b.mode) });
      pushAll();
      res.end(JSON.stringify({ ok: true, composerId: id, sessionId: id, clientId: b.clientId }));
    });
    return;
  }
  if (p === '/api/session-model' && req.method === 'GET') {
    const id = u.searchParams.get('sessionId') || '';
    if (!id) { res.statusCode = 400; res.end('{"ok":false,"error":"missing sessionId"}'); return; }
    const saved = sessionModels.get(id) || {
      model: 'gpt-5', modelLabel: 'GPT-5', effort: 'high', effortLabel: 'High', maxMode: true,
      params: [{ id: 'effort', value: 'high' }],
    };
    res.setHeader('content-type', 'application/json');
    res.end(JSON.stringify({
      ok: true, engine: 'cursor', sessionId: id,
      model: saved.model, modelLabel: saved.modelLabel, effort: saved.effort, effortLabel: saved.effortLabel,
      maxMode: !!saved.maxMode, params: saved.params,
      models: [{
        name: 'gpt-5', label: 'GPT-5', supportsMaxMode: true,
        params: [{ id: 'effort', name: 'Effort', values: [{ value: 'low', label: 'Low' }, { value: 'high', label: 'High' }] }],
      }],
      note: '',
    }));
    return;
  }
  if (p === '/api/session-model') {
    body((b) => {
      if (!b.sessionId) { res.statusCode = 400; res.end('{"ok":false,"error":"missing sessionId"}'); return; }
      const model = b.model || 'gpt-5';
      const effort = b.effort || 'high';
      const saved = {
        model, modelLabel: model === 'gpt-5' ? 'GPT-5' : model,
        effort, effortLabel: effort,
        maxMode: !!b.maxMode,
        params: Array.isArray(b.modelParams) ? b.modelParams : [],
      };
      sessionModels.set(b.sessionId, saved);
      res.setHeader('content-type', 'application/json');
      res.end(JSON.stringify({
        ok: true, engine: 'cursor', sessionId: b.sessionId,
        model: saved.model, modelLabel: saved.modelLabel, effort: saved.effort, effortLabel: saved.effortLabel,
        maxMode: saved.maxMode, params: saved.params, models: [], note: '',
      }));
    });
    return;
  }
  if (p === '/api/mode') {
    body((b) => {
      if (!b.sessionId || !String(b.mode || '').trim()) {
        res.statusCode = 400;
        res.end('{"ok":false,"error":"missing sessionId or mode"}');
        return;
      }
      const unifiedMode = normalizeMode(b.mode);
      composerModes.set(b.sessionId, { unifiedMode, generating: false });
      pushAll();
      res.end(JSON.stringify({ ok: true, unifiedMode }));
    });
    return;
  }
  if (p === '/mock/composed') { res.setHeader('content-type', 'application/json'); res.end(JSON.stringify(composed)); return; }
  // 钉号会话：id 是 UUID（= composerId），但状态表里 composerId 为 null——手机端要靶 id 本身兜底订镜像。
  if (p === '/mock/pinned') {
    body(() => {
      if (!composed.some((c) => c.id === PINNED_ID)) {
        composed.push({ id: PINNED_ID, title: '钉号会话', text: '钉着 sessionId 的等待', workspace: 'C:/lcc/workspace/empty/linger', ts: Date.now(), model: '', maxMode: false, pinnedNoComposer: true });
      }
      pushAll();
      res.end('{"ok":true}');
    });
    return;
  }
  // 冒烟用：服务端主动掐断所有 SSE，页面应显示重连胶囊并自动重连。
  if (p === '/mock/drop') {
    body(() => {
      for (const [id, entry] of clients) { entry.res.end(); clients.delete(id); }
      res.end('{"ok":true}');
    });
    return;
  }
  if (p === '/mock/turn') {
    // 这一轮的时刻在这儿定下，此后不再变（与真实后端的 enqueued_at 同语义，见 turned 声明）。
    body((b) => { turned.set(b.sessionId, Date.now()); pushAll(); res.end('{"ok":true}'); });
    return;
  }
  // 一批会话：14 条 alpha（lastTs 取当前时刻，没有等待时排最前、比一屏高）+ 3 条没盖章的（进「未归类」，恒最后）。
  if (p === '/mock/bulk') {
    body((options) => {
      const t = Date.now();
      bulk.length = 0;
      for (let i = 0; i < 14; i += 1) {
        bulk.push({
          id: 'bulk-a' + i, title: 'alpha 任务 ' + (i + 1), pinned: false, workspace: 'C:/Projects/alpha', messageCount: 1,
          lastRole: 'assistant', lastTs: t - i, lastPreview: '批量会话，只为把列表撑长',
        });
      }
      for (let i = 0; i < 3; i += 1) {
        bulk.push({
          id: 'bulk-u' + i, title: '尾组 ' + (i + 1), pinned: false, workspace: options.tailWorkspace || null, messageCount: 1,
          lastRole: 'assistant', lastTs: t - 10 * 86400000 - i, lastPreview: '没盖章的老会话',
        });
      }
      pushAll();
      res.end('{"ok":true}');
    });
    return;
  }
  /**
   * 把这个 mock 恢复成刚启动的样子。冒烟**每次开跑先调它**。
   *
   * 为什么需要：这个 mock 是有状态的（`replied` / `turned` / `outbox` / `deleted` / `composed` …），
   * 而冒烟第一阶段就会「回复 s1」，把 `replied` 置真、s1 的等待随之消失。于是在**同一个 mock 实例上
   * 跑第二遍**时，`.followup` 芯片（只在有等待时才渲染）压根不出现，脚本挂在那一步——
   * 表现成一条与被测代码毫无关系的红。
   *
   * 以前靠脚本头部那句「每次冒烟前重启它」的口头约定兜着，而口头约定是会被忘的：
   * 忘了就得到一条看起来像 bug 的红，然后花时间去查一个不存在的问题。这个接口把约定变成代码。
   */
  if (p === '/mock/connection') {
    body((b) => {
      if (typeof b.bridgeConnected === 'boolean') bridgeConnected = b.bridgeConnected;
      if (typeof b.cdpConnected === 'boolean') cdpConnected = b.cdpConnected;
      pushAll();
      res.setHeader('content-type', 'application/json');
      res.end(JSON.stringify({ ok: true, bridgeConnected, cdpConnected }));
    });
    return;
  }
  if (p === '/mock/view-delay') {
    body((b) => {
      viewDelayMs = Math.max(0, Number(b.ms) || 0);
      res.setHeader('content-type', 'application/json');
      res.end(JSON.stringify({ ok: true, ms: viewDelayMs }));
    });
    return;
  }
  if (p === '/mock/reset') {
    body(() => {
      replied = false;
      offlineUntil = 0;
      viewDelayMs = 0;
      bridgeConnected = true;
      cdpConnected = true;
      queuedSeq = 0;
      turned.clear();
      outbox.clear();
      outboxHold.clear();
      stopped.clear();
      deleted.clear();
      composed.length = 0;
      composerModes.clear();
      sessionModels.clear();
      bulk.length = 0;
      pushSubs.clear();
      pushTests.length = 0;
      pushMuted.clear();
      visibility.clear();
      // s1 那串消息在「回复」时被追加过用户消息，截断回初始的那几条。
      messagesS1.length = messagesS1BaseLength;
      busyAuto = JSON.parse(busyAutoBase);
      draftSeqSeen.clear();
      messagesS3.length = messagesS3BaseLength;
      quickRev = 1;
      quickPending = true;
      quickUpdatedAt = 10;
      quickMode = 'ok';
      quickCommands = [{ id: 'c_1', text: '审查这段代码' }];
      quickLog.length = 0;
      pushAll();
      res.end('{"ok":true}');
    });
    return;
  }
  if (p === '/mock/quick') {
    if (req.method === 'GET') {
      res.setHeader('content-type', 'application/json');
      res.end(JSON.stringify({
        log: quickLog,
        pending: quickPending,
        updatedAt: quickUpdatedAt,
        commands: quickCommands,
        rev: quickRev,
        mode: quickMode,
      }));
      return;
    }
    body((b) => {
      if (typeof b.pending === 'boolean') quickPending = b.pending;
      if (typeof b.updatedAt === 'number') quickUpdatedAt = b.updatedAt;
      if (Array.isArray(b.commands)) quickCommands = b.commands;
      if (typeof b.mode === 'string') quickMode = b.mode;
      if (b.rev === 'bump') quickRev += 1;
      else if (typeof b.rev === 'number') quickRev = b.rev;
      if (b.clearLog) quickLog.length = 0;
      pushAll();
      res.setHeader('content-type', 'application/json');
      res.end(JSON.stringify({ ok: true, rev: quickRev, pending: quickPending }));
    });
    return;
  }
  if (p === '/api/quick-commands') {
    if (req.method === 'GET') {
      quickLog.push({ method: 'GET' });
      res.setHeader('content-type', 'application/json');
      res.end(JSON.stringify(quickPending
        ? { ok: true, pending: true, updatedAt: 0, commands: [] }
        : { ok: true, pending: false, updatedAt: quickUpdatedAt, commands: quickCommands }));
      return;
    }
    body((b) => {
      quickLog.push({ method: 'POST', baseUpdatedAt: b.baseUpdatedAt, commands: b.commands });
      res.setHeader('content-type', 'application/json');
      if (quickMode === 'pending' || quickPending) {
        res.statusCode = 409;
        res.end(JSON.stringify({ ok: false, pending: true }));
        return;
      }
      if (quickMode === 'conflict' || Number(b.baseUpdatedAt) !== quickUpdatedAt) {
        res.statusCode = 409;
        res.end(JSON.stringify({
          ok: false,
          pending: false,
          updatedAt: quickUpdatedAt,
          commands: quickCommands,
        }));
        return;
      }
      quickCommands = Array.isArray(b.commands) ? b.commands : [];
      quickUpdatedAt += 1;
      res.end(JSON.stringify({
        ok: true,
        pending: false,
        updatedAt: quickUpdatedAt,
        commands: quickCommands,
      }));
    });
    return;
  }
  if (p === '/api/mirror/subscribe') { body((b) => { res.end(JSON.stringify(mirrorSnapshot(b.composerId))); }); return; }
  if (p === '/api/mirror/unsubscribe') { body(() => res.end('{"ok":true}')); return; }
  if (p === '/api/mirror/get') { res.end(JSON.stringify(mirrorSnapshot(u.searchParams.get('composerId')))); return; }

  if (p === '/icon.png') { res.setHeader('content-type', 'image/png'); res.end(fs.readFileSync(iconPath)); return; }
  if (sharedAssets.has(p)) { res.setHeader('content-type', mime(p)); res.end(fs.readFileSync(sharedAssets.get(p))); return; }
  if (['/workflows.js','/workflows.css','/dev-teams.js','/dev-teams.css'].includes(p)) { res.setHeader('content-type',p.endsWith('.js')?'text/javascript; charset=utf-8':'text/css; charset=utf-8');res.end(fs.readFileSync(path.join(__dirname,'..','frontend','assets','linger-'+p.slice(1))));return; }
  if (p === '/manifest.webmanifest') {
    // 与桌面 dispatch 同一规则：通用版不写 start_url（iOS 用当前页面地址），带对 token 才写。
    const member = u.searchParams.get('k') === 'mock' ? '"start_url": "/?k=mock",' : '';
    res.setHeader('content-type', 'application/manifest+json');
    res.end(fs.readFileSync(path.join(webRoot, 'manifest.webmanifest'), 'utf8').replace('{{START_URL_MEMBER}}', member));
    return;
  }
  const file = p === '/' ? 'index.html' : p.slice(1);
  const fp = path.join(webRoot, file);
  if (fp.startsWith(webRoot) && fs.existsSync(fp)) { res.setHeader('content-type', mime(file)); res.end(fs.readFileSync(fp)); return; }
  res.statusCode = 404; res.end('not found');
}).listen(PORT, '127.0.0.1', function () { console.log('[mobile-ui-mock] http://127.0.0.1:' + this.address().port + '/#k=mock'); });
