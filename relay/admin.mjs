// 注册用户后台。初次口令来自 LINGER_ADMIN_SECRET（用户名默认 admin，可用 LINGER_ADMIN_USER 改）。
// 短于 8 位或长于 128 位就当没开，/_admin 返回 404。改密之后以 admin.json 为准，不再读环境变量里的旧口令。
// 登录态只在进程内存里，cookie 和会话 30 天。进程重启后要重新登录。
// 页面和接口都不返回口令哈希、盐、会话令牌。
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';

const SCRYPT = Object.freeze({ N: 16384, r: 8, p: 1, maxmem: 64 * 1024 * 1024 });
const MIN_PASSWORD = 8;
const MAX_PASSWORD = 128;
const SESSION_TTL_MS = 30 * 24 * 60 * 60 * 1000;
const LOGIN_WINDOW_MS = 10 * 60 * 1000;
const LOGIN_LIMIT = 8;
const BODY_MAX = 8 * 1024;
const COOKIE = 'linger_admin';

function sha256(text) {
  return crypto.createHash('sha256').update(String(text), 'utf8').digest();
}

function namesEqual(a, b) {
  return crypto.timingSafeEqual(sha256(a), sha256(b));
}

function scryptAsync(password, salt) {
  return new Promise((resolve, reject) => {
    crypto.scrypt(password, salt, 32, SCRYPT, (err, key) => (err ? reject(err) : resolve(key)));
  });
}

function passwordOk(raw) {
  return typeof raw === 'string' && raw.length >= MIN_PASSWORD && raw.length <= MAX_PASSWORD;
}

function normalizeUsername(raw) {
  if (typeof raw !== 'string') return '';
  const name = raw.trim().toLowerCase();
  if (!/^[a-z0-9][a-z0-9._-]{0,63}$/.test(name)) return '';
  return name;
}

function atomicWrite(file, text) {
  const dir = path.dirname(file);
  fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
  try { fs.chmodSync(dir, 0o700); } catch { /* Windows 上 chmod 可能失败 */ }
  const tmp = `${file}.${process.pid}.${crypto.randomBytes(4).toString('hex')}.tmp`;
  const fd = fs.openSync(tmp, 'wx', 0o600);
  try {
    try {
      fs.writeFileSync(fd, text);
      fs.fsyncSync(fd);
    } finally {
      fs.closeSync(fd);
    }
    fs.renameSync(tmp, file);
  } finally {
    try { fs.unlinkSync(tmp); } catch { /* 文件已改名或无法清理 */ }
  }
}

export function createActivationPolicy(file, log) {
  let required = false;
  if (file) {
    try {
      const { requireActivationCode } = JSON.parse(fs.readFileSync(file, 'utf8'));
      if (typeof requireActivationCode !== 'boolean') throw new Error('invalid activation policy');
      required = requireActivationCode;
    } catch (error) {
      if (error.code !== 'ENOENT') {
        required = null;
        log('activation policy could not be read');
      }
    }
  }
  return {
    get required() { return required; },
    save(next) {
      if (file) atomicWrite(file, JSON.stringify({ requireActivationCode: next }));
      required = next;
    },
  };
}

function sendJson(res, status, body, extraHeaders) {
  const text = JSON.stringify(body);
  res.writeHead(status, {
    'Content-Type': 'application/json; charset=utf-8',
    'Content-Length': Buffer.byteLength(text),
    'Cache-Control': 'no-store',
    'X-Content-Type-Options': 'nosniff',
    ...(extraHeaders || {}),
  });
  res.end(text);
}

function sendHtml(res, html) {
  res.writeHead(200, {
    'Content-Type': 'text/html; charset=utf-8',
    'Content-Length': Buffer.byteLength(html),
    'Cache-Control': 'no-store',
    'X-Content-Type-Options': 'nosniff',
    'Referrer-Policy': 'no-referrer',
    'X-Frame-Options': 'DENY',
    'Content-Security-Policy': "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'",
  });
  res.end(html);
}

function readBody(req, max) {
  return new Promise((resolve, reject) => {
    const declared = Number(req.headers['content-length'] || 0);
    if (declared > max) {
      reject(Object.assign(new Error('too large'), { code: 'TOO_LARGE' }));
      return;
    }
    const chunks = [];
    let size = 0;
    let failed = false;
    req.on('data', (chunk) => {
      if (failed) return;
      size += chunk.length;
      if (size > max) {
        failed = true;
        reject(Object.assign(new Error('too large'), { code: 'TOO_LARGE' }));
        return;
      }
      chunks.push(chunk);
    });
    req.on('end', () => {
      if (!failed) resolve(Buffer.concat(chunks));
    });
    req.on('error', reject);
  });
}

function readCookie(req, name) {
  const raw = req.headers.cookie;
  if (typeof raw !== 'string' || !raw) return '';
  for (const part of raw.split(';')) {
    const i = part.indexOf('=');
    if (i === -1) continue;
    if (part.slice(0, i).trim() !== name) continue;
    try { return decodeURIComponent(part.slice(i + 1).trim()); } catch { return ''; }
  }
  return '';
}

function wantsSecure(req) {
  if (req.socket && req.socket.encrypted) return true;
  const proto = req.headers['x-forwarded-proto'];
  if (typeof proto !== 'string') return false;
  return proto.split(',')[0].trim().toLowerCase() === 'https';
}

function sessionCookie(token, secure, clear) {
  const parts = [
    `${COOKIE}=${clear ? '' : encodeURIComponent(token)}`,
    'Path=/_admin',
    'HttpOnly',
    'SameSite=Strict',
    clear ? 'Max-Age=0' : `Max-Age=${SESSION_TTL_MS / 1000}`,
  ];
  if (secure) parts.push('Secure');
  return parts.join('; ');
}

export function adminUserMatches(user, filter) {
  const online = !!(user && user.online === true);
  const disabled = !!(user && user.disabled === true);
  if (filter === 'online') return online;
  if (filter === 'offline') return !online;
  if (filter === 'disabled') return disabled;
  return true;
}

export function adminUserCounts(list) {
  const users = Array.isArray(list) ? list : [];
  return {
    all: users.length,
    online: users.filter((user) => adminUserMatches(user, 'online')).length,
    offline: users.filter((user) => adminUserMatches(user, 'offline')).length,
    disabled: users.filter((user) => adminUserMatches(user, 'disabled')).length,
  };
}

export function adminUsersOutcome(status, body) {
  if (status === 401) return { login: true, loginError: '', appError: '' };
  if (status !== 200 || !body || !Array.isArray(body.users)) {
    return { login: false, loginError: '', appError: '名单没有读出来' };
  }
  return {
    login: false,
    loginError: '',
    appError: '',
    users: body.users,
    username: typeof body.username === 'string' ? body.username : '',
  };
}

export function adminLogoutOutcome(status) {
  if (status === 200) return { login: true, appError: '' };
  return { login: false, appError: '没有退出' };
}

export function adminStatusOutcome(status, body) {
  if (status === 401) return { login: true, runError: '' };
  if (status !== 200 || !body || typeof body !== 'object') {
    return { login: false, runError: '运行情况没有读出来' };
  }
  return { login: false, runError: '', body };
}

export function adminNextEpoch(epoch) {
  return (Number(epoch) || 0) + 1;
}

export function adminDropResponse(ticket, latest, epochAtSend, epochNow) {
  if (ticket !== latest) return true;
  if (epochNow !== undefined && epochAtSend !== epochNow) return true;
  return false;
}

export function adminTakeUsers(ticket, latest, status, body, epochAtSend, epochNow) {
  if (adminDropResponse(ticket, latest, epochAtSend, epochNow)) return { ignore: true };
  return { ignore: false, ...adminUsersOutcome(status, body) };
}

export function adminTakeStatus(ticket, latest, status, body, epochAtSend, epochNow) {
  if (adminDropResponse(ticket, latest, epochAtSend, epochNow)) return { ignore: true };
  return { ignore: false, ...adminStatusOutcome(status, body) };
}

export function adminRunPlaceholder(childCount) {
  return childCount > 0 ? '' : '正在读取…';
}

export function adminEmptyText(userCount, matchedCount, shownCount) {
  if (!userCount) return '还没有注册用户';
  if (shownCount) return '';
  if (matchedCount > 0) return '当前筛选下没有用户';
  return '没有匹配的用户';
}

export function adminTakePassword(ticket, current, status, body) {
  if (ticket !== current) return { ignore: true };
  if (status === 401 && body && body.error === 'unauthorized') {
    return { ignore: false, login: true, ok: false, message: '' };
  }
  if (status === 429) {
    return { ignore: false, login: false, ok: false, message: '尝试过于频繁，请稍后再试' };
  }
  if (status !== 200) {
    return { ignore: false, login: false, ok: false, message: (body && body.error) || '没有改成' };
  }
  return { ignore: false, login: false, ok: true, message: '密码已更新' };
}

const PAGE_HTML = `<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="robots" content="noindex">
<title>Linger 后台</title>
<style>
:root {
  color-scheme: dark;
  --bg: #0c0d0b;
  --ink: #f4f1e6;
  --muted: #a39e90;
  --line: rgba(244, 241, 230, 0.12);
  --lime: #e4f56a;
  --lime-ink: #17180c;
  --card: #161710;
  --danger: #ffb4b4;
  --ok: #8ee0c2;
  --serif: "Iowan Old Style", "Palatino Linotype", Palatino, "Songti SC", "Noto Serif SC", serif;
  --sans: "Segoe UI", "PingFang SC", "Hiragino Sans GB", "Microsoft YaHei", sans-serif;
}
* { box-sizing: border-box; }
html, body { height: 100%; }
body {
  margin: 0;
  min-height: 100%;
  padding: env(safe-area-inset-top) env(safe-area-inset-right) env(safe-area-inset-bottom) env(safe-area-inset-left);
  background:
    radial-gradient(820px 380px at 90% -10%, rgba(228, 245, 106, 0.12), transparent 60%),
    var(--bg);
  color: var(--ink);
  font: 15px/1.5 var(--sans);
}
[hidden] { display: none !important; }
button, input { font: inherit; color: inherit; }
button { cursor: pointer; min-height: 44px; touch-action: manipulation; }
button:disabled { cursor: progress; opacity: 0.6; }
input, button { font-size: 16px; }
:focus-visible { outline: 2px solid var(--lime); outline-offset: 2px; }
.login {
  min-height: 100%;
  display: grid;
  place-items: center;
  padding: 32px 16px;
}
.card {
  width: min(420px, 100%);
  background: var(--card);
  border: 1px solid var(--line);
  border-radius: 18px;
  padding: 28px 24px 22px;
}
h1 { margin: 0 0 8px; font: 500 32px/1.15 var(--serif); letter-spacing: -0.03em; }
.lede { margin: 0 0 22px; color: var(--muted); }
label { display: block; margin-bottom: 8px; color: var(--muted); font-size: 13px; }
input[type="text"], input[type="password"], input[type="search"] {
  width: 100%;
  border: 1px solid var(--line);
  background: #10110d;
  border-radius: 12px;
  padding: 12px 14px;
}
.primary, .ghost, .danger, .quiet, .remove {
  border-radius: 999px;
  border: 1px solid transparent;
  padding: 10px 16px;
}
.primary { background: var(--lime); color: var(--lime-ink); font-weight: 650; }
.ghost, .quiet, .danger { background: transparent; }
.ghost { border-color: var(--line); color: var(--ink); }
.danger { color: var(--danger); border-color: rgba(255, 180, 180, 0.35); }
.quiet { color: var(--ok); border-color: rgba(142, 224, 194, 0.35); }
.remove { background: var(--danger); color: #2a1010; font-weight: 650; }
.primary:hover, .remove:hover, .chip.is-on:hover, .tab.is-on:hover { filter: brightness(1.05); }
.ghost:hover, .danger:hover, .quiet:hover, .chip:hover, .tab:hover { border-color: rgba(244, 241, 230, 0.55); }
.chip.is-on:hover, .tab.is-on:hover { border-color: transparent; }
tbody tr:hover td { background: rgba(244, 241, 230, 0.04); }
.nowrap { white-space: nowrap; }
.cell { display: block; min-width: 0; }
.stack { display: flex; flex-direction: column; gap: 12px; }
.err { min-height: 1.4em; margin: 0; color: var(--danger); }
.okmsg { min-height: 1.4em; margin: 0; color: var(--ok); }
h2 { margin: 0; font: 500 22px/1.2 var(--serif); }
.who { margin: 4px 0 0; color: var(--muted); }
.app {
  height: 100%;
  width: min(1040px, calc(100% - 32px));
  margin: 0 auto;
  padding: 20px 0 16px;
  display: flex;
  flex-direction: column;
  min-height: 0;
}
.top { display: flex; align-items: flex-end; justify-content: space-between; gap: 16px; margin-bottom: 14px; }
.top-actions { display: flex; gap: 8px; flex: 0 0 auto; }
.tabs { display: flex; gap: 8px; margin: 0 0 14px; flex: 0 0 auto; }
.tab {
  min-height: 40px;
  padding: 6px 14px;
  border-radius: 999px;
  border: 1px solid var(--line);
  background: transparent;
  color: var(--muted);
}
.tab.is-on { background: var(--lime); color: var(--lime-ink); border-color: transparent; font-weight: 650; }
.view { flex: 1 1 auto; min-height: 0; display: flex; flex-direction: column; }
.run-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(240px, 1fr)); gap: 12px; align-content: start; overflow: auto; }
.run-card .k { margin: 0; color: var(--muted); font-size: 13px; }
.run-card .v { margin: 2px 0 12px; }
.run-card .v p { margin: 0; word-break: break-word; }
.run-card a { color: var(--lime); }
.policy-toggle { display: flex; align-items: center; gap: 10px; min-height: 44px; margin: 0; }
.policy-toggle input { width: 18px; height: 18px; accent-color: var(--lime); }
.policy-toggle label { margin: 0; color: var(--ink); font-size: 16px; }
.stats { margin: 0 0 12px; color: var(--muted); }
.tools { display: flex; flex-wrap: wrap; gap: 8px; align-items: center; margin: 0 0 12px; }
.filters { display: flex; flex-wrap: wrap; gap: 6px; }
.chip {
  min-height: 40px;
  padding: 6px 12px;
  border-radius: 999px;
  border: 1px solid var(--line);
  background: transparent;
  color: var(--muted);
  font-size: 13px;
}
.chip.is-on { background: var(--lime); color: var(--lime-ink); border-color: transparent; font-weight: 650; }
.sort-label { display: flex; align-items: center; gap: 8px; color: var(--muted); font-size: 13px; white-space: nowrap; }
.sort-label select {
  border: 1px solid var(--line);
  background: #10110d;
  color: var(--ink);
  border-radius: 12px;
  padding: 8px 12px;
  min-height: 40px;
}
#q { margin: 0; flex: 1 1 220px; width: auto; min-width: 0; }
.list { flex: 1 1 auto; min-height: 0; overflow: auto; }
table { width: 100%; border-collapse: collapse; }
th, td { text-align: left; padding: 12px 10px; border-bottom: 1px solid var(--line); vertical-align: middle; }
th {
  color: var(--muted);
  font-weight: 550;
  font-size: 13px;
  position: sticky;
  top: 0;
  background: var(--bg);
  z-index: 1;
}
.sheet {
  position: fixed;
  inset: 0;
  z-index: 20;
  display: grid;
  place-items: center;
  padding: 24px 16px;
  background: rgba(8, 9, 7, 0.72);
}
.sheet .card { width: min(420px, 100%); }
.sheet-head { display: flex; align-items: center; justify-content: space-between; gap: 12px; }
tr.is-off td:not(.is-on) { color: var(--muted); }
.actions { text-align: right; white-space: nowrap; width: 1%; }
th:last-child, td.actions {
  position: sticky;
  right: 0;
  background: var(--bg);
}
th:last-child { z-index: 3; text-align: right; }
td.actions { z-index: 2; box-shadow: inset 1px 0 var(--line); }
tbody tr:hover td.actions { background: #141510; }
.row-actions { display: flex; gap: 8px; flex-wrap: nowrap; justify-content: flex-end; }
.empty { color: var(--muted); padding: 28px 0; }
.is-on { color: var(--ok); }
@media (max-width: 720px) {
  body { font-size: 13px; line-height: 1.4; }
  h1 { font-size: 20px; margin-bottom: 2px; }
  h2 { font-size: 17px; }
  .who, .lede, .stats, label, .run-card .k { font-size: 12px; }
  .lede { margin-bottom: 14px; }
  .card { padding: 16px 14px 12px; border-radius: 14px; }
  button { min-height: 34px; }
  .primary, .ghost, .danger, .quiet, .remove { padding: 5px 12px; font-size: 13px; }
  input[type="text"], input[type="password"], input[type="search"] { padding: 8px 12px; }
  .app { width: min(1040px, calc(100% - 20px)); padding: 10px 0 12px; }
  .top { flex-wrap: wrap; align-items: center; margin-bottom: 8px; gap: 8px; }
  .top-actions { margin-left: auto; gap: 6px; }
  .tabs { margin-bottom: 8px; gap: 6px; }
  .tab { min-height: 30px; padding: 3px 12px; font-size: 13px; }
  .tools { align-items: stretch; margin-bottom: 8px; gap: 6px; }
  .filters { gap: 4px; }
  .chip { min-height: 28px; padding: 2px 10px; font-size: 12px; }
  #q { flex-basis: 100%; }
  .sort-label { width: 100%; font-size: 12px; gap: 6px; }
  .sort-label select { flex: 1 1 auto; min-height: 34px; padding: 4px 10px; font-size: 16px; }
  .stats { margin-bottom: 8px; }
  table, thead, tbody, td { display: block; }
  thead { position: absolute; width: 1px; height: 1px; overflow: hidden; clip: rect(0 0 0 0); }
  tr {
    position: relative;
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    grid-template-areas:
      "email email"
      "online online"
      "created used"
      "desktop phones"
      "actions actions";
    column-gap: 12px;
    row-gap: 2px;
    align-items: center;
    border: 1px solid var(--line);
    border-radius: 12px;
    margin: 0 0 8px;
    padding: 10px 12px 8px;
  }
  td {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 0;
    min-width: 0;
    border: 0;
    padding: 0;
  }
  td::before { content: attr(data-label); color: var(--muted); font-size: 11px; line-height: 1.3; }
  td .cell { overflow-wrap: anywhere; text-align: left; font-size: 12px; line-height: 1.35; }
  td.nowrap, td.nowrap .cell { white-space: normal; }
  td.cell-email { grid-area: email; padding-right: 72px; }
  td.cell-email::before { content: none; }
  td.cell-email .cell { font-size: 14px; font-weight: 650; line-height: 1.3; }
  td.cell-status { position: absolute; top: 10px; right: 12px; align-items: flex-end; }
  td.cell-status::before { content: none; }
  td.cell-status .cell {
    font-size: 11px;
    line-height: 1.2;
    padding: 2px 8px;
    border-radius: 999px;
    background: rgba(142, 224, 194, 0.16);
    color: var(--ok);
  }
  tr.is-off td.cell-status .cell { background: rgba(255, 180, 180, 0.16); color: var(--danger); }
  td.cell-online { grid-area: online; margin-bottom: 4px; }
  td.cell-online::before { content: none; }
  td.cell-created { grid-area: created; }
  td.cell-used { grid-area: used; }
  td.cell-desktop { grid-area: desktop; }
  td.cell-phones { grid-area: phones; }
  th:last-child, td.actions { position: static; right: auto; box-shadow: none; }
  td.actions { grid-area: actions; margin-top: 8px; }
  td.actions::before { content: none; }
  .actions { text-align: left; white-space: normal; width: auto; }
  .row-actions { width: 100%; flex-wrap: nowrap; gap: 6px; }
  .row-actions button { flex: 1 1 0; min-width: 0; padding: 5px 8px; }
  .run-card .v { margin-bottom: 8px; }
}
</style>
</head>
<body>
<main class="login" id="login">
  <form class="card stack" id="login-form">
    <div>
      <h1>Linger 后台</h1>
      <p class="lede">查看已注册的账号。下线会退出这个账号已登录的桌面和手机，账号还可以再登录。停用后要等恢复才能再登录。</p>
    </div>
    <div>
      <label for="username">用户名</label>
      <input id="username" type="text" autocomplete="username" required>
    </div>
    <div>
      <label for="password">密码</label>
      <input id="password" type="password" autocomplete="current-password" required>
    </div>
    <button class="primary" type="submit">进入</button>
    <p class="err" id="login-error" role="alert"></p>
  </form>
</main>
<main class="app" id="app" hidden>
  <div class="top">
    <div>
      <h1>Linger 后台</h1>
      <p class="who" id="who"></p>
    </div>
    <div class="top-actions">
      <button class="ghost" type="button" id="open-pw">修改密码</button>
      <button class="ghost" type="button" id="logout">退出</button>
    </div>
  </div>
  <div class="tabs" role="tablist" aria-label="后台分页">
    <button class="tab is-on" type="button" role="tab" id="tab-users" data-view="users" aria-selected="true" aria-controls="view-users">注册用户</button>
    <button class="tab" type="button" role="tab" id="tab-run" data-view="run" aria-selected="false" aria-controls="view-run" tabindex="-1">运行</button>
    <button class="tab" type="button" role="tab" id="tab-settings" data-view="settings" aria-selected="false" aria-controls="view-settings" tabindex="-1">设置</button>
  </div>
  <div class="view" id="view-users" role="tabpanel" aria-labelledby="tab-users">
  <p class="stats" id="stats">正在读取…</p>
  <div class="tools">
    <div class="filters" role="group" aria-label="按状态筛选">
      <button class="chip is-on" type="button" data-filter="all" aria-pressed="true">全部</button>
      <button class="chip" type="button" data-filter="online" aria-pressed="false">在线</button>
      <button class="chip" type="button" data-filter="offline" aria-pressed="false">离线</button>
      <button class="chip" type="button" data-filter="disabled" aria-pressed="false">停用</button>
    </div>
    <input id="q" type="search" placeholder="按邮箱筛选" aria-label="按邮箱筛选">
    <label class="sort-label">排序
      <select id="sort" aria-label="排序">
        <option value="created-desc">最近注册</option>
        <option value="created-asc">最早注册</option>
        <option value="used-desc">最近使用</option>
        <option value="used-asc">最久没用</option>
        <option value="online-desc">在线在前</option>
      </select>
    </label>
  </div>
  <p class="err" id="app-error" role="alert"></p>
  <div class="list">
    <table>
      <thead>
        <tr>
          <th>邮箱</th>
          <th class="nowrap">注册时间</th>
          <th class="nowrap">中继在线</th>
          <th class="nowrap">最后一次使用</th>
          <th class="nowrap">桌面会话</th>
          <th class="nowrap" title="当前还连着的手机页面，同一条登录只算一台">手机</th>
          <th>状态</th>
          <th>操作</th>
        </tr>
      </thead>
      <tbody id="rows"></tbody>
    </table>
    <p class="empty" id="empty" hidden>还没有注册用户</p>
  </div>
  </div>
  <div class="view" id="view-run" role="tabpanel" aria-labelledby="tab-run" hidden>
    <div class="run-grid" id="run-body"></div>
    <p class="err" id="run-error" role="alert"></p>
  </div>
  <div class="view" id="view-settings" role="tabpanel" aria-labelledby="tab-settings" hidden>
    <form class="card stack" id="activation-policy">
      <div class="policy-toggle">
        <input id="require-activation-code" type="checkbox" role="switch" aria-describedby="activation-policy-description" disabled>
        <label for="require-activation-code">要求激活码</label>
      </div>
      <p class="stats" id="activation-policy-description">开启后，未激活的桌面设备需要激活才能使用 Linger。</p>
      <button class="primary" type="submit" disabled>保存</button>
      <button class="ghost" type="button" id="activation-policy-retry" hidden>重新读取</button>
      <p class="stats" id="activation-policy-status" role="status"></p>
      <p class="err" id="activation-policy-error" role="alert"></p>
    </form>
  </div>
</main>
<div class="sheet" id="pw-sheet" hidden role="dialog" aria-modal="true" aria-labelledby="pw-title">
  <form class="card stack" id="pw-form">
    <div class="sheet-head">
      <h2 id="pw-title">修改密码</h2>
      <button class="ghost" type="button" id="pw-close">关闭</button>
    </div>
    <div>
      <label for="pw-current">当前密码</label>
      <input id="pw-current" type="password" autocomplete="current-password" required>
    </div>
    <div>
      <label for="pw-next">新密码</label>
      <input id="pw-next" type="password" autocomplete="new-password" required>
    </div>
    <div>
      <label for="pw-again">再输入一次</label>
      <input id="pw-again" type="password" autocomplete="new-password" required>
    </div>
    <button class="primary" type="submit">保存新密码</button>
    <p class="err" id="pw-msg" role="alert"></p>
  </form>
</div>
<script>
(function () {
  ${adminUserMatches.toString()}
  ${adminUserCounts.toString()}
  ${adminUsersOutcome.toString()}
  ${adminLogoutOutcome.toString()}
  ${adminStatusOutcome.toString()}
  ${adminNextEpoch.toString()}
  ${adminDropResponse.toString()}
  ${adminTakeUsers.toString()}
  ${adminTakeStatus.toString()}
  ${adminRunPlaceholder.toString()}
  ${adminEmptyText.toString()}
  ${adminTakePassword.toString()}

  var login = document.getElementById('login');
  var app = document.getElementById('app');
  var loginError = document.getElementById('login-error');
  var appError = document.getElementById('app-error');
  var stats = document.getElementById('stats');
  var rows = document.getElementById('rows');
  var empty = document.getElementById('empty');
  var query = document.getElementById('q');
  var sort = document.getElementById('sort');
  var users = [];
  var busy = false;
  var filter = 'all';
  var view = 'users';
  var epoch = 0;
  var listGen = 0;
  var statusGen = 0;
  var pwGen = 0;
  var policyForm = document.getElementById('activation-policy');
  var policySwitch = document.getElementById('require-activation-code');
  var policySave = policyForm.querySelector('button[type="submit"]');
  var policyRetry = document.getElementById('activation-policy-retry');
  var policyStatus = document.getElementById('activation-policy-status');
  var policyError = document.getElementById('activation-policy-error');
  var policyBusy = false;
  var policyLoaded = false;
  var savedPolicy = null;

  function when(ms) {
    if (!ms) return '无';
    var d = new Date(ms);
    function p(n) { return String(n).padStart(2, '0'); }
    return d.getFullYear() + '-' + p(d.getMonth() + 1) + '-' + p(d.getDate()) + ' ' + p(d.getHours()) + ':' + p(d.getMinutes());
  }

  function call(path, opts) {
    var headers = { 'X-Linger-Admin': '1' };
    if (opts && opts.body) headers['Content-Type'] = 'application/json';
    return fetch(path, {
      method: opts && opts.method ? opts.method : 'GET',
      credentials: 'same-origin',
      headers: headers,
      body: opts && opts.body ? JSON.stringify(opts.body) : undefined,
    }).then(function (res) {
      return res.json().catch(function () { return {}; }).then(function (body) {
        return { status: res.status, body: body };
      });
    });
  }

  var sheet = document.getElementById('pw-sheet');
  var sheetOpener = null;

  function closeSheet(skipReturn) {
    pwGen = adminNextEpoch(pwGen);
    sheet.hidden = true;
    document.getElementById('pw-current').value = '';
    document.getElementById('pw-next').value = '';
    document.getElementById('pw-again').value = '';
    var msg = document.getElementById('pw-msg');
    msg.textContent = '';
    msg.className = 'err';
    msg.setAttribute('role', 'alert');
    var save = document.querySelector('#pw-form button.primary');
    if (save) save.disabled = false;
    if (!skipReturn && sheetOpener && !app.hidden) sheetOpener.focus();
  }

  function showLogin(message) {
    epoch = adminNextEpoch(epoch);
    app.hidden = true;
    login.hidden = false;
    closeSheet(true);
    policyBusy = false;
    policyLoaded = false;
    policySwitch.checked = false;
    updatePolicyControls();
    loginError.textContent = message || '';
  }

  function latest(list) {
    var best = 0;
    for (var i = 0; i < list.length; i++) if (list[i].seenAt > best) best = list[i].seenAt;
    return best;
  }

  function spanText(ms) {
    if (!ms) return '刚刚';
    var mins = Math.max(0, Math.floor((Date.now() - ms) / 60000));
    if (mins < 1) return '刚刚';
    if (mins < 60) return mins + ' 分钟';
    var hours = Math.floor(mins / 60);
    var rest = mins % 60;
    if (hours < 48) return hours + ' 小时 ' + rest + ' 分钟';
    return Math.floor(hours / 24) + ' 天';
  }

  function onlineText(user) {
    if (!user.online) return '离线';
    return '在线 · ' + spanText(user.onlineSince);
  }

  function matchesEmail(user, needle) {
    return !needle || user.email.indexOf(needle) !== -1;
  }

  function matchesFilter(user) {
    return adminUserMatches(user, filter);
  }

  function paintStats(list) {
    var source = list || users;
    var totals = adminUserCounts(source);
    var searching = query.value.trim().length > 0;
    stats.textContent = (searching ? '匹配 ' : '共 ') + totals.all + ' 人，在线 ' + totals.online + '，停用 ' + totals.disabled;
  }

  function matchedUsers() {
    var needle = query.value.trim().toLowerCase();
    return users.filter(function (user) { return matchesEmail(user, needle); });
  }

  function showUsersError(message) {
    if (app.hidden) loginError.textContent = message;
    else appError.textContent = message;
    if (users.length) paintStats(matchedUsers());
    else stats.textContent = '没有读出来';
  }

  function rowButtons() {
    return document.querySelectorAll('#rows button');
  }

  function holdRows() {
    busy = true;
    rowButtons().forEach(function (btn) { btn.disabled = true; });
  }

  function releaseRows() {
    busy = false;
    rowButtons().forEach(function (btn) { btn.disabled = false; });
  }

  function ordered(list) {
    var parts = sort.value.split('-');
    var key = parts[0];
    var dir = parts[1] === 'asc' ? 1 : -1;
    return list.slice().sort(function (a, b) {
      if (key === 'online') {
        if (a.online !== b.online) return a.online ? -1 : 1;
        if (a.online && b.online && a.onlineSince !== b.onlineSince) return a.onlineSince - b.onlineSince;
        return a.email.localeCompare(b.email);
      }
      var av = key === 'used' ? (a.lastUsedAt || 0) : (a.createdAt || 0);
      var bv = key === 'used' ? (b.lastUsedAt || 0) : (b.createdAt || 0);
      if (av === bv) return a.email.localeCompare(b.email);
      return av < bv ? -dir : dir;
    });
  }

  function draw() {
    var active = document.activeElement;
    var restore = null;
    if (active && active.closest && rows.contains(active)) {
      var currentRow = active.closest('tr');
      var emailCell = currentRow && currentRow.querySelector('td');
      restore = { email: emailCell ? emailCell.textContent : '', name: active.textContent };
    }
    var needle = query.value.trim().toLowerCase();
    var matched = users.filter(function (user) { return matchesEmail(user, needle); });
    var counts = adminUserCounts(matched);
    var names = { all: '全部', online: '在线', offline: '离线', disabled: '停用' };
    document.querySelectorAll('.filters .chip').forEach(function (chip) {
      var on = chip.dataset.filter === filter;
      chip.textContent = names[chip.dataset.filter] + ' ' + counts[chip.dataset.filter];
      chip.classList.toggle('is-on', on);
      chip.setAttribute('aria-pressed', on ? 'true' : 'false');
    });
    var shown = ordered(matched.filter(matchesFilter));
    paintStats(matched);
    rows.replaceChildren();
    var emptyText = adminEmptyText(users.length, matched.length, shown.length);
    empty.hidden = emptyText === '';
    if (emptyText) empty.textContent = emptyText;
    shown.forEach(function (user) {
      var desktops = user.sessions.filter(function (s) { return s.kind === 'desktop'; });
      var livePhones = Number(user.livePhones) || 0;
      var tr = document.createElement('tr');
      if (user.disabled) tr.className = 'is-off';
      var values = [
        user.email,
        when(user.createdAt),
        onlineText(user),
        user.lastUsedAt ? when(user.lastUsedAt) : '无',
        desktops.length ? when(latest(desktops)) : '无',
        livePhones ? livePhones + ' 台 · ' + when(user.livePhoneAt) : '无',
        user.disabled ? '已停用' : '正常',
      ];
      var labels = ['邮箱', '注册', '中继在线', '最近使用', '桌面', '手机', '状态'];
      var kinds = ['cell-email', 'cell-created', 'cell-online', 'cell-used', 'cell-desktop', 'cell-phones', 'cell-status'];
      values.forEach(function (text, i) {
        var td = document.createElement('td');
        td.dataset.label = labels[i];
        td.classList.add(kinds[i]);
        if (i >= 1 && i <= 5) td.classList.add('nowrap');
        if (i === 2 && user.online) td.classList.add('is-on');
        var cell = document.createElement('span');
        cell.className = 'cell';
        cell.textContent = text;
        td.appendChild(cell);
        tr.appendChild(td);
      });
      var action = document.createElement('td');
      action.dataset.label = '操作';
      action.className = 'actions';
      var box = document.createElement('div');
      box.className = 'row-actions';
      if (user.online || user.sessions.length) {
        var out = document.createElement('button');
        out.type = 'button';
        out.className = 'ghost';
        out.textContent = '下线';
        out.addEventListener('click', function () { signOut(user, out); });
        box.appendChild(out);
      }
      var btn = document.createElement('button');
      btn.type = 'button';
      btn.className = user.disabled ? 'quiet' : 'danger';
      btn.textContent = user.disabled ? '恢复' : '停用';
      btn.addEventListener('click', function () { toggle(user, btn); });
      var del = document.createElement('button');
      del.type = 'button';
      del.className = 'remove';
      del.textContent = '删除';
      del.addEventListener('click', function () { remove(user, del); });
      box.appendChild(btn);
      box.appendChild(del);
      action.appendChild(box);
      tr.appendChild(action);
      rows.appendChild(tr);
    });
    if (busy) rowButtons().forEach(function (btn) { btn.disabled = true; });
    if (!restore) return;
    var found = null;
    rows.querySelectorAll('tr').forEach(function (tr) {
      if (found) return;
      var emailCell = tr.querySelector('td');
      if (!emailCell || emailCell.textContent !== restore.email) return;
      tr.querySelectorAll('button').forEach(function (btn) {
        if (!found && btn.textContent === restore.name) found = btn;
      });
    });
    if (found) found.focus();
  }

  function load(quiet) {
    listGen = adminNextEpoch(listGen);
    var ticket = listGen;
    var epochAtSend = epoch;
    if (!quiet) stats.textContent = '正在读取…';
    if (!quiet) appError.textContent = '';
    return call('/_admin/api/users').then(function (res) {
      var outcome = adminTakeUsers(ticket, listGen, res.status, res.body, epochAtSend, epoch);
      if (outcome.ignore) return;
      if (outcome.login) { showLogin(outcome.loginError || ''); return; }
      if (outcome.appError) { showUsersError(outcome.appError); return; }
      appError.textContent = '';
      users = outcome.users;
      document.getElementById('who').textContent = outcome.username ? '当前登录：' + outcome.username : '';
      login.hidden = true;
      var wasHidden = app.hidden;
      app.hidden = false;
      draw();
      if (wasHidden && view === 'settings') loadPolicy();
    }).catch(function () {
      if (adminDropResponse(ticket, listGen, epochAtSend, epoch)) return;
      showUsersError('名单没有读出来');
    });
  }

  function toggle(user, btn) {
    if (busy) return;
    var next = !user.disabled;
    var ask = next
      ? '停用 ' + user.email + ' ？这会立刻退出它的桌面和手机。'
      : '恢复 ' + user.email + ' ？对方需要重新登录。';
    if (!window.confirm(ask)) return;
    holdRows();
    call('/_admin/api/users/disabled', { method: 'POST', body: { email: user.email, disabled: next } })
      .then(function (res) {
        if (res.status === 401) { showLogin('登录已失效，请重新进入'); return; }
        if (res.status !== 200) {
          appError.textContent = (res.body && res.body.error) || '没有改成';
          return;
        }
        return load();
      })
      .catch(function () { appError.textContent = '没有改成'; })
      .then(releaseRows);
  }

  function signOut(user, btn) {
    if (busy) return;
    if (!window.confirm('让 ' + user.email + ' 退出已登录的桌面和手机？账号还可以重新登录。')) return;
    holdRows();
    call('/_admin/api/users/sign-out', { method: 'POST', body: { email: user.email } })
      .then(function (res) {
        if (res.status === 401) { showLogin('登录已失效，请重新进入'); return; }
        if (res.status !== 200) {
          appError.textContent = (res.body && res.body.error) || '没有下线';
          return;
        }
        return load();
      })
      .catch(function () { appError.textContent = '没有下线'; })
      .then(releaseRows);
  }

  function remove(user, btn) {
    if (busy) return;
    if (!window.confirm('删除 ' + user.email + ' ？账号和登录都会清掉，不能恢复。')) return;
    holdRows();
    call('/_admin/api/users/delete', { method: 'POST', body: { email: user.email } })
      .then(function (res) {
        if (res.status === 401) { showLogin('登录已失效，请重新进入'); return; }
        if (res.status !== 200) {
          appError.textContent = (res.body && res.body.error) || '没有删掉';
          return;
        }
        return load();
      })
      .catch(function () { appError.textContent = '没有删掉'; })
      .then(releaseRows);
  }

  document.getElementById('login-form').addEventListener('submit', function (event) {
    event.preventDefault();
    loginError.textContent = '';
    var btn = event.target.querySelector('button');
    btn.disabled = true;
    call('/_admin/login', { method: 'POST', body: {
      username: document.getElementById('username').value,
      password: document.getElementById('password').value,
    } })
      .then(function (res) {
        if (res.status === 429) { loginError.textContent = '尝试过于频繁，请稍后再试'; return; }
        if (res.status !== 200) { loginError.textContent = '账号或密码不正确'; return; }
        document.getElementById('password').value = '';
        return load();
      })
      .catch(function () { loginError.textContent = '没有连上'; })
      .then(function () { btn.disabled = false; });
  });

  document.getElementById('logout').addEventListener('click', function () {
    var btn = document.getElementById('logout');
    btn.disabled = true;
    call('/_admin/logout', { method: 'POST', body: {} }).then(function (res) {
      var outcome = adminLogoutOutcome(res.status);
      if (outcome.login) { showLogin(''); return; }
      appError.textContent = outcome.appError;
    }).catch(function () {
      appError.textContent = '没有退出';
    }).then(function () { btn.disabled = false; });
  });

  document.getElementById('open-pw').addEventListener('click', function () {
    sheetOpener = document.getElementById('open-pw');
    var msg = document.getElementById('pw-msg');
    msg.textContent = '';
    msg.className = 'err';
    msg.setAttribute('role', 'alert');
    sheet.hidden = false;
    document.getElementById('pw-current').focus();
  });
  document.getElementById('pw-close').addEventListener('click', function () { closeSheet(); });
  sheet.addEventListener('click', function (event) {
    if (event.target === sheet) closeSheet();
  });
  document.addEventListener('keydown', function (event) {
    if (sheet.hidden) return;
    if (event.key === 'Escape') {
      event.preventDefault();
      closeSheet();
      return;
    }
    if (event.key !== 'Tab') return;
    var items = Array.from(sheet.querySelectorAll('button, input, select, textarea, a[href]')).filter(function (el) {
      return !el.disabled;
    });
    if (!items.length) return;
    var first = items[0];
    var last = items[items.length - 1];
    if (event.shiftKey && document.activeElement === first) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && document.activeElement === last) {
      event.preventDefault();
      first.focus();
    }
  });

  document.getElementById('pw-form').addEventListener('submit', function (event) {
    event.preventDefault();
    var msg = document.getElementById('pw-msg');
    var current = document.getElementById('pw-current').value;
    var next = document.getElementById('pw-next').value;
    var again = document.getElementById('pw-again').value;
    msg.className = 'err';
    msg.setAttribute('role', 'alert');
    if (next !== again) { msg.textContent = '两次输入的新密码不一致'; return; }
    if (next.length < 8 || next.length > 128) { msg.textContent = '新密码需要 8 到 128 位'; return; }
    var btn = event.target.querySelector('button.primary');
    btn.disabled = true;
    var ticket = pwGen;
    call('/_admin/api/password', { method: 'POST', body: { current: current, next: next } })
      .then(function (res) {
        var outcome = adminTakePassword(ticket, pwGen, res.status, res.body);
        if (outcome.ignore) return;
        if (outcome.login) { showLogin('登录已失效，请重新进入'); return; }
        if (!outcome.ok) { msg.textContent = outcome.message; return; }
        document.getElementById('pw-current').value = '';
        document.getElementById('pw-next').value = '';
        document.getElementById('pw-again').value = '';
        msg.className = 'okmsg';
        msg.setAttribute('role', 'status');
        msg.textContent = outcome.message;
      })
      .catch(function () {
        if (ticket !== pwGen) return;
        msg.textContent = '没有改成';
      })
      .then(function () {
        if (ticket !== pwGen) return;
        btn.disabled = false;
      });
  });

  document.querySelector('.filters').addEventListener('click', function (event) {
    var chip = event.target.closest('button.chip');
    if (!chip) return;
    filter = chip.dataset.filter;
    draw();
  });
  sort.addEventListener('change', draw);
  function line(card, label, node) {
    var k = document.createElement('p');
    k.className = 'k';
    k.textContent = label;
    var v = document.createElement('div');
    v.className = 'v';
    v.appendChild(node);
    card.appendChild(k);
    card.appendChild(v);
  }

  function textLine(text) {
    var p = document.createElement('p');
    p.textContent = text;
    return p;
  }

  function paintStatus(body) {
    var box = document.getElementById('run-body');
    box.replaceChildren();
    var desktop = document.createElement('section');
    desktop.className = 'card run-card';
    var desktopTitle = document.createElement('h2');
    desktopTitle.textContent = '桌面版本';
    desktop.appendChild(desktopTitle);
    var published = body.desktop;
    if (!published) {
      line(desktop, '对外版本', textLine(body.desktopError === 'invalid' ? '版本文件读不出来' : '还没有对外版本'));
    } else {
      line(desktop, '对外版本', textLine(published.version || '无'));
      line(desktop, '说明', textLine(published.notes || '无'));
      var link = document.createElement('p');
      if (published.downloadUrl) {
        var a = document.createElement('a');
        a.href = published.downloadUrl;
        a.target = '_blank';
        a.rel = 'noreferrer';
        a.textContent = '下载安装包';
        link.appendChild(a);
      } else link.textContent = '无';
      line(desktop, '安装包', link);
    }
    var mail = document.createElement('section');
    mail.className = 'card run-card';
    var mailTitle = document.createElement('h2');
    mailTitle.textContent = '注册邮件';
    mail.appendChild(mailTitle);
    line(mail, '发信', textLine(body.mail ? '已配置，可以发注册信' : '没配好，现在不能注册'));
    var relay = document.createElement('section');
    relay.className = 'card run-card';
    var relayTitle = document.createElement('h2');
    relayTitle.textContent = '中继';
    relay.appendChild(relayTitle);
    line(relay, '启动于', textLine(body.startedAt ? when(body.startedAt) : '无'));
    line(relay, '已运行', textLine(body.startedAt ? spanText(body.startedAt) : '无'));
    line(relay, '在线桌面', textLine(String(body.onlineDesktops || 0) + ' 台'));
    line(relay, '排队请求', textLine(String(body.queued || 0)));
    box.appendChild(desktop);
    box.appendChild(mail);
    box.appendChild(relay);
  }

  function loadStatus(quiet) {
    statusGen = adminNextEpoch(statusGen);
    var ticket = statusGen;
    var epochAtSend = epoch;
    var err = document.getElementById('run-error');
    var box = document.getElementById('run-body');
    if (!quiet) err.textContent = '';
    var placeholder = quiet ? '' : adminRunPlaceholder(box.children.length);
    if (placeholder) {
      var pending = document.createElement('p');
      pending.className = 'stats';
      pending.dataset.loading = '1';
      pending.textContent = placeholder;
      box.appendChild(pending);
    }
    function dropPlaceholder() {
      var node = box.querySelector('[data-loading]');
      if (node) node.remove();
    }
    return call('/_admin/api/status').then(function (res) {
      var outcome = adminTakeStatus(ticket, statusGen, res.status, res.body, epochAtSend, epoch);
      if (outcome.ignore) return;
      if (outcome.login) { showLogin(''); return; }
      if (outcome.runError) {
        dropPlaceholder();
        err.textContent = outcome.runError;
        return;
      }
      err.textContent = '';
      paintStatus(outcome.body);
    }).catch(function () {
      if (adminDropResponse(ticket, statusGen, epochAtSend, epoch)) return;
      dropPlaceholder();
      err.textContent = '运行情况没有读出来';
    });
  }

  function updatePolicyControls() {
    policySwitch.disabled = policyBusy || !policyLoaded;
    policySave.disabled = policySwitch.disabled || policySwitch.checked === savedPolicy;
    policyRetry.hidden = policyBusy || policyLoaded;
  }

  function requestPolicy(next) {
    if (policyBusy) return;
    var saving = typeof next === 'boolean';
    var epochAtSend = epoch;
    policyBusy = true;
    policyStatus.textContent = saving ? '正在保存…' : '正在读取…';
    policyError.textContent = '';
    updatePolicyControls();
    call('/_admin/api/activation-policy', saving ? {
      method: 'POST', body: { requireActivationCode: next },
    } : undefined).then(function (res) {
      if (epochAtSend !== epoch) return;
      if (res.status === 401) { showLogin(''); return; }
      var required = res.body.requireActivationCode;
      if (res.status !== 200 || (typeof required !== 'boolean' && (saving || required !== null))) {
        throw new Error('activation policy unavailable');
      }
      savedPolicy = required;
      policyLoaded = true;
      policySwitch.checked = required === true;
      policyStatus.textContent = saving ? '设置已保存' : '';
      if (required === null) policyError.textContent = '设置无法读取，请选择开关状态并保存。';
    }).catch(function () {
      if (epochAtSend !== epoch) return;
      policyStatus.textContent = '';
      policyError.textContent = saving ? '保存未确认，请重试。' : '设置没有读出来，请重试。';
      if (!saving) policyLoaded = false;
    }).finally(function () {
      if (epochAtSend !== epoch) return;
      policyBusy = false;
      updatePolicyControls();
    });
  }

  function loadPolicy() { requestPolicy(); }
  policyRetry.addEventListener('click', loadPolicy);
  policySwitch.addEventListener('change', function () {
    policyStatus.textContent = '';
    updatePolicyControls();
  });
  policyForm.addEventListener('submit', function (event) {
    event.preventDefault();
    if (!policySave.disabled) requestPolicy(policySwitch.checked);
  });

  document.querySelector('.tabs').addEventListener('click', function (event) {
    var tab = event.target.closest('button.tab');
    if (!tab) return;
    view = tab.dataset.view;
    document.getElementById('view-users').hidden = view !== 'users';
    document.getElementById('view-run').hidden = view !== 'run';
    document.getElementById('view-settings').hidden = view !== 'settings';
    document.querySelectorAll('.tabs .tab').forEach(function (item) {
      var on = item === tab;
      item.classList.toggle('is-on', on);
      item.setAttribute('aria-selected', on ? 'true' : 'false');
      item.tabIndex = on ? 0 : -1;
    });
    if (view === 'run') loadStatus();
    if (view === 'settings') loadPolicy();
  });
  document.querySelector('.tabs').addEventListener('keydown', function (event) {
    if (event.key !== 'ArrowLeft' && event.key !== 'ArrowRight') return;
    var tabs = Array.from(document.querySelectorAll('.tabs .tab'));
    var index = tabs.indexOf(document.activeElement);
    if (index < 0) return;
    event.preventDefault();
    var next = tabs[(index + (event.key === 'ArrowRight' ? 1 : tabs.length - 1)) % tabs.length];
    next.focus();
    next.click();
  });
  query.addEventListener('input', draw);
  load();
  setInterval(function () {
    if (app.hidden || busy) return;
    load(true);
    if (view === 'run') loadStatus(true);
  }, 15000);
})();
</script>
</body>
</html>`;

/**
 * @param {{ secret?: string, user?: string, file?: string, accounts: { listForAdmin: Function, setDisabled: Function, deleteUser: Function, signOut: Function }, log?: Function }} options
 */
export function createAdmin(options = {}) {
  const initialPassword = typeof options.secret === 'string' ? options.secret : '';
  const configuredUser = normalizeUsername(typeof options.user === 'string' && options.user.trim() ? options.user : 'admin');
  const file = typeof options.file === 'string' ? options.file : '';
  const accounts = options.accounts;
  const log = options.log || (() => {});
  const sessions = new Map();
  const failures = new Map();
  const pwFailures = new Map();
  let creds = null;
  let warned = false;
  const dummySalt = crypto.randomBytes(16);
  let dummyHash = Buffer.alloc(32);
  const dummyReady = scryptAsync('linger-admin-dummy', dummySalt).then((key) => {
    dummyHash = key;
  });

  function rejectOff(res) {
    if (!warned && loaded === 'missing' && initialPassword && !passwordOk(initialPassword)) {
      warned = true;
      log('admin password missing or not 8 to 128 characters, admin stays off');
    }
    sendJson(res, 404, { ok: false, error: 'not_found' });
  }

  function loadFile() {
    if (!file || !fs.existsSync(file)) return 'missing';
    try {
      const parsed = JSON.parse(fs.readFileSync(file, 'utf8'));
      const username = normalizeUsername(parsed && parsed.username);
      const salt = parsed && parsed.salt;
      const passHash = parsed && parsed.passHash;
      if (!username || typeof salt !== 'string' || !/^[0-9a-f]{32}$/.test(salt) || typeof passHash !== 'string' || !/^[0-9a-f]{64}$/.test(passHash)) {
        log('admin file invalid, admin stays off');
        return 'invalid';
      }
      creds = { username, salt, passHash };
      return 'ok';
    } catch {
      log('admin file invalid, admin stays off');
      return 'invalid';
    }
  }

  function saveFile() {
    if (!file || !creds) return;
    atomicWrite(file, JSON.stringify({
      username: creds.username,
      salt: creds.salt,
      passHash: creds.passHash,
      updatedAt: Date.now(),
    }));
  }

  const loaded = loadFile();
  let ready = Promise.resolve();
  if (loaded === 'missing' && configuredUser && passwordOk(initialPassword)) {
    const salt = crypto.randomBytes(16);
    ready = scryptAsync(initialPassword, salt).then((key) => {
      creds = { username: configuredUser, salt: salt.toString('hex'), passHash: key.toString('hex') };
      saveFile();
      log('admin credentials created');
    }).catch((error) => {
      creds = null;
      log('admin save failed');
      log(error && error.message ? error.message : error);
    });
  }

  async function passwordMatches(username, password) {
    await ready;
    await dummyReady;
    const salt = creds ? Buffer.from(creds.salt, 'hex') : dummySalt;
    const expected = creds ? Buffer.from(creds.passHash, 'hex') : dummyHash;
    const got = await scryptAsync(typeof password === 'string' ? password : '', salt);
    const passOk = !!expected && got.length === expected.length && crypto.timingSafeEqual(got, expected);
    const nameOk = !!(creds && namesEqual(creds.username, normalizeUsername(username) || '\0'));
    return passOk && nameOk;
  }

  function sweepSessions() {
    const t = Date.now();
    for (const [hash, exp] of sessions) {
      if (exp <= t) sessions.delete(hash);
    }
  }

  function issueSession() {
    sweepSessions();
    const token = crypto.randomBytes(32).toString('hex');
    sessions.set(sha256(token).toString('hex'), Date.now() + SESSION_TTL_MS);
    return token;
  }

  function validSession(token) {
    if (!token || token.length > 128) return false;
    const hash = sha256(token).toString('hex');
    const exp = sessions.get(hash);
    if (!exp || exp <= Date.now()) {
      sessions.delete(hash);
      return false;
    }
    return true;
  }

  function dropSession(token) {
    if (!token) return;
    sessions.delete(sha256(token).toString('hex'));
  }

  function locked(ip) {
    const key = ip || 'unknown';
    const row = failures.get(key);
    if (!row) return false;
    if (Date.now() - row.start >= LOGIN_WINDOW_MS) {
      failures.delete(key);
      return false;
    }
    return row.count >= LOGIN_LIMIT;
  }

  function noteFail(ip) {
    const key = ip || 'unknown';
    const t = Date.now();
    let row = failures.get(key);
    if (!row || t - row.start >= LOGIN_WINDOW_MS) row = { start: t, count: 0 };
    row.count += 1;
    failures.set(key, row);
  }

  function clearFail(ip) {
    failures.delete(ip || 'unknown');
  }

  function lockedPw(ip) {
    const key = ip || 'unknown';
    const row = pwFailures.get(key);
    if (!row) return false;
    if (Date.now() - row.start >= LOGIN_WINDOW_MS) {
      pwFailures.delete(key);
      return false;
    }
    return row.count >= LOGIN_LIMIT;
  }

  function notePwFail(ip) {
    const key = ip || 'unknown';
    const t = Date.now();
    let row = pwFailures.get(key);
    if (!row || t - row.start >= LOGIN_WINDOW_MS) row = { start: t, count: 0 };
    row.count += 1;
    pwFailures.set(key, row);
  }

  function csrfOk(req) {
    return req.headers['x-linger-admin'] === '1';
  }

  function authed(req) {
    return validSession(readCookie(req, COOKIE));
  }

  async function readJson(req, res) {
    let raw;
    try {
      raw = await readBody(req, BODY_MAX);
    } catch (error) {
      if (error && error.code === 'TOO_LARGE') {
        if (!res.headersSent) sendJson(res, 413, { ok: false, error: 'body too large' });
        req.resume();
      } else if (!res.headersSent) sendJson(res, 400, { ok: false, error: 'bad json' });
      return null;
    }
    try {
      const body = raw.length ? JSON.parse(raw.toString('utf8')) : {};
      if (!body || typeof body !== 'object' || Array.isArray(body)) return {};
      return body;
    } catch {
      sendJson(res, 400, { ok: false, error: 'bad json' });
      return null;
    }
  }

  async function login(req, res, ip) {
    if (!csrfOk(req)) return sendJson(res, 403, { ok: false, error: 'forbidden' });
    const body = await readJson(req, res);
    if (!body) return;
    if (locked(ip)) return sendJson(res, 429, { ok: false, error: '尝试过于频繁，请稍后再试' });
    const username = typeof body.username === 'string' ? body.username : '';
    const password = typeof body.password === 'string' ? body.password : '';
    if (!(await passwordMatches(username, password))) {
      noteFail(ip);
      log('admin login failed');
      sendJson(res, 401, { ok: false, error: '账号或密码不正确' });
      return;
    }
    clearFail(ip);
    const token = issueSession();
    log('admin login ok');
    sendJson(res, 200, { ok: true }, { 'Set-Cookie': sessionCookie(token, wantsSecure(req), false) });
  }

  function logout(req, res) {
    if (!csrfOk(req)) return sendJson(res, 403, { ok: false, error: 'forbidden' });
    dropSession(readCookie(req, COOKIE));
    sendJson(res, 200, { ok: true }, { 'Set-Cookie': sessionCookie('', wantsSecure(req), true) });
  }

  function list(req, res) {
    if (!authed(req)) return sendJson(res, 401, { ok: false, error: 'unauthorized' });
    const presence = typeof options.presence === 'function' ? options.presence : () => ({ online: false, onlineSince: 0 });
    const rows = accounts.listForAdmin().map((user) => {
      const state = presence(user.id) || { online: false, onlineSince: 0 };
      const online = state.online === true;
      return {
        ...user,
        online,
        onlineSince: online ? Number(state.onlineSince) || 0 : 0,
        livePhones: Number(state.livePhones) || 0,
        livePhoneAt: Number(state.livePhoneAt) || 0,
      };
    });
    sendJson(res, 200, { ok: true, username: creds.username, users: rows });
  }

  function runtime(req, res) {
    if (!authed(req)) return sendJson(res, 401, { ok: false, error: 'unauthorized' });
    const read = typeof options.status === 'function' ? options.status : () => ({});
    const state = read() || {};
    const desktop = state.desktop && typeof state.desktop === 'object' ? state.desktop : null;
    const published = desktop && typeof desktop.version === 'string'
      ? {
          version: desktop.version,
          notes: typeof desktop.notes === 'string' ? desktop.notes : '',
          downloadUrl: typeof desktop.downloadUrl === 'string' && desktop.downloadUrl.startsWith('https://') ? desktop.downloadUrl : '',
        }
      : null;
    sendJson(res, 200, {
      ok: true,
      startedAt: Number(state.startedAt) || 0,
      mail: state.mail === true,
      onlineDesktops: Number(state.onlineDesktops) || 0,
      queued: Number(state.queued) || 0,
      desktop: published,
      desktopError: !published && desktop && desktop.error === 'invalid' ? 'invalid' : (!published && desktop && desktop.error === 'missing' ? 'missing' : ''),
    });
  }

  async function activationPolicy(req, res, method) {
    if (method === 'POST' && !csrfOk(req)) return sendJson(res, 403, { ok: false, error: 'forbidden' });
    if (!authed(req)) return sendJson(res, 401, { ok: false, error: 'unauthorized' });
    if (method === 'POST') {
      const body = await readJson(req, res);
      if (!body) return;
      if (!authed(req)) return sendJson(res, 401, { ok: false, error: 'unauthorized' });
      if (typeof body.requireActivationCode !== 'boolean') {
        return sendJson(res, 400, { ok: false, error: '激活码设置不合法' });
      }
      options.activationPolicy.save(body.requireActivationCode);
    }
    sendJson(res, 200, { ok: true, requireActivationCode: options.activationPolicy.required });
  }

  async function removeUser(req, res) {
    if (!csrfOk(req)) return sendJson(res, 403, { ok: false, error: 'forbidden' });
    if (!authed(req)) return sendJson(res, 401, { ok: false, error: 'unauthorized' });
    const body = await readJson(req, res);
    if (!body) return;
    if (typeof body.email !== 'string') return sendJson(res, 400, { ok: false, error: '邮箱不合法' });
    const userId = typeof accounts.idForEmail === 'function' ? accounts.idForEmail(body.email) : '';
    if (!accounts.deleteUser(body.email)) return sendJson(res, 404, { ok: false, error: '没有这个账号' });
    if (userId && options.userCommands && typeof options.userCommands.remove === 'function') {
      options.userCommands.remove(userId);
    }
    sendJson(res, 200, { ok: true });
  }

  async function signOutUser(req, res) {
    if (!csrfOk(req)) return sendJson(res, 403, { ok: false, error: 'forbidden' });
    if (!authed(req)) return sendJson(res, 401, { ok: false, error: 'unauthorized' });
    const body = await readJson(req, res);
    if (!body) return;
    if (typeof body.email !== 'string') return sendJson(res, 400, { ok: false, error: '邮箱不合法' });
    const user = accounts.signOut(body.email);
    if (!user) return sendJson(res, 404, { ok: false, error: '没有这个账号' });
    sendJson(res, 200, { ok: true, user });
  }

  async function changePassword(req, res, ip) {
    if (!csrfOk(req)) return sendJson(res, 403, { ok: false, error: 'forbidden' });
    const token = readCookie(req, COOKIE);
    if (!validSession(token)) return sendJson(res, 401, { ok: false, error: 'unauthorized' });
    const body = await readJson(req, res);
    if (!body) return;
    if (lockedPw(ip)) return sendJson(res, 429, { ok: false, error: '尝试过于频繁，请稍后再试' });
    const current = typeof body.current === 'string' ? body.current : '';
    const next = typeof body.next === 'string' ? body.next : '';
    if (!passwordOk(next)) return sendJson(res, 400, { ok: false, error: '新密码需要 8 到 128 位' });
    if (!(await passwordMatches(creds.username, current))) {
      notePwFail(ip);
      sendJson(res, 401, { ok: false, error: '当前密码不正确' });
      return;
    }
    if (current === next) return sendJson(res, 400, { ok: false, error: '新密码和当前密码一样' });
    const salt = crypto.randomBytes(16);
    const passHash = (await scryptAsync(next, salt)).toString('hex');
    const previous = creds;
    creds = { username: previous.username, salt: salt.toString('hex'), passHash };
    try {
      saveFile();
    } catch (error) {
      creds = previous;
      log('admin save failed');
      log(error && error.message ? error.message : error);
      sendJson(res, 500, { ok: false, error: '没有保存' });
      return;
    }
    const keep = sha256(token).toString('hex');
    for (const hash of [...sessions.keys()]) {
      if (hash !== keep) sessions.delete(hash);
    }
    log('admin password changed');
    sendJson(res, 200, { ok: true });
  }

  async function setDisabled(req, res) {
    if (!csrfOk(req)) return sendJson(res, 403, { ok: false, error: 'forbidden' });
    if (!authed(req)) return sendJson(res, 401, { ok: false, error: 'unauthorized' });
    const body = await readJson(req, res);
    if (!body) return;
    if (typeof body.email !== 'string' || typeof body.disabled !== 'boolean') {
      sendJson(res, 400, { ok: false, error: '邮箱或状态不合法' });
      return;
    }
    const user = accounts.setDisabled(body.email, body.disabled);
    if (!user) {
      sendJson(res, 404, { ok: false, error: '没有这个账号' });
      return;
    }
    sendJson(res, 200, { ok: true, user });
  }

  async function handle(req, res, ip) {
    try {
      await ready;
    } catch {
      rejectOff(res);
      return;
    }
    if (!creds) {
      rejectOff(res);
      return;
    }
    const url = req.url || '/';
    const q = url.indexOf('?');
    const path = q === -1 ? url : url.slice(0, q);
    const method = (req.method || 'GET').toUpperCase();
    if (method === 'GET' && (path === '/_admin' || path === '/_admin/')) {
      sendHtml(res, PAGE_HTML);
      return;
    }
    if (method === 'POST' && path === '/_admin/login') return login(req, res, ip || '');
    if (method === 'POST' && path === '/_admin/logout') return logout(req, res);
    if (method === 'GET' && path === '/_admin/api/users') return list(req, res);
    if (method === 'GET' && path === '/_admin/api/status') return runtime(req, res);
    if (path === '/_admin/api/activation-policy' && (method === 'GET' || method === 'POST')) {
      return activationPolicy(req, res, method);
    }
    if (method === 'POST' && path === '/_admin/api/password') return changePassword(req, res, ip || '');
    if (method === 'POST' && path === '/_admin/api/users/disabled') return setDisabled(req, res);
    if (method === 'POST' && path === '/_admin/api/users/delete') return removeUser(req, res);
    if (method === 'POST' && path === '/_admin/api/users/sign-out') return signOutUser(req, res);
    sendJson(res, 404, { ok: false, error: 'not_found' });
  }

  return { handle };
}
