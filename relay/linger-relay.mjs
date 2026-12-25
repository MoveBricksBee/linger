// Linger 远程中继：按账号把手机的 HTTP 请求交给主动出站长轮询的桌面 Linger，
// 再把桌面的答复（普通响应或 SSE 帧）写回手机。不打印请求行，不把邮箱写进日志。
//
//   手机 ──HTTPS(nginx)──▶ 本进程(127.0.0.1:7803) ◀──长轮询── 桌面 Linger
//     · /_account/* 由本进程处理（注册、登录、找回）
//     · /_admin 是注册用户后台；初始口令 LINGER_ADMIN_SECRET 不是 8 到 128 位、且没有 admin.json 时整段返回 404
//     · /_relay/* 只认该账号的桌面会话（Authorization: Bearer）
//     · /api/* 必须带该账号的手机会话 s，转发前改写成 relayAuth=1
//     · / 与 /index.html 是官网（带 ?k= 或 ?session= 时使用统一手机页）
//     · /phone/ 与手机静态资源使用中继统一版本，不依赖任意在线桌面的内嵌页面
//     · 这个账号 40 秒没有 pull → 只关掉它自己的手机 SSE，并给它的 /api/* 返回 503
//
// RELAY_SECRET 仍是进程启动条件，不再当作桌面或手机的凭证。
// Node ≥ 18，零依赖。作为进程跑：RELAY_SECRET=… node linger-relay.mjs

import http from 'node:http';
import https from 'node:https';
import fs from 'node:fs';
import path from 'node:path';
import crypto from 'node:crypto';
import { deviceLane, laneIdentity, deviceList, selectDevice } from './device-routing.mjs';
import { fileURLToPath } from 'node:url';
import { createAccounts } from './accounts.mjs';
import { createUserCommands } from './user-commands.mjs';
import { createActivationPolicy, createAdmin } from './admin.mjs';
import { homePageHtml } from './home.mjs';
import { homeLocaleForPath } from './home-locales.mjs';
import { loadPhoneShell } from './phone-shell.mjs';
import { sendMailFromEnv } from './smtp.mjs';

const MiB = 1024 * 1024;
const BODY_RANGE_BYTES = 256 * 1024;

export const DEFAULTS = Object.freeze({
  host: '127.0.0.1',
  port: 7803,
  secret: '',
  tlsCert: '',
  tlsKey: '',
  // 桌面一次 pull 最多挂多久；必须小于桌面侧 reqwest 的读超时（35s）与 nginx 的 proxy_read_timeout。
  pullWaitMs: 25_000,
  // 手机请求交给桌面后等答复的上限，超过给手机 504。
  desktopTimeoutMs: 30_000,
  // A desktop fetching a large body can keep pulling other requests in parallel.
  bodyTransferTimeoutMs: 120_000,
  // 这么久没有 pull 就当这一个账号的桌面离线。
  offlineAfterMs: 40_000,
  offlineTickMs: 5_000,
  queueMax: 256,
  publicBodyMax: 1 * MiB,
  // POST /api/reply 和 POST /api/compose 带图：8 张 × 12MB base64，再留 1MB。其它公开路径仍是 1MB。
  replyBodyMax: 97 * MiB,
  relayBodyMax: 32 * MiB,
  // Separate public assets, authenticated reads, receipt polls, messages and actions.
  // Loading/reconnecting the phone must never consume its send allowance.
  rateLimitPerMin: 120,
  // 桌面端「检查更新」读这份 JSON；默认与 linger-relay.mjs 同目录。
  desktopVersionFile: '',
  // 注册用户后台。口令不是 8 到 128 位、且没有账号文件时 /_admin 返回 404。
  adminSecret: '',
  adminUser: 'admin',
  adminFile: '',
  log: (...args) => console.error('[relay]', ...args),
});

const DESKTOP_VERSION_PATH = '/desktop/version.json';

function sendCorsJson(res, status, body) {
  const text = typeof body === 'string' ? body : JSON.stringify(body);
  res.writeHead(status, {
    'Content-Type': 'application/json; charset=utf-8',
    'Content-Length': Buffer.byteLength(text),
    'Cache-Control': 'no-store',
    'Access-Control-Allow-Origin': '*',
    'Access-Control-Allow-Methods': 'GET, OPTIONS',
    'Access-Control-Allow-Headers': 'Content-Type',
  });
  res.end(text);
}

const ANON_STATIC = new Set([
  '/',
  '/index.html',
  '/app.js',
  '/automation.js',
  '/automation.css',
  '/instructions.js',
  '/instructions.css',
  '/app.css',
  '/workflows.js',
  '/workflows.css',
  '/dev-teams.js',
  '/dev-teams.css',
  '/autonomous.js',
  '/autonomous.css',
  '/session-autonomy.js',
  '/session-autonomy.css',
  '/session-handoff.js',
  '/session-handoff.css',
  '/mirror-history.js',
  '/artifacts.js',
  '/artifacts.css',
  '/push.js',
  '/sw.js',
  '/manifest.webmanifest',
  '/icon.png',
  '/qrcodegen.js',
  '/markdown-it.umd.min.js',
  '/format-assets/linger-format.css',
  '/format-assets/linger-format.js',
  '/format-assets/linger-interactions.css',
  '/format-assets/linger-interactions.js',
  '/format-assets/linger-chatgpt-mirror.js',
]);

const OFFLINE_PAGE = `<!doctype html><html lang="zh-CN"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1"><title>Linger · 桌面离线</title>
<style>body{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;background:#0b0f1a;color:#e8ecf8;font:15px/1.7 -apple-system,"PingFang SC","Microsoft YaHei",sans-serif}
.c{text-align:center;padding:32px}.h{font-size:19px;margin-bottom:6px}.s{color:#8b94ad;font-size:13px}</style></head>
<body><div class="c"><div class="h">桌面 Linger 不在线</div><div class="s">电脑上的 Linger 没有连到中继。5 秒后自动重试。</div></div>
<script>setTimeout(function(){location.reload()},5000)</script></body></html>`;

function sendJson(res, status, body) {
  const text = JSON.stringify(body);
  res.writeHead(status, {
    'Content-Type': 'application/json',
    'Content-Length': Buffer.byteLength(text),
    'Cache-Control': 'no-store',
  });
  res.end(text);
}

function sendHtml(res, status, html) {
  res.writeHead(status, {
    'Content-Type': 'text/html; charset=utf-8',
    'Content-Length': Buffer.byteLength(html),
    'Cache-Control': 'no-store',
  });
  res.end(html);
}

class BodyTooLarge extends Error {}

function readBody(req, max) {
  return new Promise((resolve, reject) => {
    const declared = Number(req.headers['content-length'] || 0);
    if (declared > max) {
      reject(new BodyTooLarge());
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
        reject(new BodyTooLarge());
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

function rejectTooLarge(req, res) {
  if (!res.headersSent) {
    const text = JSON.stringify({ ok: false, error: 'body too large' });
    res.writeHead(413, {
      'Content-Type': 'application/json',
      'Content-Length': Buffer.byteLength(text),
    });
    res.end(text);
  }
  const giveUp = setTimeout(() => req.destroy(), 5_000);
  giveUp.unref?.();
  req.on('end', () => clearTimeout(giveUp));
  req.on('close', () => clearTimeout(giveUp));
  req.resume();
}

function isLoopback(address) {
  return address === '127.0.0.1' || address === '::1' || address === '::ffff:127.0.0.1';
}

function clientIp(req) {
  const remote = req.socket.remoteAddress || '';
  if (isLoopback(remote)) {
    const real = req.headers['x-real-ip'];
    if (typeof real === 'string' && real.trim()) return real.trim();
    const fwd = req.headers['x-forwarded-for'];
    if (typeof fwd === 'string' && fwd.trim()) return fwd.split(',')[0].trim();
  }
  return remote;
}

function splitTarget(url) {
  const q = url.indexOf('?');
  return q === -1 ? { path: url, query: '' } : { path: url.slice(0, q), query: url.slice(q + 1) };
}

function queryParam(query, name) {
  if (!query) return '';
  for (const part of query.split('&')) {
    if (!part) continue;
    const eq = part.indexOf('=');
    const rawKey = eq === -1 ? part : part.slice(0, eq);
    let key = rawKey;
    try { key = decodeURIComponent(rawKey.replace(/\+/g, ' ')); } catch { /* 保留原文 */ }
    if (key !== name) continue;
    const rawVal = eq === -1 ? '' : part.slice(eq + 1);
    try { return decodeURIComponent(rawVal.replace(/\+/g, ' ')); } catch { return rawVal; }
  }
  return '';
}

/// 丢掉客户端自带的 k、s、relayAuth。API 再由中继自己补上 relayAuth=1。其它参数保持原顺序。
function rewriteQuery(query, injectRelayAuth) {
  const kept = [];
  for (const part of (query ? query.split('&') : [])) {
    if (!part) continue;
    const rawKey = part.split('=')[0];
    let key = rawKey;
    try { key = decodeURIComponent(rawKey.replace(/\+/g, ' ')); } catch { /* 保留原文 */ }
    if (key === 'k' || key === 's' || key === 'relayAuth') continue;
    kept.push(part);
  }
  if (injectRelayAuth) kept.push('relayAuth=1');
  return kept.join('&');
}

export function createRelay(options = {}) {
  const cfg = { ...DEFAULTS, ...options };
  const phoneShell = loadPhoneShell(options.phoneShellDir);
  if (!cfg.secret) throw new Error('RELAY_SECRET is required');

  const lanes = new Map();
  const identityWarnings = new Map();
  const identityProbes = new Map();
  const inflight = new Map();
  const streams = new Map();
  const buckets = new Map();
  const sockets = new Set();
  const kickBridge = { fn: () => {} };

  // 后台「手机 N 台」只计当前还连着的手机会话。同一条登录开着多个页面仍是一台。
  function livePhones(userId) {
    const keys = new Set();
    let at = 0;
    const consider = (entry) => {
      if (!entry || laneIdentity(entry.userId).userId !== userId || entry.phoneGone || !entry.phoneKey) return;
      keys.add(entry.phoneKey);
      if (entry.touchedAt > at) at = entry.touchedAt;
    };
    for (const [key,item] of lanes) if (laneIdentity(key).userId===userId) for (const entry of item.pending) consider(entry);
    for (const entry of inflight.values()) consider(entry);
    for (const entry of streams.values()) consider(entry);
    return { count: keys.size, at: keys.size ? at : 0 };
  }

  const accountFile = options.accountFile || '';
  const dataFile = accountFile || cfg.adminFile;
  const activationPolicy = createActivationPolicy(
    dataFile ? path.join(path.dirname(dataFile), 'activation-policy.json') : '',
    cfg.log,
  );
  const accounts = createAccounts({
    file: accountFile,
    sendMail: options.sendMail,
    log: cfg.log,
    exposeCaptcha: options.exposeCaptcha === true,
    onKickDesktop: (userId, deviceId) => kickBridge.fn(userId, deviceId),
  });
  const userCommands = createUserCommands({
    file: options.commandFile || (accountFile ? path.join(path.dirname(accountFile), 'user-commands.json') : ''),
    accounts,
    log: cfg.log,
  });

  const startedAt = Date.now();
  const desktopVersionFile = cfg.desktopVersionFile
    || path.join(path.dirname(fileURLToPath(import.meta.url)), 'desktop-version.json');

  function desktopForAdmin() {
    let raw;
    try {
      raw = fs.readFileSync(desktopVersionFile, 'utf8');
    } catch {
      return { error: 'missing' };
    }
    let parsed;
    try {
      parsed = JSON.parse(raw);
    } catch {
      return { error: 'invalid' };
    }
    if (!parsed || typeof parsed.version !== 'string' || !parsed.version) return { error: 'invalid' };
    const files = Array.isArray(parsed.files) ? parsed.files : [];
    const win = files.find((file) => file && file.type === 'windows' && typeof file.download_url === 'string');
    const downloadUrl = win && win.download_url.startsWith('https://') ? win.download_url : '';
    const notes = typeof parsed.release_notes === 'string' ? parsed.release_notes.slice(0, 500) : '';
    return { version: parsed.version, notes, downloadUrl };
  }

  const admin = createAdmin({
    secret: cfg.adminSecret,
    user: cfg.adminUser,
    file: cfg.adminFile,
    accounts,
    userCommands,
    activationPolicy,
    log: cfg.log,
    presence(userId) {
      const live = livePhones(userId);
      const item = [...lanes].filter(([key,item])=>laneIdentity(key).userId===userId&&laneOnline(item)).map(([,item])=>item).sort((a,b)=>b.lastPullAt-a.lastPullAt)[0];
      const desktopOnline = !!(item && Date.now() - item.lastPullAt < cfg.offlineAfterMs);
      return {
        online: desktopOnline,
        onlineSince: desktopOnline ? (item.onlineSince || item.lastPullAt) : 0,
        livePhones: live.count,
        livePhoneAt: live.at,
      };
    },
    status() {
      let onlineDesktops = 0;
      for (const item of lanes.values()) if (laneOnline(item)) onlineDesktops += 1;
      return {
        startedAt,
        mail: typeof options.sendMail === 'function',
        onlineDesktops,
        queued: queueDepth(),
        desktop: desktopForAdmin(),
      };
    },
  });

  function handleDesktopVersion(req, res) {
    const { path: reqPath } = splitTarget(req.url || '/');
    if (reqPath !== DESKTOP_VERSION_PATH) return false;
    const method = (req.method || 'GET').toUpperCase();
    if (method === 'OPTIONS') {
      sendCorsJson(res, 204, '');
      return true;
    }
    if (method !== 'GET') {
      sendCorsJson(res, 405, { ok: false, error: 'method_not_allowed' });
      return true;
    }
    let raw;
    try {
      raw = fs.readFileSync(desktopVersionFile, 'utf8');
    } catch (e) {
      cfg.log('desktop version missing:', desktopVersionFile, e && e.message ? e.message : e);
      sendCorsJson(res, 503, { ok: false, error: 'version_unavailable' });
      return true;
    }
    let parsed;
    try {
      parsed = JSON.parse(raw);
    } catch (e) {
      cfg.log('desktop version invalid json:', e && e.message ? e.message : e);
      sendCorsJson(res, 500, { ok: false, error: 'version_invalid' });
      return true;
    }
    if (!parsed || typeof parsed.version !== 'string' || !parsed.version) {
      sendCorsJson(res, 500, { ok: false, error: 'version_invalid' });
      return true;
    }
    sendCorsJson(res, 200, parsed);
    return true;
  }

  const now = () => Date.now();

  function lane(userId) {
    let item = lanes.get(userId);
    if (!item) {
      item = { pending: [], pullWaiters: [], lastPullAt: 0, wasOnline: false, onlineSince: 0 };
      lanes.set(userId, item);
    }
    return item;
  }

  function laneOnline(item) {
    return now() - item.lastPullAt < cfg.offlineAfterMs;
  }

  function anyOnlineLane() {
    let best = null;
    let bestId = '';
    for (const [userId, item] of lanes) {
      if (!laneOnline(item)) continue;
      if (!best || item.lastPullAt > best.lastPullAt) {
        best = item;
        bestId = userId;
      }
    }
    return best ? { userId: bestId, lane: best } : null;
  }

  // Static files are public, but must come from one desktop version. This
  // signed selector grants no API access; phone API auth still requires s=.
  function rememberAssetLane(res, userId) {
    const owner = Buffer.from(userId, 'utf8').toString('base64url');
    const mac = crypto.createHmac('sha256', cfg.secret).update('asset-lane:' + owner).digest('base64url');
    res.setHeader('Set-Cookie', `linger_asset_lane=${owner}.${mac}; Path=/; Max-Age=2592000; HttpOnly; Secure; SameSite=Lax`);
  }

  function assetLane(req) {
    const pair = String(req.headers.cookie || '').split(';').map(value => value.trim())
      .find(value => value.startsWith('linger_asset_lane='));
    if (!pair || pair.length > 1024) return null;
    const parts = pair.slice('linger_asset_lane='.length).split('.');
    if (parts.length !== 2 || !parts.every(value => /^[A-Za-z0-9_-]+$/.test(value))) return null;
    const mac = crypto.createHmac('sha256', cfg.secret).update('asset-lane:' + parts[0]).digest('base64url');
    if (parts[1].length !== mac.length || !crypto.timingSafeEqual(Buffer.from(parts[1]), Buffer.from(mac))) return null;
    const userId = Buffer.from(parts[0], 'base64url').toString('utf8');
    const item = lanes.get(userId);
    return item && laneOnline(item) ? { userId, lane: item } : null;
  }

  function rateLimited(key, multiplier = 1) {
    const t = now();
    let b = buckets.get(key);
    if (!b || t - b.windowStart >= 60_000) {
      b = { windowStart: t, count: 0 };
      buckets.set(key, b);
    }
    b.count += 1;
    if (buckets.size > 10_000) {
      for (const [k, v] of buckets) if (t - v.windowStart >= 60_000) buckets.delete(k);
    }
    return b.count > cfg.rateLimitPerMin * multiplier ? Math.max(1, Math.ceil((60_000 - (t - b.windowStart)) / 1000)) : 0;
  }

  function rejectRateLimit(res, retryAfterSec) {
    res.setHeader('Retry-After', String(retryAfterSec));
    sendJson(res, 429, { ok: false, code: 'relay_rate_limited',
      error: `请求过于频繁，请 ${retryAfterSec} 秒后重试`, retryAfterMs: retryAfterSec * 1000 });
  }

  function queueDepth() {
    let n = inflight.size;
    for (const item of lanes.values()) n += item.pending.length;
    return n;
  }

  function newEntry(req, body, res, userId, query) {
    const { path } = splitTarget(req.url || '/');
    const entry = {
      id: crypto.randomUUID(),
      userId,
      method: req.method || 'GET',
      path,
      query,
      body: Buffer.isBuffer(body) ? body : Buffer.from(body),
      rangedBody: false,
      res,
      phoneGone: false,
      answered: false,
      streaming: false,
      timer: null,
      phoneKey: '',
      touchedAt: 0,
    };
    res.on('close', () => {
      if (!res.writableFinished) {
        entry.phoneGone = true;
        entry.body = null;
        removePending(entry);
        streams.delete(entry.id);
      }
    });
    return entry;
  }

  function removePending(entry) {
    const item = lanes.get(entry.userId);
    if (!item) return;
    const i = item.pending.indexOf(entry);
    if (i !== -1) item.pending.splice(i, 1);
  }

  function failEntry(entry, status, error) {
    if (entry.timer) clearTimeout(entry.timer);
    entry.timer = null;
    inflight.delete(entry.id);
    removePending(entry);
    if (entry.answered || entry.phoneGone) return;
    entry.answered = true;
    if (entry.streaming) entry.res.end();
    else sendJson(entry.res, status, { ok: false, error });
  }

  function armDesktopTimeout(entry, ms) {
    clearTimeout(entry.timer);
    entry.timer = setTimeout(() => failEntry(entry, 504, 'desktop did not answer'), ms);
    entry.timer.unref?.();
  }

  function brochureOptions() {
    let version = '';
    let files = [];
    try {
      const parsed = JSON.parse(fs.readFileSync(desktopVersionFile, 'utf8'));
      if (parsed && typeof parsed.version === 'string') version = parsed.version;
      if (Array.isArray(parsed && parsed.files)) files = parsed.files;
    } catch {
      /* 没有版本文件时官网仍可打开，下载按钮改去版本接口。 */
    }
    return { version, files };
  }

  function enqueue(userId, req, body, res, query, pathOverride, phoneToken) {
    if (queueDepth() >= cfg.queueMax) {
      sendJson(res, 503, { ok: false, error: 'relay busy' });
      return;
    }
    const entry = newEntry(req, body, res, userId, query);
    if (typeof phoneToken === 'string' && phoneToken) {
      entry.phoneKey = crypto.createHash('sha256').update(phoneToken, 'utf8').digest('hex');
      entry.touchedAt = Date.now();
    }
    if (typeof pathOverride === 'string' && pathOverride) entry.path = pathOverride;
    armDesktopTimeout(entry, cfg.desktopTimeoutMs);
    lane(userId).pending.push(entry);
    flushToWaiter(userId);
  }

  async function handlePublic(req, res) {
    const { path, query } = splitTarget(req.url || '/');
    if (path === '/pair' || path.startsWith('/pair/')) {
      sendJson(res, 404, { ok: false, error: 'not_found' });
      return;
    }
    const isApi = path === '/api' || path.startsWith('/api/');
    const method = req.method || 'GET';
    const phone = isApi ? accounts.authorizePhone(queryParam(query, 's')) : null;
    // Keep an IP budget for anonymous traffic. Authenticated API budgets belong
    // to an account, so other users behind the same NAT cannot exhaust them.
    let budget = (isApi ? 'anonymous-api:' : 'public:') + clientIp(req);
    if (phone) {
      const backgroundPost = method === 'POST' && ['/api/view', '/api/visibility', '/api/mirror/get', '/api/mirror/subscribe', '/api/mirror/unsubscribe'].includes(path);
      // Draft presence and automation updates can burst while typing. They
      // must never exhaust the allowance for an actual question or first send.
      const messagePost = method === 'POST' && (path === '/api/reply' || path === '/api/compose');
      const kind = path==='/api/secure' ? 'secure' : messagePost ? 'messages' : method === 'GET' && path === '/api/reply-status' ? 'receipts'
        : method === 'GET' || method === 'HEAD' || backgroundPost ? 'reads' : 'actions';
      budget = 'account:' + phone.userId + ':' + kind;
    }
    const retry = rateLimited(budget,phone&&path==='/api/secure'?4:1);
    if (retry) { rejectRateLimit(res, retry); return; }
    const homeLocale = method === 'GET' ? homeLocaleForPath(path) : undefined;
    const directApp = homeLocale && (queryParam(query, 'k') || queryParam(query, 'session'));
    const isPhoneShell = method === 'GET' && (path === '/phone' || path === '/phone/');
    if (homeLocale && !directApp) {
      sendHtml(res, 200, homePageHtml({ ...brochureOptions(), locale: homeLocale }));
      return;
    }
    const shellResource = method === 'GET' && phoneShell.resources.get(isPhoneShell || directApp ? '/index.html' : path);
    if (shellResource && (isPhoneShell || directApp || path !== '/' && path !== '/index.html')) {
      const isDocument = isPhoneShell || directApp;
      res.setHeader('Content-Type', shellResource.type);
      res.setHeader('Cache-Control', isDocument ? 'no-store' : 'no-cache');
      if (!isDocument) res.setHeader('ETag', shellResource.etag);
      res.setHeader('X-Linger-Phone-Version', phoneShell.version);
      if (path === '/sw.js') res.setHeader('Service-Worker-Allowed', '/');
      if (!isDocument && req.headers['if-none-match'] === shellResource.etag) { res.writeHead(304); res.end(); }
      else { res.writeHead(200); res.end(shellResource.bytes); }
      return;
    }
    const isStatic = method === 'GET' && ANON_STATIC.has(path);
    if (!isApi && !isStatic && !isPhoneShell) {
      sendJson(res, 404, { ok: false, error: 'not_found' });
      return;
    }
    const bodyMax = req.method === 'POST' && (path === '/api/reply' || path === '/api/compose' || path === '/api/session-autonomy' || path === '/api/secure')
      ? cfg.replyBodyMax
      : cfg.publicBodyMax;
    let body;
    try {
      body = await readBody(req, bodyMax);
    } catch (e) {
      if (e instanceof BodyTooLarge) rejectTooLarge(req, res);
      return;
    }
    if (isApi) {
      if (!phone) {
        sendJson(res, 401, { ok: false, error: 'unauthorized' });
        return;
      }
      if (path==='/api/devices' && method==='GET') { sendJson(res,200,{ok:true,devices:deviceList(lanes,phone.userId,now(),cfg.offlineAfterMs)}); return; }
      const selected=selectDevice(lanes,phone.userId,queryParam(query,'device'),now(),cfg.offlineAfterMs);
      if (selected.error) {
        sendJson(res, selected.error==='device_selection_required'?409:503, { ok: false, error: selected.error, devices:selected.devices });
        return;
      }
      rememberAssetLane(res, selected.key);
      enqueue(selected.key, req, body, res, rewriteQuery(query, true), '', queryParam(query, 's'));
      return;
    }
    const target = assetLane(req) || anyOnlineLane();
    if (!target) {
      if (path === '/' || path === '/index.html') {
        sendHtml(res, 200, homePageHtml(brochureOptions()));
        return;
      }
      sendHtml(res, 503, OFFLINE_PAGE);
      return;
    }
    if (isPhoneShell || directApp) rememberAssetLane(res, target.userId);
    enqueue(target.userId, req, body, res, rewriteQuery(query, false), isPhoneShell ? '/' : '');
  }

  function takePending(userId, bodyRanges) {
    const item = lane(userId);
    const batch = item.pending.splice(0, item.pending.length);
    const out = [];
    let inlineBytes = 0;
    for (const entry of batch) {
      if (entry.phoneGone) continue;
      inflight.set(entry.id, entry);
      const item = { id: entry.id, method: entry.method, path: entry.path, query: entry.query };
      if (bodyRanges && inlineBytes + entry.body.length > BODY_RANGE_BYTES) {
        entry.rangedBody = true;
        item.bodyBytes = entry.body.length;
        armDesktopTimeout(entry, Math.max(cfg.desktopTimeoutMs, cfg.bodyTransferTimeoutMs));
      } else {
        item.body = entry.body.toString('utf8');
        inlineBytes += entry.body.length;
      }
      out.push(item);
    }
    return out;
  }

  function flushToWaiter(userId) {
    const item = lane(userId);
    if (item.pending.length === 0 || item.pullWaiters.length === 0) return;
    const waiter = item.pullWaiters.shift();
    clearTimeout(waiter.timer);
    sendJson(waiter.res, 200, { requests: takePending(userId, waiter.bodyRanges) });
  }

  function notePull(userId) {
    const item = lane(userId);
    item.lastPullAt = now();
    item.kickGraceUntil = 0;
    if (!item.wasOnline) {
      item.wasOnline = true;
      item.onlineSince = item.lastPullAt;
      cfg.log('desktop online');
    }
  }

  function desktopAuth(req) {
    const header = req.headers.authorization;
    if (typeof header !== 'string' || !header.startsWith('Bearer ')) return {};
    const token = header.slice(7).trim();
    if (!token) return {};
    return { token, auth: accounts.authorizeDesktop(token) };
  }

  function handlePull(res, userId, bodyRanges) {
    notePull(userId);
    const item = lane(userId);
    if (cfg.probeConnectionOnPull && !item.identityProbed) {
      item.identityProbed = true;
      const id = 'identity-probe-' + crypto.randomUUID();
      identityProbes.set(id, userId);
      if (identityProbes.size > 512) identityProbes.delete(identityProbes.keys().next().value);
      sendJson(res, 200, { requests: [{ id, method: 'GET', path: '/api/connection', query: 'relayAuth=1', body: '' }, ...takePending(userId, bodyRanges)] });
      return;
    }
    if (item.pending.length > 0) {
      sendJson(res, 200, { requests: takePending(userId, bodyRanges) });
      return;
    }
    const waiter = { res, bodyRanges, timer: null };
    waiter.timer = setTimeout(() => {
      const i = item.pullWaiters.indexOf(waiter);
      if (i !== -1) item.pullWaiters.splice(i, 1);
      if (!res.headersSent) sendJson(res, 200, { requests: [] });
    }, cfg.pullWaitMs);
    waiter.timer.unref?.();
    item.pullWaiters.push(waiter);
    res.on('close', () => {
      const i = item.pullWaiters.indexOf(waiter);
      if (i !== -1) {
        item.pullWaiters.splice(i, 1);
        clearTimeout(waiter.timer);
      }
    });
  }

  function handleBodyRange(req, res, userId, id) {
    const entry = inflight.get(id);
    if (!entry?.rangedBody || entry.userId !== userId) {
      sendJson(res, 404, { ok: false, error: 'unknown request id' });
      return;
    }
    if (entry.phoneGone) { sendJson(res, 410, { ok: false, error: 'phone disconnected' }); return; }
    const size = entry.body.length;
    const match = /^bytes=(\d+)-(\d+)$/.exec(req.headers.range || '');
    const start = Number(match?.[1]), end = Number(match?.[2]);
    if (!Number.isSafeInteger(start) || !Number.isSafeInteger(end) || start > end || end >= size || end - start >= BODY_RANGE_BYTES) {
      res.setHeader('Content-Range', 'bytes */' + size);
      sendJson(res, 416, { ok: false, error: 'invalid body range' });
      return;
    }
    res.writeHead(206, {
      'Content-Type': 'application/octet-stream', 'Cache-Control': 'no-store',
      'Content-Length': end - start + 1, 'Content-Range': `bytes ${start}-${end}/${size}`,
    });
    res.end(entry.body.subarray(start, end + 1));
  }

  function verifiedConnectionMetadata(metadata, owner) {
    owner=laneIdentity(owner).userId;
    if (!metadata || typeof metadata !== 'object' || Array.isArray(metadata)) return metadata;
    const missingIdentity = metadata.userId == null || metadata.userId === '';
    const guarded = metadata.ok === true && typeof metadata.workspaceId === 'string' && !!metadata.workspaceId
      && Number.isSafeInteger(metadata.generation) && metadata.generation > 0
      && Array.isArray(metadata.capabilities) && metadata.capabilities.includes('workspace-guard-v1');
    return missingIdentity && guarded
      ? { ...metadata, desktopUserId: metadata.userId ?? null, userId: owner, identitySource: 'authenticated-relay' }
      : metadata;
  }

  function handleRespond(payload, res, userId) {
    const probeOwner = identityProbes.get(payload.id);
    if (probeOwner) {
      if (probeOwner !== userId) { sendJson(res, 404, { ok: false, error: 'unknown request id' }); return; }
      identityProbes.delete(payload.id);
      let metadata = {};
      try { const parsed = JSON.parse(typeof payload.bodyB64 === 'string' ? Buffer.from(payload.bodyB64, 'base64').toString('utf8') : payload.body || '{}'); if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) metadata = parsed; } catch {}
      const fingerprint = value => typeof value === 'string' && value ? crypto.createHash('sha256').update(value).digest('hex').slice(0, 12) : null;
      const effective = verifiedConnectionMetadata(metadata, userId);
      const principal=laneIdentity(userId).userId;
      cfg.log('desktop_connection_identity', JSON.stringify({ owner: fingerprint(principal), reported: fingerprint(metadata.userId), effective: fingerprint(effective.userId), workspace: fingerprint(metadata.workspaceId), status: Number(payload.status) || 200, matches: metadata.userId === principal, effectiveMatches: effective.userId === principal, generation: typeof metadata.generation === 'number' ? metadata.generation : null, guarded: Array.isArray(metadata.capabilities) && metadata.capabilities.includes('workspace-guard-v1') }));
      sendJson(res, 200, { ok: true }); return;
    }
    const entry = inflight.get(payload.id);
    if (entry && entry.userId !== userId) {
      sendJson(res, 404, { ok: false, error: 'unknown request id' });
      return;
    }
    if (!entry) {
      sendJson(res, 404, { ok: false, error: 'unknown request id' });
      return;
    }
    inflight.delete(entry.id);
    if (entry.timer) clearTimeout(entry.timer);
    if (entry.phoneGone) {
      sendJson(res, 410, { ok: false, error: 'phone gone' });
      return;
    }
    const status = Number(payload.status) || 200;
    const contentType = typeof payload.contentType === 'string' ? payload.contentType : 'application/octet-stream';
    let bytes = typeof payload.bodyB64 === 'string'
      ? Buffer.from(payload.bodyB64, 'base64')
      : Buffer.from(typeof payload.body === 'string' ? payload.body : '', 'utf8');
    if (entry.path === '/api/connection' && status === 200) {
      try {
        const metadata = JSON.parse(bytes.toString('utf8'));
        // A migrated desktop can enforce workspace/generation before its local
        // profile has a userId. Both this responder and the phone were already
        // authenticated as entry.userId. Restore only that missing field from
        // the verified transport; a non-empty conflicting identity stays intact
        // and is rejected by the phone's normal equality check.
        const verified = verifiedConnectionMetadata(metadata, entry.userId);
        const recovered = verified !== metadata;
        if (recovered) bytes = Buffer.from(JSON.stringify(verified), 'utf8');
        const principal=laneIdentity(entry.userId).userId;
        if (metadata.userId !== principal && now() - (identityWarnings.get(entry.userId) || 0) > 60_000) {
          identityWarnings.set(entry.userId, now());
          if (identityWarnings.size > 512) identityWarnings.delete(identityWarnings.keys().next().value);
          const fingerprint = value => typeof value === 'string' && value ? crypto.createHash('sha256').update(value).digest('hex').slice(0, 12) : null;
          cfg.log(recovered ? 'connection_identity_recovered' : 'connection_identity_mismatch', JSON.stringify({ owner: fingerprint(principal), reported: fingerprint(metadata.userId), workspace: fingerprint(metadata.workspaceId), generation: metadata.generation ?? null }));
        }
      } catch { /* Invalid metadata remains visible to the normal client error path. */ }
    }
    entry.answered = true;
    entry.res.writeHead(status, {
      'Content-Type': contentType,
      'Content-Length': bytes.length,
      'Cache-Control': 'no-store',
      ...(entry.path==='/api/connection'?{'X-Linger-Device':laneIdentity(entry.userId).deviceId||'legacy'}:{}),
    });
    entry.res.end(bytes);
    sendJson(res, 200, { ok: true });
  }

  function handleStream(payload, res, userId) {
    const entry = inflight.get(payload.id);
    if (!entry || entry.userId !== userId) {
      sendJson(res, 404, { ok: false, error: 'unknown request id' });
      return;
    }
    inflight.delete(entry.id);
    if (entry.timer) clearTimeout(entry.timer);
    entry.timer = null;
    if (entry.phoneGone) {
      sendJson(res, 410, { ok: false, error: 'phone gone' });
      return;
    }
    entry.streaming = true;
    entry.res.writeHead(200, {
      'Content-Type': 'text/event-stream',
      'Cache-Control': 'no-cache',
      Connection: 'keep-alive',
      'X-Accel-Buffering': 'no',
    });
    entry.res.flushHeaders?.();
    streams.set(entry.id, entry);
    sendJson(res, 200, { ok: true });
  }

  function handleFrames(payload, res, userId) {
    const entry = streams.get(payload.id);
    if (entry && entry.userId !== userId) {
      sendJson(res, 404, { ok: false, error: 'unknown request id' });
      return;
    }
    if (!entry || entry.phoneGone) {
      if (entry) streams.delete(entry.id);
      sendJson(res, 410, { ok: false, error: 'phone gone' });
      return;
    }
    entry.touchedAt = Date.now();
    const frames = Array.isArray(payload.frames) ? payload.frames : [];
    for (const frame of frames) {
      if (typeof frame === 'string') entry.res.write(frame);
    }
    sendJson(res, 200, { ok: true });
  }

  function handleEnd(payload, res, userId) {
    const entry = streams.get(payload.id);
    if (entry && entry.userId !== userId) {
      sendJson(res, 404, { ok: false, error: 'unknown request id' });
      return;
    }
    if (entry) {
      streams.delete(entry.id);
      entry.answered = true;
      entry.res.end();
    }
    sendJson(res, 200, { ok: true });
  }

  function kickDesktop(userId, deviceId) {
    if (deviceId===undefined) { for (const key of [...lanes.keys()]) if (laneIdentity(key).userId===userId) kickDesktop(userId,laneIdentity(key).deviceId); return; }
    userId=deviceLane(userId,deviceId);
    const item = lanes.get(userId);
    if (!item) return;
    for (const waiter of [...item.pullWaiters]) {
      clearTimeout(waiter.timer);
      if (!waiter.res.headersSent) sendJson(waiter.res, 200, { kicked: true, requests: [] });
    }
    item.pullWaiters = [];
    item.lastPullAt = 0;
    item.wasOnline = false;
    item.onlineSince = 0;
    // 后台马上算离线。排队请求留给下一次拉取，满 offlineAfterMs 才由清扫失败。
    item.kickGraceUntil = now() + cfg.offlineAfterMs;
    for (const entry of [...streams.values()]) {
      if (entry.userId !== userId) continue;
      streams.delete(entry.id);
      entry.answered = true;
      if (!entry.res.writableEnded) entry.res.end();
    }
  }
  kickBridge.fn = kickDesktop;

  async function handleRelay(req, res) {
    const { path, query } = splitTarget(req.url || '/');
    if (path === '/_relay/activation-policy') {
      if (req.method !== 'GET') {
        res.setHeader('Allow', 'GET');
        return sendJson(res, 405, { ok: false, error: 'method_not_allowed' });
      }
      const required = activationPolicy.required;
      return required === null
        ? sendJson(res, 503, { ok: false, error: 'activation_policy_unavailable' })
        : sendJson(res, 200, { requireActivationCode: required });
    }
    if (path === '/_relay/health') {
      sendJson(res, 200, { ok: true });
      return;
    }
    const presented = desktopAuth(req);
    if (presented.auth && presented.auth.kicked) {
      if (req.method === 'GET' && path === '/_relay/pull') {
        sendJson(res, 200, { kicked: true, requests: [] });
        return;
      }
      sendJson(res, 401, { ok: false, error: 'kicked' });
      return;
    }
    if (!presented.auth) {
      sendJson(res, 401, { ok: false, error: 'unauthorized' });
      return;
    }
    const userId = deviceLane(presented.auth.userId,presented.auth.deviceId);
    lane(userId).deviceName=presented.auth.deviceName || '';
    // Read-only desktop self-check follows the exact relay lane used by its
    // phones, without issuing a phone login or changing account credentials.
    if (req.method === 'GET' && path === '/_relay/connection') {
      if (!laneOnline(lane(userId))) { sendJson(res, 503, { ok: false, error: 'desktop offline' }); return; }
      enqueue(userId, req, '', res, 'relayAuth=1', '/api/connection');
      return;
    }
    if (req.method === 'GET' && path === '/_relay/pull') {
      rememberAssetLane(res, userId);
      handlePull(res, userId, queryParam(query, 'bodyRanges') === '1');
      return;
    }
    if (req.method === 'GET' && path === '/_relay/body') {
      handleBodyRange(req, res, userId, queryParam(query, 'id'));
      return;
    }
    if (req.method !== 'POST') {
      sendJson(res, 404, { ok: false, error: 'not_found' });
      return;
    }
    let payload;
    try {
      const raw = await readBody(req, cfg.relayBodyMax);
      payload = JSON.parse(raw.toString('utf8'));
    } catch (e) {
      if (e instanceof BodyTooLarge) rejectTooLarge(req, res);
      else sendJson(res, 400, { ok: false, error: 'bad json' });
      return;
    }
    if (!payload || typeof payload.id !== 'string') {
      sendJson(res, 400, { ok: false, error: 'missing id' });
      return;
    }
    const still = desktopAuth(req);
    if (!still.auth || still.auth.kicked || deviceLane(still.auth.userId,still.auth.deviceId) !== userId) {
      sendJson(res, 401, { ok: false, error: still.auth && still.auth.kicked ? 'kicked' : 'unauthorized' });
      return;
    }
    rememberAssetLane(res, userId);
    notePull(userId);
    switch (path) {
      case '/_relay/respond': return handleRespond(payload, res, userId);
      case '/_relay/stream': return handleStream(payload, res, userId);
      case '/_relay/frames': return handleFrames(payload, res, userId);
      case '/_relay/end': return handleEnd(payload, res, userId);
      default: return sendJson(res, 404, { ok: false, error: 'not_found' });
    }
  }

  function sweepLane(userId, item) {
    if (laneOnline(item)) return;
    if (item.kickGraceUntil && now() < item.kickGraceUntil) return;
    let streamCount = 0;
    let failCount = 0;
    for (const entry of [...streams.values()]) {
      if (entry.userId !== userId) continue;
      streams.delete(entry.id);
      entry.answered = true;
      entry.res.end();
      streamCount += 1;
    }
    for (const entry of [...item.pending]) {
      failEntry(entry, 503, 'desktop offline');
      failCount += 1;
    }
    for (const entry of [...inflight.values()]) {
      if (entry.userId !== userId) continue;
      failEntry(entry, 503, 'desktop offline');
      failCount += 1;
    }
    if (item.wasOnline) {
      item.wasOnline = false;
      item.onlineSince = 0;
      cfg.log(`desktop offline; closing ${streamCount} stream(s), failing ${failCount} request(s)`);
    }
  }

  function sweepOffline() {
    for (const [userId, item] of lanes) sweepLane(userId, item);
  }

  const sweeper = setInterval(sweepOffline, cfg.offlineTickMs);
  sweeper.unref?.();

  const onRequest = (req, res) => {
    if (handleDesktopVersion(req, res)) return;
    const reqPath = splitTarget(req.url || '/').path;
    if (reqPath === '/_admin' || reqPath.startsWith('/_admin/')) {
      Promise.resolve(admin.handle(req, res, clientIp(req))).catch((e) => {
        cfg.log('admin error:', e && e.message ? e.message : e);
        if (!res.headersSent) sendJson(res, 500, { ok: false, error: 'internal' });
        else res.end();
      });
      return;
    }
    if (reqPath === '/_account/commands') {
      Promise.resolve(userCommands.handle(req, res)).catch((e) => {
        cfg.log('commands error:', e && e.message ? e.message : e);
        if (!res.headersSent) sendJson(res, 500, { ok: false, error: 'internal' });
        else res.end();
      });
      return;
    }
    const handler = reqPath.startsWith('/_account/')
      ? (request, response) => accounts.handle(request, response, clientIp(request))
      : reqPath.startsWith('/_relay/')
        ? handleRelay
        : handlePublic;
    Promise.resolve(handler(req, res)).catch((e) => {
      cfg.log('handler error:', e && e.message ? e.message : e);
      if (!res.headersSent) sendJson(res, 500, { ok: false, error: 'internal' });
      else res.end();
    });
  };

  const server = cfg.tlsCert && cfg.tlsKey
    ? https.createServer({ cert: fs.readFileSync(cfg.tlsCert), key: fs.readFileSync(cfg.tlsKey) }, onRequest)
    : http.createServer(onRequest);
  server.requestTimeout = 0;
  server.headersTimeout = 60_000;
  server.keepAliveTimeout = 65_000;
  server.on('connection', (socket) => {
    sockets.add(socket);
    socket.on('close', () => sockets.delete(socket));
  });

  function listen() {
    return new Promise((resolve, reject) => {
      server.once('error', reject);
      server.listen(cfg.port, cfg.host, () => {
        server.off('error', reject);
        const addr = server.address();
        cfg.log(`listening on ${addr.address}:${addr.port} (${cfg.tlsCert ? 'https' : 'http'})`);
        resolve(addr.port);
      });
    });
  }

  function close() {
    clearInterval(sweeper);
    for (const item of lanes.values()) {
      for (const waiter of item.pullWaiters) {
        clearTimeout(waiter.timer);
        if (!waiter.res.headersSent) sendJson(waiter.res, 200, { requests: [] });
      }
      item.pullWaiters = [];
    }
    for (const entry of [...streams.values()]) entry.res.end();
    streams.clear();
    const leftover = [];
    for (const item of lanes.values()) leftover.push(...item.pending);
    leftover.push(...inflight.values());
    for (const entry of leftover) failEntry(entry, 503, 'relay shutting down');
    accounts.flush();
    return new Promise((resolve) => {
      server.close(() => resolve());
      for (const socket of sockets) socket.destroy();
    });
  }

  return {
    server,
    listen,
    close,
    accounts,
    userCommands,
    get desktopOnline() { return anyOnlineLane() !== null; },
    _forceOffline() {
      for (const item of lanes.values()) item.lastPullAt = 0;
      sweepOffline();
    },
  };
}

function sendMailForProcess(env) {
  const inbox = env.LINGER_E2E_INBOX || '';
  if (!inbox) return sendMailFromEnv(env);
  // 只给被忽略的端到端测试。部署不要设置它；设了就不再走 SMTP。
  return (to, subject, text) => {
    fs.appendFileSync(inbox, `${JSON.stringify({ to, subject, text })}\n`);
    return Promise.resolve();
  };
}

const isMain = process.argv[1] && fileURLToPath(import.meta.url) === fs.realpathSync(process.argv[1]);
if (isMain) {
  const env = process.env;
  if (!env.RELAY_SECRET) {
    console.error('[relay] RELAY_SECRET is required to start the process. It is not a desktop or phone credential.');
    process.exit(2);
  }
  const relay = createRelay({
    host: env.HOST || DEFAULTS.host,
    port: Number(env.PORT) || DEFAULTS.port,
    secret: env.RELAY_SECRET,
    tlsCert: env.TLS_CERT || '',
    tlsKey: env.TLS_KEY || '',
    sendMail: sendMailForProcess(env),
    accountFile: env.ACCOUNT_FILE || '/var/lib/linger-relay/accounts.json',
    exposeCaptcha: env.LINGER_EXPOSE_CAPTCHA === '1',
    probeConnectionOnPull: env.LINGER_CONNECTION_PROBE !== '0',
    desktopVersionFile: env.DESKTOP_VERSION_FILE || '',
    adminSecret: env.LINGER_ADMIN_SECRET || '',
    adminUser: env.LINGER_ADMIN_USER || 'admin',
    adminFile: env.ADMIN_FILE || '/var/lib/linger-relay/admin.json',
  });
  relay.listen().catch((e) => {
    console.error('[relay] failed to start:', e.message);
    process.exit(1);
  });
  const stop = () => relay.close().then(() => process.exit(0));
  process.on('SIGTERM', stop);
  process.on('SIGINT', stop);
}
