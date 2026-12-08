// 按账号存的快捷指令。和 accounts.json 分开，正文不进后台名单。
// 先 atomicWrite 再回 200。手机会话不能读也不能写，改指令走桌面。
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';

const MAX_COMMANDS = 40;
const MAX_TEXT = 2000;
const MAX_BODY = 512 * 1024;
const ID_RE = /^c_[A-Za-z0-9_-]{1,40}$/;

function sendJson(res, status, body) {
  const text = JSON.stringify(body);
  res.writeHead(status, {
    'Content-Type': 'application/json; charset=utf-8',
    'Content-Length': Buffer.byteLength(text),
    'Cache-Control': 'no-store',
  });
  res.end(text);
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
    req.on('error', (error) => {
      if (!failed) reject(error);
    });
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

function bearer(req) {
  const header = req.headers.authorization || '';
  if (typeof header !== 'string' || !header.startsWith('Bearer ')) return '';
  return header.slice('Bearer '.length).trim();
}

function textLength(text) {
  return Array.from(text).length;
}

function freshId(seen) {
  let id = '';
  do {
    id = `c_${crypto.randomBytes(8).toString('hex')}`;
  } while (seen.has(id));
  return id;
}

function normalizeCommands(list) {
  if (!Array.isArray(list)) return { error: '指令格式不对' };
  if (list.length > MAX_COMMANDS) return { error: '指令太多' };
  const seen = new Set();
  const commands = [];
  for (const item of list) {
    if (!item || typeof item !== 'object' || Array.isArray(item) || typeof item.text !== 'string') {
      return { error: '指令项格式无效' };
    }
    const text = item.text.trim();
    if (!text) continue;
    if (textLength(text) > MAX_TEXT) return { error: '指令太长' };
    let id = typeof item.id === 'string' && ID_RE.test(item.id) ? item.id : '';
    if (!id || seen.has(id)) id = freshId(seen);
    seen.add(id);
    commands.push({ id, text });
  }
  return { commands };
}

/**
 * @param {{ file?: string, accounts: { authorizeDesktop: Function, authorizePhone: Function }, log?: Function }} options
 */
export function createUserCommands(options) {
  const file = options.file || '';
  const accounts = options.accounts;
  const log = options.log || (() => {});
  /** @type {Record<string, { updatedAt: number, commands: Array<{id:string,text:string}> }>} */
  let rows = {};

  function load() {
    if (!file || !fs.existsSync(file)) return;
    try {
      const parsed = JSON.parse(fs.readFileSync(file, 'utf8'));
      if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return;
      const next = {};
      for (const [userId, row] of Object.entries(parsed)) {
        if (!row || typeof row !== 'object') continue;
        const normalized = normalizeCommands(row.commands);
        if (normalized.error) continue;
        next[userId] = {
          updatedAt: Number(row.updatedAt) || 0,
          commands: normalized.commands,
        };
      }
      rows = next;
    } catch (error) {
      log('command load failed');
      log(error && error.message ? error.message : error);
    }
  }

  function saveNow() {
    if (!file) return;
    atomicWrite(file, JSON.stringify(rows));
  }

  function read(userId) {
    const row = rows[userId];
    if (!row) return { updatedAt: 0, commands: [] };
    return {
      updatedAt: row.updatedAt,
      commands: row.commands.map((item) => ({ id: item.id, text: item.text })),
    };
  }

  function write(userId, commands) {
    const prev = rows[userId] ? rows[userId].updatedAt : 0;
    let updatedAt = Date.now();
    if (updatedAt <= prev) updatedAt = prev + 1;
    rows[userId] = { updatedAt, commands };
    saveNow();
    return read(userId);
  }

  function remove(userId) {
    if (!userId || !rows[userId]) return;
    delete rows[userId];
    saveNow();
  }

  function auth(req) {
    const token = bearer(req);
    const desktop = accounts.authorizeDesktop(token);
    if (desktop && desktop.kicked) return { status: 401, error: 'kicked' };
    if (desktop && desktop.userId) return { userId: desktop.userId };
    const phone = accounts.authorizePhone(token);
    if (phone && phone.userId) return { status: 403, error: 'forbidden' };
    return { status: 401, error: 'unauthorized' };
  }

  async function handle(req, res) {
    const who = auth(req);
    if (!who.userId) {
      sendJson(res, who.status, { ok: false, error: who.error });
      return;
    }
    if (req.method === 'GET') {
      sendJson(res, 200, { ok: true, ...read(who.userId) });
      return;
    }
    if (req.method !== 'PUT') {
      sendJson(res, 404, { ok: false, error: 'not_found' });
      return;
    }
    let body;
    try {
      const raw = await readBody(req, MAX_BODY);
      body = raw.length ? JSON.parse(raw.toString('utf8')) : {};
      if (!body || typeof body !== 'object' || Array.isArray(body)) body = {};
    } catch (error) {
      if (error instanceof BodyTooLarge || (error && error.code === 'TOO_LARGE')) rejectTooLarge(req, res);
      else if (!res.headersSent) sendJson(res, 400, { ok: false, error: 'bad json' });
      return;
    }
    const normalized = normalizeCommands(body.commands);
    if (normalized.error) {
      sendJson(res, 400, { ok: false, error: normalized.error });
      return;
    }
    const saved = write(who.userId, normalized.commands);
    sendJson(res, 200, { ok: true, ...saved });
  }

  load();
  return { handle, remove, read };
}
