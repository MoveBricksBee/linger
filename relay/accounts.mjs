// 中继上的账号：邮箱验证码、注册、登录、找回。会话只存 sha256，口令只存 scrypt。
// 后台名单只带邮箱、状态和会话种类，不带口令哈希或令牌。
// 验证码和图形码只在进程内存里，重启即失效。日志只打掩码邮箱，不打验证码。
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';

const SCRYPT = Object.freeze({ N: 16384, r: 8, p: 1, maxmem: 64 * 1024 * 1024 });
const CODE_TTL_MS = 5 * 60 * 1000;
const CAPTCHA_TTL_MS = 2 * 60 * 1000;
const SESSION_TTL_MS = 30 * 24 * 60 * 60 * 1000;
const KICK_TTL_MS = 30 * 60 * 1000;
const LOCK_MS = 15 * 60 * 1000;
const MAX_PHONES = 8;
const FAIL_LOCK = 8;
const MIN_PASSWORD = 8;
const MAX_PASSWORD = 128;
const SAVE_DELAY_MS = 1000;

const SUBJECT_REGISTER = 'Linger 注册验证码';
const SUBJECT_EXISTS = '这个邮箱已经注册过 Linger';
const SUBJECT_RESET = 'Linger 找回密码';

function scryptAsync(password, salt) {
  return new Promise((resolve, reject) => {
    crypto.scrypt(password, salt, 32, SCRYPT, (err, key) => (err ? reject(err) : resolve(key)));
  });
}

function sha256Hex(text) {
  return crypto.createHash('sha256').update(text, 'utf8').digest('hex');
}

function hashesEqual(aHex, bHex) {
  if (typeof aHex !== 'string' || typeof bHex !== 'string' || aHex.length !== bHex.length) return false;
  const a = Buffer.from(aHex, 'hex');
  const b = Buffer.from(bHex, 'hex');
  if (a.length === 0 || a.length !== b.length) return false;
  return crypto.timingSafeEqual(a, b);
}

function maskEmail(email) {
  const at = email.indexOf('@');
  if (at <= 0) return '***';
  return `${email.slice(0, 1)}***@${email.slice(at + 1)}`;
}

function normalizeEmail(raw) {
  if (typeof raw !== 'string') return '';
  const email = raw.trim().toLowerCase();
  if (email.length === 0 || email.length > 254) return '';
  if (!/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(email)) return '';
  return email;
}

function normalizeCode(raw) {
  if (typeof raw !== 'string') return '';
  return raw.trim().replace(/\s/g, '');
}

function randomCode() {
  return String(crypto.randomBytes(3).readUIntBE(0, 3) % 1_000_000).padStart(6, '0');
}

function captchaText() {
  const alphabet = 'ABCDEFGHJKLMNPQRSTUVWXYZ23456789';
  const bytes = crypto.randomBytes(4);
  let text = '';
  for (let i = 0; i < 4; i++) text += alphabet[bytes[i] % alphabet.length];
  return text;
}

function escapeXml(value) {
  return value.replace(/[&<>"']/g, (ch) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&apos;' })[ch]);
}

function renderCaptchaSvg(text) {
  let glyphs = '';
  for (let i = 0; i < text.length; i++) {
    const x = 18 + i * 30;
    const y = i % 2 === 0 ? 30 : 36;
    const rot = i % 2 === 0 ? -12 : 10;
    glyphs += `<text x="${x}" y="${y}" transform="rotate(${rot} ${x} ${y})" font-size="26" font-family="ui-monospace,monospace" fill="#e8ecf8">${escapeXml(text[i])}</text>`;
  }
  return `<svg xmlns="http://www.w3.org/2000/svg" width="148" height="48" viewBox="0 0 148 48"><rect width="148" height="48" rx="8" fill="#171c2b"/><path d="M6 16 H142 M8 34 H140" stroke="#3d4d73" stroke-width="1" fill="none"/>${glyphs}</svg>`;
}

function sendJson(res, status, body) {
  const text = JSON.stringify(body);
  res.writeHead(status, {
    'Content-Type': 'application/json; charset=utf-8',
    'Content-Length': Buffer.byteLength(text),
    'Cache-Control': 'no-store',
  });
  res.end(text);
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

function rejectTooLarge(req, res) {
  if (!res.headersSent) sendJson(res, 413, { ok: false, error: 'body too large' });
  const giveUp = setTimeout(() => req.destroy(), 5_000);
  giveUp.unref?.();
  req.resume();
}

function atomicWrite(file, text) {
  const dir = path.dirname(file);
  fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
  try { fs.chmodSync(dir, 0o700); } catch { /* Windows 上 chmod 可能失败 */ }
  const tmp = `${file}.${process.pid}.${crypto.randomBytes(4).toString('hex')}.tmp`;
  fs.writeFileSync(tmp, text, { mode: 0o600 });
  try { fs.chmodSync(tmp, 0o600); } catch { /* 同上 */ }
  try {
    fs.renameSync(tmp, file);
  } catch {
    try { fs.unlinkSync(file); } catch { /* 目标可能本来就不存在 */ }
    fs.renameSync(tmp, file);
  }
  try { fs.chmodSync(file, 0o600); } catch { /* 同上 */ }
}

/**
 * @param {{ file?: string, sendMail?: Function, log?: Function, exposeCaptcha?: boolean, onKickDesktop?: Function }} options
 */
export function createAccounts(options = {}) {
  const file = options.file || '';
  const sendMail = options.sendMail;
  const log = options.log || (() => {});
  const exposeCaptcha = options.exposeCaptcha === true;
  const onKickDesktop = options.onKickDesktop || (() => {});

  /** @type {Array<{id:string,email:string,salt:string,passHash:string,disabled:boolean,createdAt:number,pending:boolean,sessions:Array<{hash:string,kind:string,seenAt:number}>}>} */
  const users = [];
  const captchas = new Map();
  const codes = new Map();
  const kicked = new Map();
  const buckets = new Map();
  const failures = new Map();
  let saveTimer = null;
  let dummySalt = crypto.randomBytes(16);
  let dummyHash = null;
  const dummyReady = scryptAsync('linger-dummy-password', dummySalt).then((key) => {
    dummyHash = key;
  });

  if (file) load();

  function load() {
    if (!fs.existsSync(file)) return;
    const parsed = JSON.parse(fs.readFileSync(file, 'utf8'));
    const rows = Array.isArray(parsed.users) ? parsed.users : [];
    for (const row of rows) {
      if (!row || typeof row.email !== 'string' || typeof row.salt !== 'string' || typeof row.passHash !== 'string') continue;
      users.push({
        id: typeof row.id === 'string' ? row.id : crypto.randomUUID(),
        email: row.email,
        salt: row.salt,
        passHash: row.passHash,
        disabled: row.disabled === true,
        createdAt: Number(row.createdAt) || Date.now(),
        pending: false,
        sessions: Array.isArray(row.sessions) ? row.sessions.filter((s) => s && (s.kind === 'desktop' || s.kind === 'phone') && typeof s.hash === 'string').map((s) => ({
          hash: s.hash,
          kind: s.kind,
          deviceId: typeof s.deviceId === 'string' && /^[A-Za-z0-9_-]{8,128}$/.test(s.deviceId) ? s.deviceId : '',
          deviceName: typeof s.deviceName === 'string' ? s.deviceName.slice(0,80) : '',
          seenAt: Number(s.seenAt) || 0,
        })) : [],
      });
      const user = users[users.length - 1];
      const seen = user.sessions.reduce((max, session) => Math.max(max, session.seenAt), 0);
      user.lastUsedAt = Number(row.lastUsedAt) || seen || 0;
    }
  }

  function snapshot() {
    return {
      users: users.filter((user) => !user.pending).map((user) => ({
        id: user.id,
        email: user.email,
        salt: user.salt,
        passHash: user.passHash,
        disabled: user.disabled,
        createdAt: user.createdAt,
        lastUsedAt: user.lastUsedAt || 0,
        sessions: user.sessions.map((s) => ({ hash: s.hash, kind: s.kind, seenAt: s.seenAt, deviceId:s.deviceId || '', deviceName:s.deviceName || '' })),
      })),
    };
  }

  function saveNow() {
    if (!file) return;
    try {
      atomicWrite(file, JSON.stringify(snapshot()));
    } catch (error) {
      log('account save failed');
      log(error && error.message ? error.message : error);
    }
  }

  function saveSoon() {
    if (!file || saveTimer) return;
    saveTimer = setTimeout(() => {
      saveTimer = null;
      saveNow();
    }, SAVE_DELAY_MS);
    saveTimer.unref?.();
  }

  function flush() {
    if (saveTimer) {
      clearTimeout(saveTimer);
      saveTimer = null;
      saveNow();
    }
  }

  function findUser(email, includePending = false) {
    return users.find((user) => user.email === email && (includePending || !user.pending)) || null;
  }

  function allow(key, limit, windowMs) {
    const t = Date.now();
    let bucket = buckets.get(key);
    if (!bucket || t - bucket.start >= windowMs) {
      bucket = { start: t, count: 0 };
      buckets.set(key, bucket);
    }
    bucket.count += 1;
    if (buckets.size > 10_000) {
      for (const [k, v] of buckets) if (t - v.start >= windowMs) buckets.delete(k);
    }
    return bucket.count <= limit;
  }

  function fail(res, status, error) {
    sendJson(res, status, { ok: false, error });
  }

  function bearer(req) {
    const header = req.headers.authorization;
    if (typeof header !== 'string' || !header.startsWith('Bearer ')) return '';
    return header.slice(7).trim();
  }

  function issueCaptcha() {
    const text = captchaText();
    const id = crypto.randomBytes(16).toString('hex');
    captchas.set(id, { hash: sha256Hex(text.toLowerCase()), exp: Date.now() + CAPTCHA_TTL_MS });
    if (captchas.size > 5000) {
      const t = Date.now();
      for (const [k, v] of captchas) if (v.exp <= t) captchas.delete(k);
    }
    return { id, text, svg: renderCaptchaSvg(text) };
  }

  function consumeCaptcha(id, text) {
    const item = captchas.get(id);
    captchas.delete(id);
    if (!item || item.exp <= Date.now()) return false;
    return hashesEqual(item.hash, sha256Hex(String(text || '').trim().toLowerCase()));
  }

  function issueCode(key) {
    const code = randomCode();
    codes.set(key, { hash: sha256Hex(code), exp: Date.now() + CODE_TTL_MS });
    return code;
  }

  function consumeCode(key, code) {
    const item = codes.get(key);
    if (!item || item.exp <= Date.now()) return false;
    if (!hashesEqual(item.hash, sha256Hex(normalizeCode(code)))) return false;
    codes.delete(key);
    return true;
  }

  function rememberKick(hash) {
    kicked.set(hash, Date.now() + KICK_TTL_MS);
  }

  function dropExpiredSessions(user) {
    const t = Date.now();
    user.sessions = user.sessions.filter((session) => t - session.seenAt <= SESSION_TTL_MS);
  }

  function issueSession(user, kind, body = {}) {
    dropExpiredSessions(user);
    const deviceId = kind === 'desktop' && typeof body.deviceId === 'string' && /^[A-Za-z0-9_-]{8,128}$/.test(body.deviceId) ? body.deviceId : '';
    const deviceName = deviceId && typeof body.deviceName === 'string' ? body.deviceName.replace(/[\x00-\x1f\x7f]/g,'').slice(0,80) : '';
    if (kind === 'desktop') {
      const old = user.sessions.find((session) => session.kind === 'desktop' && (session.deviceId || '') === deviceId);
      if (old) {
        rememberKick(old.hash);
        user.sessions = user.sessions.filter((session) => session !== old);
        try { onKickDesktop(user.id, deviceId); } catch { log('kick desktop failed'); }
      }
      const desktops = user.sessions.filter(s => s.kind === 'desktop').sort((a,b)=>a.seenAt-b.seenAt);
      while (desktops.length >= 8) { const expired=desktops.shift(); rememberKick(expired.hash); user.sessions=user.sessions.filter(s=>s!==expired); try { onKickDesktop(user.id,expired.deviceId || ''); } catch { log('kick desktop failed'); } }
    } else {
      const phones = user.sessions.filter((session) => session.kind === 'phone').sort((a, b) => a.seenAt - b.seenAt);
      while (phones.length >= MAX_PHONES) {
        const drop = phones.shift();
        user.sessions = user.sessions.filter((session) => session !== drop);
      }
    }
    const token = crypto.randomBytes(32).toString('hex');
    const seenAt = Date.now();
    user.sessions.push({ hash: sha256Hex(token), kind, seenAt, deviceId, deviceName });
    markUsed(user, seenAt);
    return token;
  }

  function revokeAll(user) {
    let desktop = false;
    for (const session of user.sessions) {
      if (session.kind === 'desktop') {
        rememberKick(session.hash);
        desktop = true;
      }
    }
    user.sessions = [];
    if (desktop) {
      try { onKickDesktop(user.id); } catch { log('kick desktop failed'); }
    }
  }

  function findSession(hash) {
    const t = Date.now();
    for (const user of users) {
      if (user.pending) continue;
      for (const session of user.sessions) {
        if (t - session.seenAt > SESSION_TTL_MS) continue;
        if (hashesEqual(session.hash, hash)) return { user, session };
      }
    }
    return null;
  }

  function kickedHash(token) {
    const hash = sha256Hex(token);
    const exp = kicked.get(hash);
    if (!exp) return '';
    if (exp <= Date.now()) {
      kicked.delete(hash);
      return '';
    }
    return hash;
  }

  function markUsed(user, at = Date.now()) {
    if (at > (user.lastUsedAt || 0)) user.lastUsedAt = at;
  }

  function touch(token) {
    const found = findSession(sha256Hex(token));
    if (!found) return;
    const at = Date.now();
    found.session.seenAt = at;
    markUsed(found.user, at);
    saveSoon();
  }

  function authorize(token, kind) {
    if (!token) return null;
    if (kind === 'desktop' && kickedHash(token)) return { kicked: true };
    const found = findSession(sha256Hex(token));
    if (!found || found.session.kind !== kind) return null;
    const at = Date.now();
    found.session.seenAt = at;
    markUsed(found.user, at);
    saveSoon();
    return { userId: found.user.id, kind, email: found.user.email, deviceId: found.session.deviceId || '', deviceName: found.session.deviceName || '' };
  }

  function passwordOk(raw) {
    return typeof raw === 'string' && raw.length >= MIN_PASSWORD && raw.length <= MAX_PASSWORD;
  }

  function locked(email) {
    const row = failures.get(email);
    return !!row && row.until > Date.now();
  }

  function noteFailure(email) {
    const row = failures.get(email) || { count: 0, until: 0 };
    row.count += 1;
    if (row.count >= FAIL_LOCK) {
      row.count = 0;
      row.until = Date.now() + LOCK_MS;
    }
    failures.set(email, row);
  }

  function clearFailure(email) {
    failures.delete(email);
  }

  async function verifyPassword(user, password) {
    await dummyReady;
    const salt = user ? Buffer.from(user.salt, 'hex') : dummySalt;
    const expected = user ? Buffer.from(user.passHash, 'hex') : dummyHash;
    const got = await scryptAsync(password, salt);
    if (!user || user.disabled || user.pending || !expected || got.length !== expected.length) return false;
    return crypto.timingSafeEqual(got, expected);
  }

  async function sendRegisterCode(body, res, ip) {
    const email = normalizeEmail(body.email);
    if (!email) return fail(res, 400, '请输入有效邮箱');
    if (!allow(`otp:${ip}`, 5, 60_000) || !allow(`otp:${ip}:${email}`, 3, 60_000)) {
      return fail(res, 429, '尝试过于频繁，请稍后再试');
    }
    if (!consumeCaptcha(body.captchaId, body.captcha)) return fail(res, 400, '图形验证码不正确');
    if (typeof sendMail !== 'function') return fail(res, 503, '邮件服务未配置，暂不能注册');
    const existing = findUser(email);
    try {
      if (!existing) {
        const code = issueCode(`register:${email}`);
        await sendMail(email, SUBJECT_REGISTER, `你正在注册 Linger。验证码：${code}。5 分钟内有效。不是你本人就忽略。`);
        log('register code sent', maskEmail(email));
      } else {
        await sendMail(
          email,
          SUBJECT_EXISTS,
          '这个邮箱已经注册过 Linger。不用再次注册，直接登录。忘了密码就在登录页找回。不是你本人就忽略。',
        );
        log('register mail skipped', maskEmail(email), 'exists');
      }
    } catch {
      codes.delete(`register:${email}`);
      log('register mail failed', maskEmail(email));
      return fail(res, 502, '邮件没有发出，请稍后再试');
    }
    sendJson(res, 200, { ok: true, ttlSec: 300 });
  }

  async function register(body, res, ip) {
    if (!allow(`reg:${ip}`, 5, 60 * 60 * 1000)) return fail(res, 429, '尝试过于频繁，请稍后再试');
    const email = normalizeEmail(body.email);
    const password = typeof body.password === 'string' ? body.password : '';
    const kind = body.kind === 'phone' ? 'phone' : body.kind === 'desktop' ? 'desktop' : '';
    if (!email) return fail(res, 400, '请输入有效邮箱');
    if (!passwordOk(password)) return fail(res, 400, '密码需要 8 到 128 位');
    if (!kind) return fail(res, 400, '缺少登录端');
    // 消费验证码、查重、占位都在第一次 await 之前完成，避免两个注册一起通过。
    if (!consumeCode(`register:${email}`, body.emailCode)) return fail(res, 400, '邮箱验证码不正确');
    if (findUser(email, true)) return fail(res, 409, '账号已存在');
    const salt = crypto.randomBytes(16);
    const user = {
      id: crypto.randomUUID(),
      email,
      salt: salt.toString('hex'),
      passHash: '',
      disabled: false,
      createdAt: Date.now(),
      pending: true,
      sessions: [],
    };
    users.push(user);
    try {
      user.passHash = (await scryptAsync(password, salt)).toString('hex');
    } catch (error) {
      users.splice(users.indexOf(user), 1);
      throw error;
    }
    user.pending = false;
    const token = issueSession(user, kind, body);
    saveNow();
    sendJson(res, 200, { ok: true, token, email, kind, userId: user.id });
  }

  async function login(body, res, ip) {
    const email = normalizeEmail(body.email);
    const password = typeof body.password === 'string' ? body.password : '';
    const kind = body.kind === 'phone' ? 'phone' : body.kind === 'desktop' ? 'desktop' : '';
    if (!allow(`login:${ip}`, 10, 60_000)) return fail(res, 429, '尝试过于频繁，请稍后再试');
    if (!email || !password || !kind) return fail(res, 401, '账号或密码不正确');
    if (locked(email)) return fail(res, 429, '尝试过于频繁，请稍后再试');
    const user = findUser(email);
    const ok = await verifyPassword(user, password);
    if (!ok) {
      noteFailure(email);
      if (locked(email)) return fail(res, 429, '尝试过于频繁，请稍后再试');
      return fail(res, 401, '账号或密码不正确');
    }
    clearFailure(email);
    const token = issueSession(user, kind, body);
    saveNow();
    sendJson(res, 200, { ok: true, token, email, kind, userId: user.id });
  }

  function logout(req, res) {
    const token = bearer(req);
    const hash = token ? sha256Hex(token) : '';
    const found = hash ? findSession(hash) : null;
    if (!found) return fail(res, 401, 'unauthorized');
    found.user.sessions = found.user.sessions.filter((session) => session !== found.session);
    saveNow();
    sendJson(res, 200, { ok: true });
  }

  async function changePassword(req, body, res) {
    const token = bearer(req);
    const found = token ? findSession(sha256Hex(token)) : null;
    if (!found) return fail(res, 401, 'unauthorized');
    const current = typeof body.password === 'string' ? body.password : '';
    const next = typeof body.next === 'string' ? body.next : '';
    if (!passwordOk(next)) return fail(res, 400, '密码需要 8 到 128 位');
    if (!(await verifyPassword(found.user, current))) return fail(res, 401, '当前密码不正确');
    const salt = crypto.randomBytes(16);
    found.user.salt = salt.toString('hex');
    found.user.passHash = (await scryptAsync(next, salt)).toString('hex');
    saveNow();
    sendJson(res, 200, { ok: true });
  }

  async function forgot(body, res, ip) {
    const email = normalizeEmail(body.email);
    if (!email) return fail(res, 400, '请输入有效邮箱');
    if (!allow(`otp:${ip}`, 5, 60_000) || !allow(`otp:${ip}:${email}`, 3, 60_000)) {
      return fail(res, 429, '尝试过于频繁，请稍后再试');
    }
    if (!consumeCaptcha(body.captchaId, body.captcha)) return fail(res, 400, '图形验证码不正确');
    if (typeof sendMail !== 'function') return fail(res, 503, '邮件服务未配置，暂不能注册');
    const user = findUser(email);
    try {
      if (user && !user.disabled) {
        const code = issueCode(`reset:${email}`);
        await sendMail(email, SUBJECT_RESET, `你正在找回 Linger 密码。验证码：${code}。5 分钟内有效。不是你本人就忽略。`);
        log('reset code sent', maskEmail(email));
      } else {
        log('reset mail skipped', maskEmail(email), user ? 'disabled' : 'missing');
      }
    } catch {
      codes.delete(`reset:${email}`);
      log('reset mail failed', maskEmail(email));
      return fail(res, 502, '邮件没有发出，请稍后再试');
    }
    sendJson(res, 200, { ok: true, ttlSec: 300 });
  }

  async function reset(body, res, ip) {
    if (!allow(`reset:${ip}`, 10, 60_000)) return fail(res, 429, '尝试过于频繁，请稍后再试');
    const email = normalizeEmail(body.email);
    const password = typeof body.password === 'string' ? body.password : '';
    if (!email || !passwordOk(password)) return fail(res, 400, '邮箱或新密码不合法');
    if (!consumeCode(`reset:${email}`, body.emailCode)) return fail(res, 400, '邮箱验证码不正确');
    const user = findUser(email);
    if (!user || user.disabled) return fail(res, 400, '邮箱验证码不正确');
    const salt = crypto.randomBytes(16);
    user.salt = salt.toString('hex');
    user.passHash = (await scryptAsync(password, salt)).toString('hex');
    revokeAll(user);
    clearFailure(email);
    saveNow();
    sendJson(res, 200, { ok: true });
  }

  async function handle(req, res, ip) {
    const q = (req.url || '/').indexOf('?');
    const path = q === -1 ? (req.url || '/') : (req.url || '/').slice(0, q);
    if (req.method === 'GET' && path === '/_account/me') {
      res.setHeader('Cache-Control', 'no-store');
      const token = bearer(req);
      if (!token) return fail(res, 401, 'credential_required');
      if (kickedHash(token)) return fail(res, 401, 'session_replaced');
      const found = findSession(sha256Hex(token));
      if (!found) return fail(res, 401, 'session_invalid');
      if (found.user.disabled) return fail(res, 403, 'account_disabled');
      const identity = authorize(token, found.session.kind);
      if (!identity || identity.kicked) return fail(res, 401, 'session_invalid');
      return sendJson(res, 200, { ok: true, ...identity });
    }
    if (req.method === 'GET' && path === '/_account/captcha') {
      const issued = issueCaptcha();
      const payload = { ok: true, id: issued.id, svg: issued.svg };
      if (exposeCaptcha) payload.text = issued.text;
      sendJson(res, 200, payload);
      return;
    }
    if (req.method !== 'POST') return fail(res, 404, 'not_found');
    let body;
    try {
      const raw = await readBody(req, 64 * 1024);
      body = raw.length ? JSON.parse(raw.toString('utf8')) : {};
      if (!body || typeof body !== 'object' || Array.isArray(body)) body = {};
    } catch (error) {
      if (error && error.code === 'TOO_LARGE') rejectTooLarge(req, res);
      else if (!res.headersSent) fail(res, 400, 'bad json');
      return;
    }
    switch (path) {
      case '/_account/register/email': return sendRegisterCode(body, res, ip || '');
      case '/_account/register': return register(body, res, ip || '');
      case '/_account/login': return login(body, res, ip || '');
      case '/_account/logout': return logout(req, res);
      case '/_account/password': return changePassword(req, body, res);
      case '/_account/forgot': return forgot(body, res, ip || '');
      case '/_account/reset': return reset(body, res, ip || '');
      default: return fail(res, 404, 'not_found');
    }
  }

  function plantUser(email, extra = {}) {
    const normalized = normalizeEmail(email);
    const salt = crypto.randomBytes(16);
    const user = {
      id: crypto.randomUUID(),
      email: normalized,
      salt: salt.toString('hex'),
      passHash: crypto.randomBytes(32).toString('hex'),
      disabled: extra.disabled === true,
      createdAt: Date.now(),
      pending: false,
      sessions: [],
    };
    users.push(user);
    return user;
  }

  function plantCode(key, code) {
    codes.set(key, { hash: sha256Hex(code), exp: Date.now() + CODE_TTL_MS });
  }

  function listForAdmin() {
    const t = Date.now();
    return users
      .filter((user) => !user.pending)
      .map((user) => ({
        id: user.id,
        email: user.email,
        disabled: user.disabled === true,
        createdAt: user.createdAt,
        lastUsedAt: user.lastUsedAt || 0,
        sessions: user.sessions
          .filter((session) => t - session.seenAt <= SESSION_TTL_MS)
          .map((session) => ({ kind: session.kind, seenAt: session.seenAt })),
      }))
      .sort((a, b) => b.createdAt - a.createdAt || a.email.localeCompare(b.email));
  }

  function setDisabled(email, disabled) {
    const user = findUser(normalizeEmail(email));
    if (!user) return null;
    const next = disabled === true;
    if (user.disabled !== next) {
      user.disabled = next;
      if (next) revokeAll(user);
      saveNow();
      log(next ? 'admin disabled' : 'admin enabled', maskEmail(user.email));
    }
    return listForAdmin().find((row) => row.id === user.id) || null;
  }

  function deleteUser(email) {
    const user = findUser(normalizeEmail(email));
    if (!user) return false;
    revokeAll(user);
    users.splice(users.indexOf(user), 1);
    saveNow();
    log('admin deleted', maskEmail(user.email));
    return true;
  }

  function signOut(email) {
    const user = findUser(normalizeEmail(email));
    if (!user) return null;
    const had = user.sessions.length > 0;
    revokeAll(user);
    if (had) {
      saveNow();
      log('admin signed out', maskEmail(user.email));
    }
    return listForAdmin().find((row) => row.id === user.id) || null;
  }

  function idForEmail(email) {
    const user = findUser(normalizeEmail(email));
    return user ? user.id : '';
  }

  return {
    handle,
    flush,
    authorizePhone: (token) => authorize(token, 'phone'),
    authorizeDesktop: (token) => authorize(token, 'desktop'),
    touch,
    listForAdmin,
    setDisabled,
    deleteUser,
    idForEmail,
    signOut,
    ...(exposeCaptcha ? { plantUser, plantCode } : {}),
  };
}
