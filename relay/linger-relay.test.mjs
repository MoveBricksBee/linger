// 中继的离线测试：同一进程既扮手机（打公开路径）也扮桌面（打 /_relay/*）。
// 桌面用账号会话，不用 RELAY_SECRET。手机 API 带 s=。发信是注入的假函数。
// 跑法：node --test relay/linger-relay.test.mjs
import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
const { createRelay } = await import(process.env.LINGER_RELAY_MODULE || './linger-relay.mjs');
import { adminDropResponse, adminEmptyText, adminLogoutOutcome, adminNextEpoch, adminRunPlaceholder, adminStatusOutcome, adminTakePassword, adminTakeStatus, adminTakeUsers, adminUserCounts, adminUserMatches, adminUsersOutcome } from './admin.mjs';
import { sendMailFromEnv } from './smtp.mjs';
import { buildPhoneShell, phoneSourceFiles } from './phone-shell.mjs';

const SECRET = 'test-secret-0123456789abcdef';
const RELEASE_EXAMPLE = fileURLToPath(new URL('./desktop-version.example.json', import.meta.url));
const MiB = 1024 * 1024;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const desktopTokens = new Map();
const phoneTokens = new Map();
const fixtureSockets = new WeakSet();

async function startRelay(overrides = {}) {
  const inbox = [];
  const relay = createRelay({
    secret: SECRET,
    port: 0,
    pullWaitMs: 500,
    desktopTimeoutMs: 2000,
    offlineTickMs: 30,
    log: () => {},
    exposeCaptcha: true,
    phoneShellDir: path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../src-tauri/src/mobile/web'),
    sendMail: async (to, subject, text) => { inbox.push({ to, subject, text }); },
    ...overrides,
  });
  const port = await relay.listen();
  return { relay, port, inbox };
}

function request(port, method, path, { headers = {}, body } = {}) {
  return new Promise((resolve, reject) => {
    const req = http.request({ host: '127.0.0.1', port, method, path, headers }, (res) => {
      const chunks = [];
      res.on('data', (c) => chunks.push(c));
      res.on('end', () => resolve({ status: res.statusCode, headers: res.headers, body: Buffer.concat(chunks) }));
    });
    req.on('error', reject);
    // Node can detach an early 413 response's socket before its large upload
    // finishes. Keep the fixture's transport error handler until socket close.
    req.on('socket', socket => { if (!fixtureSockets.has(socket)) { fixtureSockets.add(socket); socket.on('error', () => {}); } });
    if (body !== undefined) req.end(body);
    else req.end();
  });
}

const phone = (port, method, path, opts) => request(port, method, path, opts);
const json = (r) => JSON.parse(r.body.toString('utf8'));

test('named execution computers retain independent lanes and require an explicit selection', async () => {
  const ctx=await startRelay({pullWaitMs:30,desktopTimeoutMs:1000});
  try {
    const email='devices@example.com',password='password-12';
    await registerAccount(ctx,email,password,'phone');
    const login=async deviceId=>json(await postJson(ctx.port,'/_account/login',{email,password,kind:'desktop',deviceId,deviceName:'Computer '+deviceId}));
    const a=await login('machine-aaaaaaaa'),b=await login('machine-bbbbbbbb');
    const phone=await loginAccount(ctx,email,password,'phone');
    await pullBody(ctx.port,a.token);await pullBody(ctx.port,b.token);
    const list=json(await request(ctx.port,'GET','/api/devices?s='+phone.token));
    assert.equal(list.devices.filter(d=>d.online).length,2);
    const missing=await request(ctx.port,'GET','/api/connection?s='+phone.token);assert.equal(missing.status,409);assert.equal(json(missing).error,'device_selection_required');
    const pending=request(ctx.port,'GET','/api/state?s='+phone.token+'&device=machine-aaaaaaaa');
    await sleep(15);const wrong=await pullBody(ctx.port,b.token);assert.deepEqual(wrong.requests,[]);
    const batch=await pullBody(ctx.port,a.token);assert.equal(batch.requests.length,1);
    const cross=await desktop(ctx.port,'POST','/_relay/respond',{id:batch.requests[0].id,body:'wrong'},b.token);assert.equal(cross.status,404);
    await desktop(ctx.port,'POST','/_relay/respond',{id:batch.requests[0].id,status:200,contentType:'application/json',body:'{"computer":"a"}'},a.token);
    assert.deepEqual(json(await pending),{computer:'a'});
    const connecting=request(ctx.port,'GET','/api/connection?s='+phone.token+'&device=machine-aaaaaaaa');await sleep(15);const [probe]=await pull(ctx.port,a.token);assert.equal(probe.path,'/api/connection');
    await desktop(ctx.port,'POST','/_relay/respond',{id:probe.id,status:200,contentType:'application/json',body:JSON.stringify({ok:true,userId:a.userId,workspaceId:'machine-aaaaaaaa',generation:2,capabilities:['workspace-guard-v1']})},a.token);const connected=await connecting;assert.equal(connected.headers['x-linger-device'],'machine-aaaaaaaa');assert.equal(json(connected).userId,a.userId);
    const a2=await login('machine-aaaaaaaa');assert.equal((await pullBody(ctx.port,a.token)).kicked,true);assert.equal((await pullBody(ctx.port,b.token)).kicked,undefined);assert.equal((await pullBody(ctx.port,a2.token)).kicked,undefined);
    const other=await registerAccount(ctx,'other-devices@example.com',password,'phone');
    const foreign=await request(ctx.port,'GET','/api/devices?s='+other.token);assert.deepEqual(json(foreign).devices,[]);
  } finally {await ctx.relay.close();}
});

function desktop(port, method, pathName, payload, token = desktopTokens.get(port)) {
  return request(port, method, pathName, {
    headers: { Authorization: `Bearer ${token || ''}`, 'Content-Type': 'application/json' },
    body: payload === undefined ? undefined : JSON.stringify(payload),
  });
}

const pullBody = async (port, token) => json(await desktop(port, 'GET', '/_relay/pull', undefined, token));
const pull = async (port, token) => (await pullBody(port, token)).requests;
const goOnline = (port) => pull(port);

function phoneApi(port, method, pathName, opts) {
  const token = phoneTokens.get(port);
  const join = pathName.includes('?') ? '&' : '?';
  return phone(port, method, `${pathName}${join}s=${encodeURIComponent(token)}`, opts);
}

function openSse(port, pathName) {
  return new Promise((resolve, reject) => {
    const req = http.request({ host: '127.0.0.1', port, method: 'GET', path: pathName }, (res) => {
      const frames = [];
      const waiters = [];
      let buf = '';
      let ended = false;
      res.setEncoding('utf8');
      res.on('data', (d) => {
        buf += d;
        let i;
        while ((i = buf.indexOf('\n\n')) !== -1) {
          frames.push(buf.slice(0, i + 2));
          buf = buf.slice(i + 2);
        }
        while (waiters.length && frames.length) waiters.shift()(frames.shift());
      });
      res.on('end', () => {
        ended = true;
        while (waiters.length) waiters.shift()(null);
      });
      resolve({
        status: res.statusCode,
        headers: res.headers,
        next: () => (frames.length ? Promise.resolve(frames.shift()) : ended ? Promise.resolve(null) : new Promise((r) => waiters.push(r))),
        waitEnd: () => (ended ? Promise.resolve() : new Promise((r) => res.once('end', r))),
        readBytes: (n) => new Promise((r) => {
          const tick = () => {
            const total = frames.join('').length + buf.length;
            if (total >= n || ended) r(frames.join('') + buf);
            else setTimeout(tick, 5);
          };
          tick();
        }),
        destroy: () => req.destroy(),
      });
    });
    req.on('error', reject);
    req.end();
  });
}

async function captchaOf(port) {
  const res = await phone(port, 'GET', '/_account/captcha');
  assert.equal(res.status, 200);
  const body = json(res);
  assert.equal(typeof body.text, 'string');
  assert.equal(typeof body.svg, 'string');
  return body;
}

function postJson(port, pathName, body, headers = {}) {
  return phone(port, 'POST', pathName, {
    headers: { 'Content-Type': 'application/json', ...headers },
    body: JSON.stringify(body),
  });
}

function mailCode(inbox, email) {
  const mail = [...inbox].reverse().find((item) => item.to === email && /验证码：(\d{6})/.test(item.text));
  assert.ok(mail, `no code mail for ${email}`);
  return { mail, code: mail.text.match(/验证码：(\d{6})/)[1] };
}

async function registerAccount(ctx, email, password, kind) {
  const cap = await captchaOf(ctx.port);
  const sent = await postJson(ctx.port, '/_account/register/email', {
    email, captchaId: cap.id, captcha: cap.text,
  });
  assert.equal(sent.status, 200, sent.body.toString());
  assert.deepEqual(json(sent), { ok: true, ttlSec: 300 });
  const { code } = mailCode(ctx.inbox, email);
  const res = await postJson(ctx.port, '/_account/register', { email, password, emailCode: code, kind });
  assert.equal(res.status, 200, res.body.toString());
  return json(res);
}

async function loginAccount(ctx, email, password, kind) {
  const res = await postJson(ctx.port, '/_account/login', { email, password, kind });
  assert.equal(res.status, 200, res.body.toString());
  return json(res);
}

async function startSignedIn(overrides = {}, email = 'owner@example.com') {
  const ctx = await startRelay(overrides);
  const password = 'password-12';
  const desk = await registerAccount(ctx, email, password, 'desktop');
  const handset = await loginAccount(ctx, email, password, 'phone');
  desktopTokens.set(ctx.port, desk.token);
  phoneTokens.set(ctx.port, handset.token);
  return { ...ctx, email, password, desktopToken: desk.token, phoneToken: handset.token };
}

// ---------------------------------------------------------------------------

test('sendMailFromEnv stays unwired without host or from', () => {
  assert.equal(sendMailFromEnv({}), undefined);
  assert.equal(sendMailFromEnv({ LINGER_SMTP_HOST: 'smtp.example' }), undefined);
  assert.equal(sendMailFromEnv({ LINGER_SMTP_FROM: 'a@b.c' }), undefined);
  assert.equal(typeof sendMailFromEnv({ LINGER_SMTP_HOST: 'smtp.example', LINGER_SMTP_FROM: 'a@b.c' }), 'function');
});

test('relay endpoints reject the old shared secret; health does not say who is online', async () => {
  const { relay, port } = await startRelay();
  try {
    assert.equal((await phone(port, 'GET', '/_relay/pull')).status, 401);
    assert.equal((await phone(port, 'GET', '/_relay/pull', { headers: { Authorization: `Bearer ${SECRET}` } })).status, 401);
    assert.equal((await phone(port, 'POST', '/_relay/respond', { headers: { Authorization: `Bearer ${SECRET}` }, body: '{}' })).status, 401);
    const health = await phone(port, 'GET', '/_relay/health');
    assert.equal(health.status, 200);
    assert.deepEqual(json(health), { ok: true });
  } finally {
    await relay.close();
  }
});

test('registration needs a real email code, and a bad code does not create an account', async () => {
  const ctx = await startRelay();
  const { relay, port, inbox } = ctx;
  try {
    const bare = await postJson(port, '/_account/register', {
      email: 'new@example.com', password: 'password-12', emailCode: '000000', kind: 'desktop',
    });
    assert.equal(bare.status, 400);
    assert.equal(json(bare).error, '邮箱验证码不正确');

    const cap = await captchaOf(port);
    const sent = await postJson(port, '/_account/register/email', {
      email: 'new@example.com', captchaId: cap.id, captcha: cap.text,
    });
    assert.equal(sent.status, 200);
    const { mail, code } = mailCode(inbox, 'new@example.com');
    assert.equal(mail.subject, 'Linger 注册验证码');
    assert.equal(mail.subject.includes(code), false);
    assert.equal(mail.text.includes('简帆'), false);
    assert.match(mail.text, /你正在注册 Linger。验证码：\d{6}。5 分钟内有效。不是你本人就忽略。/);

    const wrong = await postJson(port, '/_account/register', {
      email: 'new@example.com', password: 'password-12', emailCode: '000000', kind: 'desktop',
    });
    assert.equal(wrong.status, 400);
    const stillWrong = await postJson(port, '/_account/login', {
      email: 'new@example.com', password: 'password-12', kind: 'desktop',
    });
    assert.equal(stillWrong.status, 401);

    const created = await postJson(port, '/_account/register', {
      email: 'new@example.com', password: 'password-12', emailCode: code, kind: 'desktop',
    });
    assert.equal(created.status, 200);
    assert.equal(typeof json(created).token, 'string');
  } finally {
    await relay.close();
  }
});

test('an already registered address still gets a success response, but the mail is not a code', async () => {
  const ctx = await startRelay();
  try {
    await registerAccount(ctx, 'used@example.com', 'password-12', 'phone');
    const cap = await captchaOf(ctx.port);
    const again = await postJson(ctx.port, '/_account/register/email', {
      email: 'used@example.com', captchaId: cap.id, captcha: cap.text,
    });
    assert.equal(again.status, 200);
    assert.deepEqual(json(again), { ok: true, ttlSec: 300 });
    const mail = ctx.inbox.at(-1);
    assert.equal(mail.subject, '这个邮箱已经注册过 Linger');
    assert.match(mail.text, /已经注册过/);
    assert.doesNotMatch(mail.text, /验证码：\d{6}/);
    assert.equal(JSON.stringify(ctx.inbox).includes('简帆'), false);
  } finally {
    await ctx.relay.close();
  }
});

test('send-code is 503 when mail is not configured', async () => {
  const ctx = await startRelay({ sendMail: undefined });
  try {
    const cap = await captchaOf(ctx.port);
    const sent = await postJson(ctx.port, '/_account/register/email', {
      email: 'new@example.com', captchaId: cap.id, captcha: cap.text,
    });
    assert.equal(sent.status, 503);
    assert.equal(json(sent).error, '邮件服务未配置，暂不能注册');
  } finally {
    await ctx.relay.close();
  }
});

test('a consumed code cannot create a second account for the same email', async () => {
  const ctx = await startRelay();
  try {
    ctx.relay.accounts.plantUser('dup@example.com');
    ctx.relay.accounts.plantCode('register:dup@example.com', '654321');
    const res = await postJson(ctx.port, '/_account/register', {
      email: 'dup@example.com', password: 'password-12', emailCode: '654321', kind: 'desktop',
    });
    assert.equal(res.status, 409);
    assert.equal(json(res).error, '账号已存在');
  } finally {
    await ctx.relay.close();
  }
});

test('a wrong password and an unknown email share one 401, and eight failures lock the email', async () => {
  const ctx = await startRelay();
  try {
    await registerAccount(ctx, 'owner@example.com', 'password-12', 'desktop');
    const wrong = await postJson(ctx.port, '/_account/login', {
      email: 'owner@example.com', password: 'not-the-password', kind: 'desktop',
    });
    const unknown = await postJson(ctx.port, '/_account/login', {
      email: 'missing@example.com', password: 'password-12', kind: 'desktop',
    });
    assert.equal(wrong.status, 401);
    assert.equal(unknown.status, 401);
    assert.equal(json(wrong).error, '账号或密码不正确');
    assert.deepEqual(json(wrong), json(unknown));

    for (let i = 0; i < 6; i++) {
      const attempt = await postJson(ctx.port, '/_account/login', {
        email: 'owner@example.com', password: 'not-the-password', kind: 'phone',
      });
      assert.equal(attempt.status, 401);
    }
    const eighth = await postJson(ctx.port, '/_account/login', {
      email: 'owner@example.com', password: 'not-the-password', kind: 'phone',
    });
    assert.equal(eighth.status, 429);
    const locked = await postJson(ctx.port, '/_account/login', {
      email: 'owner@example.com', password: 'password-12', kind: 'phone',
    });
    assert.equal(locked.status, 429);
  } finally {
    await ctx.relay.close();
  }
});

test('forgot hides whether the mailbox exists, and reset drops the desktop session', async () => {
  const ctx = await startRelay({ pullWaitMs: 2000 });
  try {
    const desk = await registerAccount(ctx, 'owner@example.com', 'password-12', 'desktop');
    desktopTokens.set(ctx.port, desk.token);
    const missingCap = await captchaOf(ctx.port);
    const before = ctx.inbox.length;
    const missing = await postJson(ctx.port, '/_account/forgot', {
      email: 'missing@example.com', captchaId: missingCap.id, captcha: missingCap.text,
    });
    assert.equal(missing.status, 200);
    assert.deepEqual(json(missing), { ok: true, ttlSec: 300 });
    assert.equal(ctx.inbox.length, before);

    const cap = await captchaOf(ctx.port);
    const sent = await postJson(ctx.port, '/_account/forgot', {
      email: 'owner@example.com', captchaId: cap.id, captcha: cap.text,
    });
    assert.equal(sent.status, 200);
    const { mail, code } = mailCode(ctx.inbox, 'owner@example.com');
    assert.equal(mail.subject, 'Linger 找回密码');
    assert.equal(mail.subject.includes(code), false);
    assert.match(mail.text, /你正在找回 Linger 密码。验证码：\d{6}。5 分钟内有效。不是你本人就忽略。/);

    const reset = await postJson(ctx.port, '/_account/reset', {
      email: 'owner@example.com', emailCode: code, password: 'password-34',
    });
    assert.equal(reset.status, 200);
    const kicked = await pullBody(ctx.port, desk.token);
    assert.equal(kicked.kicked, true);
    const next = await loginAccount(ctx, 'owner@example.com', 'password-34', 'desktop');
    assert.equal(typeof next.token, 'string');
  } finally {
    await ctx.relay.close();
  }
});

test('changing the password keeps the current desktop session', async () => {
  const ctx = await startSignedIn({ pullWaitMs: 200 });
  try {
    const changed = await postJson(ctx.port, '/_account/password', {
      password: 'password-12', next: 'password-99',
    }, { Authorization: `Bearer ${ctx.desktopToken}` });
    assert.equal(changed.status, 200);
    await goOnline(ctx.port);
    const phoneP = phoneApi(ctx.port, 'GET', '/api/state');
    const [req] = await pull(ctx.port);
    await desktop(ctx.port, 'POST', '/_relay/respond', {
      id: req.id, status: 200, contentType: 'application/json', body: '{}',
    });
    assert.equal((await phoneP).status, 200);
    const oldPassword = await postJson(ctx.port, '/_account/login', {
      email: ctx.email, password: 'password-12', kind: 'phone',
    });
    assert.equal(oldPassword.status, 401);
  } finally {
    await ctx.relay.close();
  }
});

test('ChatGPT receipt polling survives a desktop job beyond the production relay deadline', async () => {
  const { DEFAULTS } = await import('./linger-relay.mjs');
  const ctx = await startSignedIn({ desktopTimeoutMs: DEFAULTS.desktopTimeoutMs });
  const { relay, port } = ctx;
  const requestId = 'phone-relay-slow-image';
  const payload = { sessionId: 'chatgpt-slow', text: 'slow image', requestId,
    images: [{ mimeType: 'image/png', data: 'cG5n' }] };
  try {
    await goOnline(port);
    const started = Date.now();
    const initial = phoneApi(port, 'POST', '/api/reply', {
      headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(payload),
    });
    const [submission] = await pull(port);
    assert.deepEqual(JSON.parse(submission.body), payload);
    await desktop(port, 'POST', '/_relay/respond', {
      id: submission.id, status: 202, contentType: 'application/json',
      body: JSON.stringify({ ok: true, pending: true, requestId }),
    });
    assert.equal((await initial).status, 202);
    // The desktop job runs past 30s; only its short status requests cross the relay.
    let completed = false, polls = 0;
    while (!completed) {
      await sleep(1000);
      const pending = phoneApi(port, 'GET', '/api/reply-status?requestId=' + requestId + '&sessionId=chatgpt-slow');
      const batch = await pull(port);
      assert.equal(batch.length, 1);
      assert.equal(batch[0].path, '/api/reply-status', 'Never enqueue another submission');
      completed = Date.now() - started > DEFAULTS.desktopTimeoutMs + 1000;
      await desktop(port, 'POST', '/_relay/respond', {
        id: batch[0].id, status: completed ? 200 : 202, contentType: 'application/json',
        body: JSON.stringify(completed ? { ok: true } : { ok: true, pending: true, requestId }),
      });
      const response = await pending;
      assert.equal(response.status, completed ? 200 : 202);
      polls++;
    }
    assert.ok(polls >= 30);
    assert.ok(Date.now() - started > 30000);
  } finally { await relay.close(); }
});

test('a phone request rides through pull → respond, and k is not forwarded', async () => {
  const ctx = await startSignedIn();
  const { relay, port } = ctx;
  try {
    await goOnline(port);
    const phoneP = phoneApi(port, 'POST', '/api/reply?k=tok&client=p1', {
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ sessionId: 's1', text: '手机上答的' }),
    });
    const [req] = await pull(port);
    assert.equal(req.method, 'POST');
    assert.equal(req.path, '/api/reply');
    assert.equal(req.query, 'client=p1&relayAuth=1');
    assert.equal(req.query.includes('k='), false);
    assert.equal(req.query.includes('s='), false);
    assert.deepEqual(JSON.parse(req.body), { sessionId: 's1', text: '手机上答的' });

    const r = await desktop(port, 'POST', '/_relay/respond', {
      id: req.id, status: 200, contentType: 'application/json', body: '{"ok":true}',
    });
    assert.equal(r.status, 200);
    const answer = await phoneP;
    assert.equal(answer.status, 200);
    assert.equal(answer.headers['content-type'], 'application/json');
    assert.deepEqual(json(answer), { ok: true });

    const png = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 1, 2, 255]);
    const iconP = phoneApi(port, 'GET', '/api/artifacts/test.png?k=tok');
    const [iconReq] = await pull(port);
    assert.equal(iconReq.path, '/api/artifacts/test.png');
    assert.equal(iconReq.query, 'relayAuth=1');
    await desktop(port, 'POST', '/_relay/respond', {
      id: iconReq.id, status: 200, contentType: 'image/png', bodyB64: png.toString('base64'),
    });
    const icon = await iconP;
    assert.equal(icon.status, 200);
    assert.equal(icon.headers['content-type'], 'image/png');
    assert.deepEqual(icon.body, png);

    const ghost = await desktop(port, 'POST', '/_relay/respond', { id: 'ghost', status: 200, contentType: 'text/plain', body: 'x' });
    assert.equal(ghost.status, 404);
  } finally {
    await relay.close();
  }
});

test('an empty pull long-polls and a request arriving meanwhile is delivered at once', async () => {
  const ctx = await startSignedIn({ pullWaitMs: 150 });
  const { relay, port } = ctx;
  try {
    const t0 = Date.now();
    assert.deepEqual(await pull(port), []);
    const waited = Date.now() - t0;
    assert.ok(waited >= 120 && waited < 1000, `empty pull should hang ~150ms, took ${waited}ms`);

    const pullP = pull(port);
    await sleep(30);
    const phoneP = phoneApi(port, 'GET', '/api/state?k=tok');
    const t1 = Date.now();
    const reqs = await pullP;
    assert.equal(reqs.length, 1);
    assert.equal(reqs[0].query, 'relayAuth=1');
    assert.ok(Date.now() - t1 < 120, 'a waiting pull must return as soon as a request lands');
    await desktop(port, 'POST', '/_relay/respond', { id: reqs[0].id, status: 200, contentType: 'application/json', body: '{}' });
    assert.equal((await phoneP).status, 200);
  } finally {
    await relay.close();
  }
});

test('/api/events becomes an SSE stream fed by frames, in order, with buffering disabled', async () => {
  const ctx = await startSignedIn();
  const { relay, port } = ctx;
  try {
    await goOnline(port);
    const sseP = openSse(port, `/api/events?k=tok&client=p1&s=${encodeURIComponent(ctx.phoneToken)}`);
    const [req] = await pull(port);
    assert.equal(req.path, '/api/events');
    assert.equal(req.query, 'client=p1&relayAuth=1');
    assert.equal((await desktop(port, 'POST', '/_relay/stream', { id: req.id })).status, 200);
    const sse = await sseP;
    assert.equal(sse.status, 200);
    assert.equal(sse.headers['content-type'], 'text/event-stream');
    assert.equal(sse.headers['x-accel-buffering'], 'no');

    const f1 = 'event: state\ndata: {"n":1}\n\n';
    const f2 = 'event: mirror\ndata: {"n":2}\n\n';
    const f3 = 'event: ping\ndata: {}\n\n';
    assert.equal((await desktop(port, 'POST', '/_relay/frames', { id: req.id, frames: [f1, f2] })).status, 200);
    assert.equal((await desktop(port, 'POST', '/_relay/frames', { id: req.id, frames: [f3] })).status, 200);
    assert.equal(await sse.next(), f1);
    assert.equal(await sse.next(), f2);
    assert.equal(await sse.next(), f3);
    assert.equal((await desktop(port, 'POST', '/_relay/end', { id: req.id })).status, 200);
    await sse.waitEnd();
    assert.equal(await sse.next(), null);
  } finally {
    await relay.close();
  }
});

test('when the phone is gone, frames and respond answer 410 so the desktop can clean up', async () => {
  const ctx = await startSignedIn();
  const { relay, port } = ctx;
  try {
    await goOnline(port);
    const sseP = openSse(port, `/api/events?client=p1&s=${encodeURIComponent(ctx.phoneToken)}`);
    const [ev] = await pull(port);
    await desktop(port, 'POST', '/_relay/stream', { id: ev.id });
    const sse = await sseP;
    sse.destroy();
    await sleep(40);
    const gone = await desktop(port, 'POST', '/_relay/frames', { id: ev.id, frames: ['event: ping\ndata: {}\n\n'] });
    assert.equal(gone.status, 410);

    const abortable = http.request({
      host: '127.0.0.1', port, method: 'GET', path: `/api/state?s=${encodeURIComponent(ctx.phoneToken)}`,
    });
    abortable.on('error', () => {});
    abortable.end();
    const [st] = await pull(port);
    abortable.destroy();
    await sleep(40);
    const late = await desktop(port, 'POST', '/_relay/respond', { id: st.id, status: 200, contentType: 'application/json', body: '{}' });
    assert.equal(late.status, 410);
  } finally {
    await relay.close();
  }
});

test('desktop offline is per account and the relay still serves the homepage and phone shell', async () => {
  const ctx = await startSignedIn({ pullWaitMs: 40, offlineAfterMs: 200 });
  const { relay, port } = ctx;
  try {
    const anonymous = await phone(port, 'GET', '/api/state?k=tok');
    assert.equal(anonymous.status, 401);
    const offlineApi = await phoneApi(port, 'GET', '/api/state');
    assert.equal(offlineApi.status, 503);
    assert.equal(json(offlineApi).error, 'desktop offline');
    const page = await phone(port, 'GET', '/');
    assert.equal(page.status, 200);
    assert.match(page.headers['content-type'], /text\/html/);
    assert.match(page.body.toString('utf8'), /让 Agent 留在原地/);
    const shell = await phone(port, 'GET', '/phone/');
    assert.equal(shell.status, 200);
    assert.match(shell.body.toString('utf8'), /account-store.js/);
    const asset = await phone(port, 'GET', '/app.js');
    assert.equal(asset.status, 200);
    assert.ok(asset.headers['x-linger-phone-version']);
    assert.equal(asset.headers['cache-control'], 'no-cache');
    const cached = await phone(port, 'GET', '/app.js', { headers: { 'If-None-Match': asset.headers.etag } });
    assert.equal(cached.status, 304);

    await goOnline(port);
    assert.deepEqual(json(await phone(port, 'GET', '/_relay/health')), { ok: true });
    const sseP = openSse(port, `/api/events?client=p1&s=${encodeURIComponent(ctx.phoneToken)}`);
    const [ev] = await pull(port);
    await desktop(port, 'POST', '/_relay/stream', { id: ev.id });
    const sse = await sseP;
    const hangingP = phoneApi(port, 'GET', '/api/state');
    await pull(port);
    await sleep(350);
    await sse.waitEnd();
    const hanging = await hangingP;
    assert.equal(hanging.status, 503);
  } finally {
    await relay.close();
  }
});

test('the public home stays a brochure; phone and deep links use the same central shell', async () => {
  const ctx = await startSignedIn({ pullWaitMs: 2000, desktopVersionFile: RELEASE_EXAMPLE });
  const { relay, port } = ctx;
  try {
    await goOnline(port);
    const home = await phone(port, 'GET', '/');
    assert.equal(home.status, 200);
    const html = home.body.toString('utf8');
    assert.match(html, /让 Agent 留在原地/);
    assert.match(html, /下载 Windows 版/);
    assert.doesNotMatch(html, /手机登录|登录 Linger|href="#phone"|\/_account\/(?:login|forgot|reset)/);

    for (const [route, lang, heading] of [
      ['/en/', 'en', 'Keep your agent in context'],
      ['/zh/', 'zh-CN', '让 Agent 留在原地'],
      ['/ja/', 'ja', 'エージェントと作業を続ける'],
      ['/ko/', 'ko', '에이전트 작업을 이어가세요'],
      ['/es/', 'es', 'Retoma la sesión de tu agente'],
    ]) {
      const localized = await phone(port, 'GET', route);
      assert.equal(localized.status, 200);
      const text = localized.body.toString('utf8');
      assert.ok(text.includes(`<html lang="${lang}">`), route);
      assert.ok(text.includes(`<h1 id="page-title">${heading}</h1>`), route);
      const canonical = lang === 'zh-CN' ? '/' : route;
      assert.ok(text.includes(`href="${canonical}" aria-current="page"`), route);
      assert.ok(html.includes(`hreflang="${lang}" href="${canonical}"`), route);
    }

    const app = await phone(port, 'GET', '/phone/');
    assert.equal(app.status, 200);
    assert.match(app.body.toString('utf8'), /accounts.js/);
    assert.doesNotMatch(app.body.toString('utf8'), /id="mirror-(btn|sheet)"/);
    assert.equal(app.headers['cache-control'], 'no-store');

    for (const route of ['/?k=secret', '/index.html?session=fixture', '/en/?session=fixture', '/phone']) {
      const paired = await phone(port, 'GET', route);
      assert.equal(paired.status, 200);
      assert.deepEqual(paired.body, app.body);
      assert.equal(paired.headers['x-linger-phone-version'], app.headers['x-linger-phone-version']);
      assert.equal(paired.headers['cache-control'], 'no-store');
    }
  } finally {
    await relay.close();
  }
});

test('phone script and stylesheet dependencies use the central release without exposing arbitrary paths', async () => {
  const ctx = await startSignedIn({ pullWaitMs: 2000 });
  const { relay, port } = ctx;
  try {
    await goOnline(port);
    const html = fs.readFileSync(new URL('../src-tauri/src/mobile/web/index.html', import.meta.url), 'utf8');
    const assets = new Set([...html.matchAll(/<(?:script|link)\b[^>]*(?:src|href)="(\/[^"?#]+\.(?:js|css))(?:[?#][^"]*)?"/g)].map(match => match[1]));
    assets.add('/mirror-history.js');
    const mobileServer = fs.readFileSync(new URL('../src-tauri/src/mobile/mod.rs', import.meta.url), 'utf8');
    for (const match of mobileServer.matchAll(/"(\/format-assets\/[^"?#]+\.(?:js|css))"\s*=>/g)) assets.add(match[1]);
    for (const onDemand of ['/workflows.js', '/workflows.css']) {
      assert.equal(html.includes(onDemand), false, onDemand + ' stays off the initial page');
      assets.add(onDemand);
    }
    assert.ok(assets.has('/format-assets/linger-interactions.js'));
    assert.ok(assets.has('/format-assets/linger-interactions.css'));
    for (const asset of assets) {
      const response = await phone(port, 'GET', asset);
      assert.equal(response.status, 200, asset);
      assert.match(response.headers['content-type'], asset.endsWith('.js') ? /javascript/ : /text\/css/);
      assert.ok(response.headers['x-linger-phone-version']);

    }
    assert.equal((await phone(port, 'GET', '/private.js')).status, 404);
    assert.equal((await phone(port, 'GET', '/format-assets/private.js')).status, 404);
    assert.equal((await phone(port, 'GET', '/format-assets/linger-format-highlighter.js')).status, 404);
    assert.equal((await phone(port, 'GET', '/api/workflows')).status, 401);
  } finally {
    await relay.close();
  }
});

test('a desktop resumes a large phone body without blocking receipt polls or replaying the message', async () => {
  const ctx = await startSignedIn({ pullWaitMs: 250, desktopTimeoutMs: 300, bodyTransferTimeoutMs: 3000 });
  const { port, desktopToken } = ctx;
  const pullDescriptors = async () => json(await desktop(port, 'GET', '/_relay/pull?bodyRanges=1')).requests;
  const range = (id, start, end, token = desktopToken) => request(port, 'GET', '/_relay/body?id=' + id, {
    headers: { Authorization: 'Bearer ' + token, Range: 'bytes=' + start + '-' + end },
  });
  const bytes = Buffer.from(JSON.stringify({ requestId: 'original-phone-id', text: '只在晚上开灯', image: 'abcd'.repeat(150000) }));
  try {
    await goOnline(port);
    const waiting = pullDescriptors();
    const submitted = phoneApi(port, 'POST', '/api/reply', { body: bytes });
    const [item] = await waiting;
    assert.equal(item.bodyBytes, bytes.length);
    assert.equal(item.body, undefined);

    const other = await registerAccount(ctx, 'other-reader@example.com', 'password-12', 'desktop');
    assert.equal((await range(item.id, 0, 99, other.token)).status, 404);
    assert.equal((await range(item.id, 0, 99, ctx.phoneToken)).status, 401);
    assert.equal((await range(item.id, bytes.length, bytes.length + 1)).status, 416);
    const first = await range(item.id, 0, 9999);
    assert.equal(first.status, 206);
    assert.equal(first.headers['content-range'], 'bytes 0-9999/' + bytes.length);
    assert.deepEqual(first.body, bytes.subarray(0, 10000));
    const poll = phoneApi(port, 'GET', '/api/reply-status?requestId=original-phone-id');
    const [check] = await pullDescriptors();
    assert.equal(check.path, '/api/reply-status');
    await desktop(port, 'POST', '/_relay/respond', { id: check.id, status: 200, body: '{}' });
    assert.equal((await poll).status, 200);

    await sleep(310); // Allow the ordinary desktop deadline to pass during the transfer.
    const recovered = [first.body.subarray(0, 2701)]; // Only this prefix reached the desktop.
    for (let start = 2701; start < bytes.length; start += 65536) {
      const part = await range(item.id, start, Math.min(bytes.length, start + 65536) - 1);
      assert.equal(part.status, 206);
      recovered.push(part.body);
    }
    assert.deepEqual(Buffer.concat(recovered), bytes);
    await desktop(port, 'POST', '/_relay/respond', { id: item.id, status: 202, body: '{"pending":true}' });
    assert.deepEqual(json(await submitted), { pending: true });
    assert.equal((await range(item.id, 0, 99)).status, 404);
    assert.deepEqual(await pullDescriptors(), []);

    const legacy = phoneApi(port, 'POST', '/api/compose', { body: bytes });
    const [inline] = await pull(port);
    assert.equal(inline.body, bytes.toString());
    await desktop(port, 'POST', '/_relay/respond', { id: inline.id, status: 200, body: '{}' });
    assert.equal((await legacy).status, 200);
  } finally { await ctx.relay.close(); }
});

test('several smaller phone requests share a bounded pull and unread ranges expire', async () => {
  const ctx = await startSignedIn({ pullWaitMs: 30, desktopTimeoutMs: 300, bodyTransferTimeoutMs: 450 });
  const { port, relay, desktopToken } = ctx;
  try {
    await goOnline(port);
    const body = 's'.repeat(150 * 1024);
    const submissions = [];
    for (let i = 0; i < 2; i++) {
      const arrived = new Promise(resolve => relay.server.once('request', req => req.once('end', resolve)));
      submissions.push(phoneApi(port, 'POST', '/api/secure', { body }));
      await arrived;
    }
    const { requests } = json(await desktop(port, 'GET', '/_relay/pull?bodyRanges=1'));
    assert.equal(requests.length, 2);
    assert.equal(requests[0].body, body);
    assert.equal(requests[1].body, undefined);
    assert.equal(requests[1].bodyBytes, body.length);
    await desktop(port, 'POST', '/_relay/respond', { id: requests[0].id, status: 200, body: '{}' });
    assert.deepEqual((await Promise.all(submissions)).map(r => r.status), [200, 504]);
    const expired = await request(port, 'GET', '/_relay/body?id=' + requests[1].id, {
      headers: { Authorization: 'Bearer ' + desktopToken, Range: 'bytes=0-15' },
    });
    assert.equal(expired.status, 404);
  } finally { await relay.close(); }
});

test('a desktop that never answers yields 504 to the phone', async () => {
  const ctx = await startSignedIn({ desktopTimeoutMs: 150 });
  const { relay, port } = ctx;
  try {
    await goOnline(port);
    const phoneP = phoneApi(port, 'GET', '/api/state?k=tok');
    const [req] = await pull(port);
    assert.ok(req.id);
    const r = await phoneP;
    assert.equal(r.status, 504);
    const late = await desktop(port, 'POST', '/_relay/respond', { id: req.id, status: 200, contentType: 'application/json', body: '{}' });
    assert.equal(late.status, 404);
  } finally {
    await relay.close();
  }
});

test('per-account read limit and queue cap answer 429 / 503', async () => {
  const ctx = await startSignedIn({ rateLimitPerMin: 3, queueMax: 2, desktopTimeoutMs: 5000, pullWaitMs: 50 });
  const { relay, port } = ctx;
  try {
    await goOnline(port);
    const pendings = [];
    for (let i = 0; i < 3; i++) pendings.push(phoneApi(port, 'GET', `/api/state?k=tok&n=${i}`));
    await sleep(30);
    const fourth = await phoneApi(port, 'GET', '/api/state?k=tok&n=3');
    assert.equal(fourth.status, 429);
    assert.equal(json(fourth).code, 'relay_rate_limited');
    assert.ok(Number(fourth.headers['retry-after']) > 0);
    const otherIp = await phoneApi(port, 'GET', '/api/state?k=tok&n=4', { headers: { 'X-Real-IP': '203.0.113.9' } });
    assert.equal(otherIp.status, 429, 'Changing IP must not bypass the account budget');
    const reqs = await pull(port);
    assert.equal(reqs.length, 2);
    for (const r of reqs) {
      await desktop(port, 'POST', '/_relay/respond', { id: r.id, status: 200, contentType: 'application/json', body: '{}' });
    }
    const results = await Promise.all(pendings);
    assert.deepEqual(results.map((r) => r.status).sort(), [200, 200, 503]);
  } finally {
    await relay.close();
  }
});

test('assets, background reads and receipt polls cannot consume sends; accounts sharing an IP are isolated', async () => {
  const ctx = await startSignedIn({ rateLimitPerMin: 3, pullWaitMs: 100, desktopTimeoutMs: 2000 });
  const { relay, port } = ctx;
  const forwarded = async (route, method = 'GET', token = ctx.phoneToken) => {
    const pending = phone(port, method, route + '?s=' + encodeURIComponent(token), method === 'POST'
      ? { headers: { 'Content-Type': 'application/json' }, body: '{}' } : {});
    const requests = await pull(port);
    assert.equal(requests.length, 1, route);
    await desktop(port, 'POST', '/_relay/respond', { id: requests[0].id, status: 200, contentType: 'application/json', body: '{"ok":true}' });
    assert.equal((await pending).status, 200, route);
  };
  try {
    await goOnline(port);
    for (let i = 0; i < 3; i++) assert.equal((await phone(port, 'GET', '/app.js')).status, 200);
    assert.equal((await phone(port, 'GET', '/app.js')).status, 429);
    await forwarded('/api/state');
    await forwarded('/api/view', 'POST');
    await forwarded('/api/visibility', 'POST');
    assert.equal((await phoneApi(port, 'GET', '/api/state')).status, 429);
    for (let i = 0; i < 3; i++) await forwarded('/api/reply-status');
    assert.equal((await phoneApi(port, 'GET', '/api/reply-status')).status, 429);
    for (const route of ['/api/reply', '/api/compose', '/api/reply']) await forwarded(route, 'POST');
    const limited = await phoneApi(port, 'POST', '/api/reply', { body: '{}' });
    assert.equal(limited.status, 429, 'Actions retain their own limit');
    assert.equal(json(limited).retryAfterMs, Number(limited.headers['retry-after']) * 1000);

    const otherDesk = await registerAccount(ctx, 'other-budget@example.com', ctx.password, 'desktop');
    const otherPhone = await loginAccount(ctx, 'other-budget@example.com', ctx.password, 'phone');
    await pull(port, otherDesk.token);
    const pending = phone(port, 'POST', '/api/reply?s=' + encodeURIComponent(otherPhone.token), { body: '{}' });
    const [entry] = await pull(port, otherDesk.token);
    assert.ok(entry, 'Another account on the same IP retains its allowance');
    await desktop(port, 'POST', '/_relay/respond', { id: entry.id, status: 200, body: '{"ok":true}' }, otherDesk.token);
    assert.equal((await pending).status, 200);
  } finally { await relay.close(); }
});

test('draft reports and automation actions cannot consume the message send budget', async () => {
  const ctx = await startSignedIn({ rateLimitPerMin: 3, pullWaitMs: 100, desktopTimeoutMs: 2000 });
  const { relay, port } = ctx;
  const forward = async (route, body) => {
    const pending = phoneApi(port, 'POST', route, {
      headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body),
    });
    const requests = await pull(port);
    assert.equal(requests.length, 1, route + ' must reach the desktop');
    await desktop(port, 'POST', '/_relay/respond', { id: requests[0].id, status: 200, body: '{"ok":true}' });
    assert.equal((await pending).status, 200);
  };
  try {
    await goOnline(port);
    for (let i = 0; i < 3; i++) await forward('/api/busy-auto', { draftSessionId: 'chat', draft: true, draftSeq: i });
    assert.equal((await phoneApi(port, 'POST', '/api/session-autonomy', { body: '{}' })).status, 429);
    for (const route of ['/api/reply', '/api/compose', '/api/reply']) {
      await forward(route, { sessionId: 'chat', requestId: 'message-' + Math.random(), text: 'question' });
    }
    const limited = await phoneApi(port, 'POST', '/api/reply', { body: '{}' });
    assert.equal(limited.status, 429, 'Actual message floods retain their own account limit');
    assert.equal(json(limited).code, 'relay_rate_limited');
  } finally { await relay.close(); }
});

test('a pictured first message on /api/compose uses the reply body limit', async () => {
  const ctx = await startSignedIn();
  const { relay, port } = ctx;
  try {
    await goOnline(port);
    const pullP = pull(port);
    const picturedP = phoneApi(port, 'POST', '/api/compose?k=tok', {
      headers: { 'Content-Type': 'application/json' },
      body: Buffer.alloc(2 * MiB, 0x61),
    });
    const [req] = await pullP;
    assert.equal(req.path, '/api/compose');
    await desktop(port, 'POST', '/_relay/respond', { id: req.id, status: 204, contentType: 'application/json', body: '' });
    const pictured = await picturedP;
    assert.equal(pictured.status, 204);
    const autonomyPullP = pull(port);
    const autonomyP = phoneApi(port, 'POST', '/api/session-autonomy?k=tok', {
      headers: { 'Content-Type': 'application/json' },
      body: Buffer.alloc(2 * MiB, 0x61),
    });
    const [autonomyReq] = await autonomyPullP;
    assert.equal(autonomyReq.path, '/api/session-autonomy');
    await desktop(port, 'POST', '/_relay/respond', { id: autonomyReq.id, status: 204, contentType: 'application/json', body: '' });
    assert.equal((await autonomyP).status, 204);
    const plain = await phone(port, 'POST', '/api/grok/create?k=tok', {
      headers: { 'Content-Type': 'application/json' },
      body: Buffer.alloc(2 * MiB, 0x61),
    });
    assert.equal(plain.status, 413);
  } finally {
    await relay.close();
  }
});

test('body limits: 2 MiB outside reply routes is 413 before auth, and 8 MiB of frames goes through', async () => {
  const ctx = await startSignedIn();
  const { relay, port } = ctx;
  try {
    const big = await phone(port, 'POST', '/api/reply?k=tok', {
      headers: { 'Content-Type': 'application/json' },
      body: Buffer.alloc(2 * MiB, 0x61),
    });
    assert.equal(big.status, 401);

    await goOnline(port);
    const limited = await phone(port, 'POST', '/api/grok/create', {
      headers: { 'Content-Type': 'application/json' },
      body: Buffer.alloc(2 * MiB, 0x61),
    });
    assert.equal(limited.status, 413);

    const sseP = openSse(port, `/api/events?k=tok&client=p1&s=${encodeURIComponent(ctx.phoneToken)}`);
    const [ev] = await pull(port);
    await desktop(port, 'POST', '/_relay/stream', { id: ev.id });
    const sse = await sseP;
    const frame = 'event: state\ndata: ' + 'x'.repeat(8 * MiB) + '\n\n';
    const pushed = await desktop(port, 'POST', '/_relay/frames', { id: ev.id, frames: [frame] });
    assert.equal(pushed.status, 200);
    const received = await sse.readBytes(frame.length);
    assert.equal(received.length, frame.length);
    assert.ok(received.startsWith('event: state\ndata: xxxx'));
    await desktop(port, 'POST', '/_relay/end', { id: ev.id });
    await sse.waitEnd();
  } finally {
    await relay.close();
  }
});

test('a desktop token in the query is not a public credential, and /pair is not forwarded', async () => {
  const ctx = await startSignedIn({ pullWaitMs: 150 });
  const { relay, port } = ctx;
  try {
    await goOnline(port);
    const stolen = await phone(port, 'GET', `/api/state?k=${ctx.desktopToken}`);
    assert.equal(stolen.status, 401);
    const pair = await phone(port, 'GET', '/pair');
    assert.equal(pair.status, 404);
    const pullP = pull(port);
    await sleep(40);
    assert.deepEqual(await pullP, []);
  } finally {
    await relay.close();
  }
});

test('phone A never enters user B\'s queue', async () => {
  const ctx = await startRelay({ pullWaitMs: 250, offlineAfterMs: 10_000 });
  const { relay, port } = ctx;
  try {
    const aDesk = await registerAccount(ctx, 'a@example.com', 'password-12', 'desktop');
    const aPhone = await loginAccount(ctx, 'a@example.com', 'password-12', 'phone');
    const bDesk = await registerAccount(ctx, 'b@example.com', 'password-12', 'desktop');
    const bPhone = await loginAccount(ctx, 'b@example.com', 'password-12', 'phone');
    await pull(port, aDesk.token);
    await pull(port, bDesk.token);

    const bPull = pull(port, bDesk.token);
    const aPhoneP = phone(port, 'GET', `/api/state?k=${aDesk.token}&s=${encodeURIComponent(aPhone.token)}`);
    await sleep(30);
    const aReqs = await pull(port, aDesk.token);
    assert.equal(aReqs.length, 1);
    assert.equal(aReqs[0].path, '/api/state');
    assert.equal(aReqs[0].query, 'relayAuth=1');
    const bReqs = await bPull;
    assert.deepEqual(bReqs, []);
    await desktop(port, 'POST', '/_relay/respond', {
      id: aReqs[0].id, status: 200, contentType: 'application/json', body: '{}',
    }, aDesk.token);
    assert.equal((await aPhoneP).status, 200);

    const other = phone(port, 'GET', `/api/state?s=${encodeURIComponent(bPhone.token)}`);
    const foreign = await pull(port, aDesk.token);
    assert.deepEqual(foreign, []);
    const bGot = await pull(port, bDesk.token);
    assert.equal(bGot.length, 1);
    await desktop(port, 'POST', '/_relay/respond', {
      id: bGot[0].id, status: 200, contentType: 'application/json', body: '{}',
    }, bDesk.token);
    assert.equal((await other).status, 200);
  } finally {
    await relay.close();
  }
});

test('a checkout serves the current phone shell even when an older generated bundle is present', async () => {
  const fixture = fs.mkdtempSync(path.join(os.tmpdir(), 'linger-phone-checkout-'));
  const repo = fileURLToPath(new URL('../', import.meta.url));
  const modulePath = path.join(fixture, 'relay', 'phone-shell.mjs');
  const bundle = path.join(fixture, 'relay', 'phone-web');
  const legacyHtml = '<button id="mirror-btn">镜像</button>';
  try {
    fs.mkdirSync(bundle, { recursive: true });
    fs.copyFileSync(path.join(repo, 'relay', 'phone-shell.mjs'), modulePath);
    fs.writeFileSync(path.join(bundle, 'manifest.json'), JSON.stringify({
      schemaVersion: 1, files: { '/index.html': 'index.html', '/accounts.js': 'accounts.js' },
    }));
    fs.writeFileSync(path.join(bundle, 'index.html'), legacyHtml);
    fs.writeFileSync(path.join(bundle, 'accounts.js'), '');
    const { loadPhoneShell } = await import(pathToFileURL(modulePath).href);
    const index = shell => shell.resources.get('/index.html').bytes.toString();
    assert.equal(index(loadPhoneShell()), legacyHtml, 'deployed bundle works without sources');
    for (const file of phoneSourceFiles().values()) {
      const target = path.join(fixture, path.relative(repo, file));
      fs.mkdirSync(path.dirname(target), { recursive: true });
      fs.copyFileSync(file, target);
    }
    const current = index(loadPhoneShell());
    assert.match(current, /id="chat-screen"/);
    assert.doesNotMatch(current, /id="mirror-btn"/);
    assert.equal(index(loadPhoneShell(bundle)), legacyHtml, 'explicit bundles still work from a checkout');
  } finally {
    const resolved = fs.realpathSync.native(fixture);
    assert.equal(path.dirname(resolved), fs.realpathSync.native(os.tmpdir()));
    assert.match(path.basename(resolved), /^linger-phone-checkout-/);
    fs.rmSync(resolved, { recursive: true, maxRetries: 5, retryDelay: 100 });
  }
});

test('phone static assets use the central release across account heartbeats and forged selectors', async () => {
  const shellRoot=fs.mkdtempSync(path.join(os.tmpdir(),'linger-phone-shell-test-'));
  let relay;
  try {
    buildPhoneShell(shellRoot);
    const ctx = await startRelay({ pullWaitMs: 80, offlineAfterMs: 10_000,phoneShellDir:shellRoot });
    relay=ctx.relay;
    const {port}=ctx;
    const aDesk = await registerAccount(ctx, 'assets-a@example.com', 'password-12', 'desktop');
    const aPhone = await loginAccount(ctx, 'assets-a@example.com', 'password-12', 'phone');
    const bDesk = await registerAccount(ctx, 'assets-b@example.com', 'password-12', 'desktop');
    await pull(port, aDesk.token); await pull(port, bDesk.token);
    const state = phone(port, 'GET', '/api/state?s=' + encodeURIComponent(aPhone.token));
    const [requestA] = await pull(port, aDesk.token);
    await desktop(port, 'POST', '/_relay/respond', {
      id: requestA.id, status: 200, contentType: 'application/json', body: '{}',
    }, aDesk.token);
    const response = await state;
    const setCookie = response.headers['set-cookie'][0];
    assert.match(setCookie, /HttpOnly/); assert.match(setCookie, /Secure/); assert.match(setCookie, /SameSite=Lax/);
    const cookie = setCookie.split(';')[0];
    await pull(port, bDesk.token); // B is the newest heartbeat, but this phone belongs to A.
    // The account switcher ships its shell from the relay. Neither account's
    // desktop version may override that central bundle.
    for (const route of ['/phone/', '/app.js?v=latest', '/instructions.js?v=latest', '/instructions.css?v=latest', '/format-assets/linger-interactions.js?v=latest', '/index.html?k=legacy-direct']) {
      const asset = await phone(port, 'GET', route, { headers: { Cookie: cookie } });
      assert.equal(asset.status, 200);
      assert.ok(asset.headers['x-linger-phone-version']);
      if(route.startsWith('/instructions.js'))assert.deepEqual(asset.body,fs.readFileSync(path.join(shellRoot,'instructions.js')));
      assert.deepEqual(await pull(port, aDesk.token), []);
      assert.deepEqual(await pull(port, bDesk.token), []);
    }
    assert.equal((await phone(port, 'GET', '/api/state', { headers: { Cookie: cookie } })).status, 401,
      'The asset selector is not an API credential');
    assert.equal((await phone(port, 'GET', '/format-assets/private.js', { headers: { Cookie: cookie } })).status, 404);
    await pull(port, bDesk.token);
    const tamperedCookie = cookie.slice(0, -1) + (cookie.endsWith('A') ? 'B' : 'A');
    const forged = await phone(port, 'GET', '/index.html?k=legacy-direct', { headers: { Cookie: tamperedCookie } });
    assert.equal(forged.status, 200);
    assert.ok(forged.headers['x-linger-phone-version']);
    assert.deepEqual(await pull(port, aDesk.token), [], 'A forged cookie cannot redirect the central shell');
    assert.deepEqual(await pull(port, bDesk.token), []);
    const probe = await desktop(port, 'POST', '/_relay/respond', { id: 'asset-probe-missing' }, aDesk.token);
    assert.equal(probe.status, 404);
    assert.ok(probe.headers['set-cookie'], 'An authenticated desktop can also obtain its public asset selector');
  } finally {
    if(relay)await relay.close();
    const resolved=fs.realpathSync.native(shellRoot),parent=fs.realpathSync.native(os.tmpdir());
    assert.ok(resolved.startsWith(parent+path.sep)&&path.basename(resolved).startsWith('linger-phone-shell-test-'));
    fs.rmSync(resolved,{recursive:true,maxRetries:5,retryDelay:100});
  }
});

test('a second desktop login kicks the first pull, and the phone follows the new desktop', async () => {
  const ctx = await startSignedIn({ pullWaitMs: 8000, offlineAfterMs: 10_000 });
  const { relay, port } = ctx;
  try {
    const hanging = pullBody(port, ctx.desktopToken);
    await sleep(40);
    const second = await loginAccount(ctx, ctx.email, ctx.password, 'desktop');
    const kicked = await hanging;
    assert.equal(kicked.kicked, true);
    assert.deepEqual(kicked.requests, []);
    const again = await pullBody(port, ctx.desktopToken);
    assert.equal(again.kicked, true);

    const nextPull = pull(port, second.token);
    await sleep(30);
    const still = phoneApi(port, 'GET', '/api/state');
    const [moved] = await nextPull;
    assert.equal(moved.path, '/api/state');
    assert.equal(moved.query, 'relayAuth=1');
    await desktop(port, 'POST', '/_relay/respond', {
      id: moved.id, status: 200, contentType: 'application/json', body: '{"ok":true}',
    }, second.token);
    assert.equal((await still).status, 200);
  } finally {
    await relay.close();
  }
});

test('accounts survive a restart, email codes do not, and the file omits the password', async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'linger-accounts-'));
  const file = path.join(dir, 'accounts.json');
  const first = await startRelay({ accountFile: file });
  try {
    const created = await registerAccount(first, 'keep@example.com', 'password-12', 'desktop');
    assert.equal(typeof created.token, 'string');
  } finally {
    await first.relay.close();
  }
  const saved = fs.readFileSync(file, 'utf8');
  assert.equal(saved.includes('password-12'), false);
  assert.match(saved, /keep@example.com/);
  const second = await startRelay({ accountFile: file });
  try {
    const logged = await loginAccount(second, 'keep@example.com', 'password-12', 'phone');
    assert.equal(typeof logged.token, 'string');
    const stale = await postJson(second.port, '/_account/register', {
      email: 'keep@example.com', password: 'password-12', emailCode: '123456', kind: 'desktop',
    });
    assert.equal(stale.status, 400);
  } finally {
    await second.relay.close();
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('desktop version.json is public, CORS-open, and independent of desktop online', async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'linger-ver-'));
  const file = path.join(dir, 'desktop-version.json');
  const manifest = {
    version: '9.9.9',
    release_notes: 'test',
    files: [
      { type: 'windows', download_url: 'https://example.com/a.exe' },
      { type: 'macos', download_url: 'https://example.com/a.dmg' },
      { type: 'linux', download_url: 'http://example.com/a.AppImage' },
      { type: 'linux', download_url: 'https://example.com/a.AppImage' },
    ],
  };
  fs.writeFileSync(file, JSON.stringify(manifest));
  const { relay, port } = await startRelay({ desktopVersionFile: file });
  try {
    const options = await phone(port, 'OPTIONS', '/desktop/version.json');
    assert.equal(options.status, 204);
    assert.equal(options.headers['access-control-allow-origin'], '*');

    const got = await phone(port, 'GET', '/desktop/version.json');
    assert.equal(got.status, 200);
    assert.equal(got.headers['access-control-allow-origin'], '*');
    assert.deepEqual(json(got), manifest);

    const home = await phone(port, 'GET', '/en/');
    assert.equal(home.status, 200);
    const html = home.body.toString('utf8');
    assert.match(html, /href="https:\/\/example\.com\/a\.exe" data-platform-download="windows"/);
    assert.match(html, /href="https:\/\/example\.com\/a\.dmg" data-platform-download="macos"/);
    assert.match(html, /href="https:\/\/example\.com\/a\.AppImage" data-platform-download="linux"/);
    assert.doesNotMatch(html, /href="http:\/\/example\.com\//);

    // Still works when no desktop has ever pulled.
    assert.equal((await phone(port, 'GET', '/desktop/version.json')).status, 200);
  } finally {
    await relay.close();
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

const ADMIN_SECRET = 'admin-test-secret-01';

function setCookie(res) {
  const raw = res.headers['set-cookie'];
  return Array.isArray(raw) ? raw.join('\n') : String(raw || '');
}

function adminCookie(res) {
  const line = setCookie(res);
  const match = line.match(/linger_admin=([^;\s]+)/);
  assert.ok(match, line);
  return `linger_admin=${match[1]}`;
}

function adminReq(port, method, pathName, { cookie = '', body, headers = {} } = {}) {
  const head = { ...headers };
  if (cookie) head.Cookie = cookie;
  if (body !== undefined) {
    head['Content-Type'] = 'application/json';
    if (head['X-Linger-Admin'] === undefined) head['X-Linger-Admin'] = '1';
  }
  return phone(port, method, pathName, {
    headers: head,
    body: body === undefined ? undefined : JSON.stringify(body),
  });
}

test('admin stays hidden until the password is 8 to 128 characters', async () => {
  const off = await startRelay();
  const short = await startRelay({ adminSecret: 'short' });
  try {
    const hidden = await phone(off.port, 'GET', '/_admin/');
    assert.equal(hidden.status, 404);
    assert.equal(hidden.body.toString().includes('用户名'), false);
    const still = await phone(short.port, 'GET', '/_admin');
    assert.equal(still.status, 404);
    const login = await adminReq(short.port, 'POST', '/_admin/login', {
      body: { username: 'admin', password: 'short' },
    });
    assert.equal(login.status, 404);
  } finally {
    await off.relay.close();
    await short.relay.close();
  }
});

test('admin activation policy defaults off, requires admin authorization and persists both states', async (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'linger-activation-policy-'));
  const accountFile = path.join(dir, 'accounts.json');
  const policyFile = path.join(dir, 'activation-policy.json');
  const adminPath = '/_admin/api/activation-policy';
  const publicPath = '/_relay/activation-policy';
  let relay;
  t.after(async () => {
    await relay?.close();
    fs.rmSync(dir, { recursive: true, force: true });
  });
  for (const [before, after] of [[false, true], [true, false], [false, false]]) {
    const ctx = await startRelay({ adminSecret: ADMIN_SECRET, accountFile });
    relay = ctx.relay;
    const publicState = await request(ctx.port, 'GET', publicPath);
    assert.equal(publicState.status, 200);
    assert.equal(publicState.headers['cache-control'], 'no-store');
    assert.deepEqual(json(publicState), { requireActivationCode: before });
    assert.equal((await request(ctx.port, 'POST', publicPath)).status, 405);
    assert.equal((await adminReq(ctx.port, 'GET', adminPath)).status, 401);
    assert.equal((await adminReq(ctx.port, 'POST', adminPath, { body: { requireActivationCode: after } })).status, 401);
    const page = await request(ctx.port, 'GET', '/_admin/');
    assert.match(page.body.toString(), /id="require-activation-code" type="checkbox" role="switch"/);
    const login = await adminReq(ctx.port, 'POST', '/_admin/login', {
      body: { username: 'admin', password: ADMIN_SECRET },
    });
    assert.equal(login.status, 200);
    const cookie = adminCookie(login);
    assert.equal((await request(ctx.port, 'POST', adminPath, { headers: { cookie } })).status, 403);
    assert.equal((await adminReq(ctx.port, 'POST', adminPath, { cookie, body: { requireActivationCode: 'true' } })).status, 400);
    assert.deepEqual(json(await adminReq(ctx.port, 'GET', adminPath, { cookie })),
      { ok: true, requireActivationCode: before });
    const saved = await adminReq(ctx.port, 'POST', adminPath, { cookie, body: { requireActivationCode: after } });
    assert.deepEqual(json(saved), { ok: true, requireActivationCode: after });
    assert.deepEqual(JSON.parse(fs.readFileSync(policyFile, 'utf8')), { requireActivationCode: after });
    assert.deepEqual(json(await request(ctx.port, 'GET', publicPath)), { requireActivationCode: after });
    await relay.close();
    relay = null;
  }
});

test('admin activation policy can repair unreadable storage and publishes only saved changes', async (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'linger-activation-policy-failure-'));
  const policyFile = path.join(dir, 'activation-policy.json');
  fs.mkdirSync(policyFile);
  const { relay, port } = await startRelay({ adminSecret: ADMIN_SECRET, accountFile: path.join(dir, 'accounts.json') });
  t.after(async () => {
    await relay.close();
    fs.rmSync(dir, { recursive: true, force: true });
  });
  const publicPath = '/_relay/activation-policy';
  const adminPath = '/_admin/api/activation-policy';
  const login = await adminReq(port, 'POST', '/_admin/login', {
    body: { username: 'admin', password: ADMIN_SECRET },
  });
  const cookie = adminCookie(login);
  const enable = () => adminReq(port, 'POST', adminPath, { cookie, body: { requireActivationCode: true } });
  assert.equal((await request(port, 'GET', publicPath)).status, 503);
  assert.deepEqual(json(await adminReq(port, 'GET', adminPath, { cookie })), { ok: true, requireActivationCode: null });
  assert.equal((await enable()).status, 500);
  assert.equal((await request(port, 'GET', publicPath)).status, 503);
  assert.ok(fs.lstatSync(policyFile).isDirectory());
  assert.equal(fs.readdirSync(dir).some(name => name.endsWith('.tmp')), false);
  fs.rmdirSync(policyFile);
  assert.equal((await enable()).status, 200);
  assert.deepEqual(json(await request(port, 'GET', publicPath)), { requireActivationCode: true });
});

test('admin lists registered users without secrets and can disable them', async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'linger-admin-'));
  const file = path.join(dir, 'accounts.json');
  const ctx = await startRelay({ adminSecret: ADMIN_SECRET, accountFile: file });
  try {
    const page = await phone(ctx.port, 'GET', '/_admin/');
    assert.equal(page.status, 200);
    assert.equal(page.headers['content-type'], 'text/html; charset=utf-8');
    assert.equal(page.body.toString().includes('注册用户'), true);
    const html = page.body.toString();
    assert.equal(html.includes('修改密码'), true);
    assert.equal(html.includes('id="open-pw"'), true);
    assert.equal(html.includes('id="pw-sheet"'), true);
    assert.equal(html.includes('class="card stack pw"'), false);
    assert.match(html, /\.list\s*\{[^}]*overflow:\s*auto/);
    assert.equal(page.body.toString().includes('中继在线'), true);
    assert.equal(page.body.toString().includes('桌面会话'), true);
    assert.equal(html.includes('role="dialog"'), true);
    assert.equal(html.includes('aria-pressed'), true);
    assert.equal(html.includes('function adminUserCounts'), true);
    assert.equal(html.includes('function adminLogoutOutcome'), true);
    assert.equal(html.includes('function adminTakeUsers'), true);
    assert.equal(html.includes('function adminDropResponse'), true);
    assert.equal(html.includes('function adminEmptyText'), true);
    assert.equal(html.includes('function adminRunPlaceholder'), true);
    {
      const loadStatus = html.slice(html.indexOf('function loadStatus'), html.indexOf("document.querySelector('.tabs')"));
      assert.equal(loadStatus.includes('replaceChildren'), false);
      assert.equal(loadStatus.includes('adminRunPlaceholder'), true);
    }
    assert.equal(html.includes('function adminTakePassword'), true);
    assert.equal(html.includes("pending.textContent = placeholder"), true);
    assert.equal(html.includes("return childCount > 0 ? '' : '正在读取…'"), true);
    assert.match(html, /th:last-child[\s\S]*position:\s*sticky/);
    assert.match(html, /th:last-child\s*\{[^}]*text-align:\s*right/);
    assert.match(html, /\.ghost\s*\{[^}]*color:\s*var\(--ink\)/);
    assert.match(html, /td:not\(\.is-on\)/);
    assert.equal(page.body.toString().includes('最后一次使用'), true);
    assert.equal(page.body.toString().includes('删除'), true);
    assert.equal(html.includes('按状态筛选'), true);
    assert.equal(html.includes('id="sort"'), true);
    assert.equal(html.includes('下线'), true);
    assert.equal(html.includes('下线只退出当前设备'), false);
    assert.equal(html.includes('下线会退出这个账号已登录的桌面和手机'), true);
    assert.equal(html.includes('data-view="run"'), true);
    assert.equal(html.includes('>运行<'), true);
    assert.equal(page.body.includes(ADMIN_SECRET), false);
    assert.equal(page.headers['x-frame-options'], 'DENY');

    const closed = await adminReq(ctx.port, 'GET', '/_admin/api/users');
    assert.equal(closed.status, 401);

    const wrong = await adminReq(ctx.port, 'POST', '/_admin/login', {
      body: { username: 'admin', password: 'not-the-admin-secret' },
    });
    assert.equal(wrong.status, 401);
    assert.equal(setCookie(wrong).includes('linger_admin='), false);

    const logged = await adminReq(ctx.port, 'POST', '/_admin/login', {
      body: { username: 'Admin', password: ADMIN_SECRET },
      headers: { 'X-Forwarded-Proto': 'https' },
    });
    assert.equal(logged.status, 200);
    const cookieLine = setCookie(logged);
    assert.match(cookieLine, /HttpOnly/);
    assert.match(cookieLine, /SameSite=Strict/);
    assert.match(cookieLine, /Path=\/_admin/);
    assert.match(cookieLine, /Secure/);
    assert.match(cookieLine, /Max-Age=2592000/);
    const cookie = adminCookie(logged);

    const older = await registerAccount(ctx, 'old@example.com', 'password-12', 'desktop');
    const newer = await registerAccount(ctx, 'new@example.com', 'password-12', 'desktop');
    const phoneLogin = await loginAccount(ctx, 'old@example.com', 'password-12', 'phone');
    const listed = await adminReq(ctx.port, 'GET', '/_admin/api/users', { cookie });
    assert.equal(listed.status, 200);
    const raw = listed.body.toString();
    assert.equal(raw.includes('passHash'), false);
    assert.equal(raw.includes('salt'), false);
    assert.equal(raw.includes(older.token), false);
    assert.equal(raw.includes(phoneLogin.token), false);
    const body = json(listed);
    assert.equal(body.username, 'admin');
    assert.deepEqual(body.users.map((user) => user.email), ['new@example.com', 'old@example.com']);
    const old = body.users.find((user) => user.email === 'old@example.com');
    assert.equal(old.disabled, false);
    assert.equal(old.online, false);
    assert.equal(typeof old.lastUsedAt, 'number');
    assert.equal(old.lastUsedAt > 0, true);
    assert.equal(old.sessions.some((session) => session.kind === 'desktop'), true);
    assert.equal(old.sessions.some((session) => session.kind === 'phone'), true);
    assert.equal(old.sessions.some((session) => Object.hasOwn(session, 'hash')), false);
    assert.equal(old.livePhones, 0);
    assert.equal(old.livePhoneAt, 0);

    const forged = await adminReq(ctx.port, 'POST', '/_admin/api/users/disabled', {
      cookie,
      body: { email: 'old@example.com', disabled: true },
      headers: { 'X-Linger-Admin': '' },
    });
    assert.equal(forged.status, 403);
    assert.equal((await loginAccount(ctx, 'old@example.com', 'password-12', 'phone')).email, 'old@example.com');

    const disabled = await adminReq(ctx.port, 'POST', '/_admin/api/users/disabled', {
      cookie,
      body: { email: 'Old@Example.com', disabled: true },
    });
    assert.equal(disabled.status, 200);
    assert.equal(json(disabled).user.disabled, true);
    assert.deepEqual(json(disabled).user.sessions, []);
    const kicked = await pullBody(ctx.port, older.token);
    assert.equal(kicked.kicked, true);
    const blocked = await postJson(ctx.port, '/_account/login', {
      email: 'old@example.com', password: 'password-12', kind: 'phone',
    });
    assert.equal(blocked.status, 401);
    const other = await loginAccount(ctx, 'new@example.com', 'password-12', 'phone');
    assert.equal(other.email, 'new@example.com');
    assert.equal(newer.email, 'new@example.com');

    const missing = await adminReq(ctx.port, 'POST', '/_admin/api/users/disabled', {
      cookie,
      body: { email: 'missing@example.com', disabled: true },
    });
    assert.equal(missing.status, 404);
    const removed = await adminReq(ctx.port, 'POST', '/_admin/api/users/delete', {
      cookie,
      body: { email: 'new@example.com' },
    });
    assert.equal(removed.status, 200);
    const left = json(await adminReq(ctx.port, 'GET', '/_admin/api/users', { cookie }));
    assert.deepEqual(left.users.map((user) => user.email), ['old@example.com']);
    const gone = await postJson(ctx.port, '/_account/login', {
      email: 'new@example.com', password: 'password-12', kind: 'desktop',
    });
    assert.equal(gone.status, 401);
  } finally {
    await ctx.relay.close();
  }

  const again = await startRelay({ adminSecret: ADMIN_SECRET, accountFile: file });
  try {
    const logged = await adminReq(again.port, 'POST', '/_admin/login', {
      body: { username: 'admin', password: ADMIN_SECRET },
    });
    const cookie = adminCookie(logged);
    const listed = json(await adminReq(again.port, 'GET', '/_admin/api/users', { cookie }));
    assert.equal(listed.users.find((user) => user.email === 'old@example.com').disabled, true);
    assert.equal(listed.users.some((user) => user.email === 'new@example.com'), false);
    const saved = fs.readFileSync(file, 'utf8');
    assert.equal(saved.includes('password-12'), false);

    const enabled = await adminReq(again.port, 'POST', '/_admin/api/users/disabled', {
      cookie,
      body: { email: 'old@example.com', disabled: false },
    });
    assert.equal(enabled.status, 200);
    const back = await loginAccount(again, 'old@example.com', 'password-12', 'desktop');
    assert.equal(back.email, 'old@example.com');

    const out = await adminReq(again.port, 'POST', '/_admin/logout', { cookie, body: {} });
    assert.equal(out.status, 200);
    assert.match(setCookie(out), /Max-Age=0/);
    const after = await adminReq(again.port, 'GET', '/_admin/api/users', { cookie });
    assert.equal(after.status, 401);
  } finally {
    await again.relay.close();
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('admin reports how long the desktop has been online', async () => {
  const ctx = await startRelay({
    adminSecret: ADMIN_SECRET,
    pullWaitMs: 40,
    offlineAfterMs: 10_000,
  });
  try {
    const desk = await registerAccount(ctx, 'live@example.com', 'password-12', 'desktop');
    desktopTokens.set(ctx.port, desk.token);
    const logged = await adminReq(ctx.port, 'POST', '/_admin/login', {
      body: { username: 'admin', password: ADMIN_SECRET },
    });
    const cookie = adminCookie(logged);
    await goOnline(ctx.port);
    const live = json(await adminReq(ctx.port, 'GET', '/_admin/api/users', { cookie }));
    const row = live.users.find((user) => user.email === 'live@example.com');
    assert.equal(row.online, true);
    assert.equal(row.onlineSince > 0, true);
    assert.equal(row.lastUsedAt > 0, true);
    ctx.relay._forceOffline();
    await sleep(30);
    const dropped = json(await adminReq(ctx.port, 'GET', '/_admin/api/users', { cookie }));
    const after = dropped.users.find((user) => user.email === 'live@example.com');
    assert.equal(after.online, false);
    assert.equal(after.onlineSince, 0);
    assert.equal(after.lastUsedAt, row.lastUsedAt);
  } finally {
    await ctx.relay.close();
    desktopTokens.delete(ctx.port);
  }
});

test('admin phone count is pages connected now, one login once', async () => {
  const ctx = await startRelay({
    adminSecret: ADMIN_SECRET,
    pullWaitMs: 500,
    desktopTimeoutMs: 5_000,
    offlineAfterMs: 10_000,
  });
  const held = [];
  try {
    const desk = await registerAccount(ctx, 'live@example.com', 'password-12', 'desktop');
    const first = await loginAccount(ctx, 'live@example.com', 'password-12', 'phone');
    const second = await loginAccount(ctx, 'live@example.com', 'password-12', 'phone');
    desktopTokens.set(ctx.port, desk.token);
    const logged = await adminReq(ctx.port, 'POST', '/_admin/login', {
      body: { username: 'admin', password: ADMIN_SECRET },
    });
    const cookie = adminCookie(logged);
    const rowOf = async () => {
      const listed = json(await adminReq(ctx.port, 'GET', '/_admin/api/users', { cookie }));
      return listed.users.find((user) => user.email === 'live@example.com');
    };
    const idle = await rowOf();
    assert.equal(idle.sessions.filter((session) => session.kind === 'phone').length, 2);
    assert.equal(idle.livePhones, 0);
    assert.equal(idle.livePhoneAt, 0);

    await goOnline(ctx.port);
    const hold = async (token) => {
      const pending = openSse(ctx.port, `/api/state?s=${encodeURIComponent(token)}`);
      const reqs = await pull(ctx.port);
      const req = reqs.find((item) => item.path === '/api/state');
      assert.ok(req, 'phone state request should reach the desktop');
      assert.equal(req.query.includes('s='), false);
      assert.equal((await desktop(ctx.port, 'POST', '/_relay/stream', { id: req.id })).status, 200);
      const sse = await pending;
      assert.equal(sse.status, 200);
      held.push(sse);
      return req.id;
    };
    const firstStream = await hold(first.token);
    const one = await rowOf();
    assert.equal(one.livePhones, 1);
    assert.equal(one.livePhoneAt > 0, true);
    assert.equal(JSON.stringify(one).includes(first.token), false);
    assert.equal(JSON.stringify(one).includes(second.token), false);

    await sleep(5);
    assert.equal((await desktop(ctx.port, 'POST', '/_relay/frames', {
      id: firstStream,
      frames: ['event: ping\ndata: {}\n\n'],
    })).status, 200);
    const touched = await rowOf();
    assert.equal(touched.livePhones, 1);
    assert.equal(touched.livePhoneAt > one.livePhoneAt, true);

    await hold(first.token);
    const sameLogin = await rowOf();
    assert.equal(sameLogin.livePhones, 1);

    await hold(second.token);
    const both = await rowOf();
    assert.equal(both.livePhones, 2);

    for (const sse of held) sse.destroy();
    await sleep(40);
    const dropped = await rowOf();
    assert.equal(dropped.livePhones, 0);
    assert.equal(dropped.livePhoneAt, 0);
    assert.equal(dropped.sessions.filter((session) => session.kind === 'phone').length, 2);
  } finally {
    for (const sse of held) sse.destroy();
    desktopTokens.delete(ctx.port);
    await ctx.relay.close();
  }
});

test('admin signs a user out without disabling the account', async () => {
  const ctx = await startRelay({ adminSecret: ADMIN_SECRET });
  try {
    const desk = await registerAccount(ctx, 'live@example.com', 'password-12', 'desktop');
    const handset = await loginAccount(ctx, 'live@example.com', 'password-12', 'phone');
    desktopTokens.set(ctx.port, desk.token);
    await goOnline(ctx.port);
    const logged = await adminReq(ctx.port, 'POST', '/_admin/login', {
      body: { username: 'admin', password: ADMIN_SECRET },
    });
    const cookie = adminCookie(logged);
    const forged = await adminReq(ctx.port, 'POST', '/_admin/api/users/sign-out', {
      cookie,
      body: { email: 'live@example.com' },
      headers: { 'X-Linger-Admin': '' },
    });
    assert.equal(forged.status, 403);
    const missing = await adminReq(ctx.port, 'POST', '/_admin/api/users/sign-out', {
      cookie,
      body: { email: 'missing@example.com' },
    });
    assert.equal(missing.status, 404);
    const before = json(await adminReq(ctx.port, 'GET', '/_admin/api/users', { cookie }));
    assert.equal(before.users.find((item) => item.email === 'live@example.com').online, true);
    const signed = await adminReq(ctx.port, 'POST', '/_admin/api/users/sign-out', {
      cookie,
      body: { email: 'Live@Example.com' },
    });
    assert.equal(signed.status, 200);
    const user = json(signed).user;
    assert.equal(user.email, 'live@example.com');
    assert.equal(user.disabled, false);
    assert.deepEqual(user.sessions, []);
    const kicked = await pullBody(ctx.port, desk.token);
    assert.equal(kicked.kicked, true);
    const phoneGone = await phone(ctx.port, 'GET', `/api/state?s=${encodeURIComponent(handset.token)}`);
    assert.equal(phoneGone.status, 401);
    const again = await loginAccount(ctx, 'live@example.com', 'password-12', 'phone');
    assert.equal(again.email, 'live@example.com');
    const listed = json(await adminReq(ctx.port, 'GET', '/_admin/api/users', { cookie }));
    const row = listed.users.find((item) => item.email === 'live@example.com');
    assert.equal(row.disabled, false);
    assert.equal(row.online, false);
    assert.equal(row.onlineSince, 0);
  } finally {
    desktopTokens.delete(ctx.port);
    await ctx.relay.close();
  }
});

test('a desktop post already reading its body cannot mark the lane online after kick', async () => {
  const ctx = await startRelay({ adminSecret: ADMIN_SECRET, offlineAfterMs: 10_000 });
  try {
    const desk = await registerAccount(ctx, 'live@example.com', 'password-12', 'desktop');
    desktopTokens.set(ctx.port, desk.token);
    await goOnline(ctx.port);
    const logged = await adminReq(ctx.port, 'POST', '/_admin/login', {
      body: { username: 'admin', password: ADMIN_SECRET },
    });
    const cookie = adminCookie(logged);
    const before = json(await adminReq(ctx.port, 'GET', '/_admin/api/users', { cookie }));
    assert.equal(before.users.find((item) => item.email === 'live@example.com').online, true);

    const payload = JSON.stringify({ id: 'no-such', status: 200, contentType: 'application/json', body: '{}' });
    let finish = null;
    const late = new Promise((resolve, reject) => {
      const req = http.request({
        host: '127.0.0.1',
        port: ctx.port,
        method: 'POST',
        path: '/_relay/respond',
        headers: {
          Authorization: `Bearer ${desk.token}`,
          'Content-Type': 'application/json',
          'Content-Length': Buffer.byteLength(payload),
        },
      }, (res) => {
        const chunks = [];
        res.on('data', (chunk) => chunks.push(chunk));
        res.on('end', () => resolve({ status: res.statusCode, body: Buffer.concat(chunks) }));
      });
      req.on('error', reject);
      req.write(payload.slice(0, 1));
      finish = () => req.end(payload.slice(1));
    });
    await sleep(40);
    const signed = await adminReq(ctx.port, 'POST', '/_admin/api/users/sign-out', {
      cookie,
      body: { email: 'live@example.com' },
    });
    assert.equal(signed.status, 200);
    finish();
    const responded = await late;
    assert.equal(responded.status, 401);
    assert.equal(json(responded).error, 'kicked');
    const listed = json(await adminReq(ctx.port, 'GET', '/_admin/api/users', { cookie }));
    const row = listed.users.find((item) => item.email === 'live@example.com');
    assert.equal(row.online, false);
    assert.equal(row.onlineSince, 0);
    const status = json(await adminReq(ctx.port, 'GET', '/_admin/api/status', { cookie }));
    assert.equal(status.onlineDesktops, 0);
  } finally {
    desktopTokens.delete(ctx.port);
    await ctx.relay.close();
  }
});

test('kicking a desktop ends that account’s phone event stream', async () => {
  const ctx = await startRelay({ adminSecret: ADMIN_SECRET, offlineAfterMs: 10_000 });
  try {
    const desk = await registerAccount(ctx, 'live@example.com', 'password-12', 'desktop');
    const handset = await loginAccount(ctx, 'live@example.com', 'password-12', 'phone');
    desktopTokens.set(ctx.port, desk.token);
    await goOnline(ctx.port);
    const sseP = openSse(ctx.port, `/api/events?client=p1&s=${encodeURIComponent(handset.token)}`);
    const [req] = await pull(ctx.port);
    assert.equal(req.path, '/api/events');
    assert.equal((await desktop(ctx.port, 'POST', '/_relay/stream', { id: req.id })).status, 200);
    const sse = await sseP;
    const logged = await adminReq(ctx.port, 'POST', '/_admin/login', {
      body: { username: 'admin', password: ADMIN_SECRET },
    });
    const cookie = adminCookie(logged);
    const started = Date.now();
    const signed = await adminReq(ctx.port, 'POST', '/_admin/api/users/sign-out', {
      cookie,
      body: { email: 'live@example.com' },
    });
    assert.equal(signed.status, 200);
    await sse.waitEnd();
    assert.ok(Date.now() - started < 2_000, 'event stream should end when the desktop is kicked');
    const listed = json(await adminReq(ctx.port, 'GET', '/_admin/api/users', { cookie }));
    assert.equal(listed.users.find((item) => item.email === 'live@example.com').online, false);
  } finally {
    desktopTokens.delete(ctx.port);
    await ctx.relay.close();
  }
});

test('admin runtime status shows the release and hides mail secrets', async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'linger-admin-status-'));
  const missing = path.join(dir, 'missing.json');
  const bad = path.join(dir, 'bad.json');
  fs.writeFileSync(bad, '{');
  const live = await startRelay({ adminSecret: ADMIN_SECRET, desktopVersionFile: RELEASE_EXAMPLE });
  const quiet = await startRelay({
    adminSecret: ADMIN_SECRET,
    sendMail: undefined,
    desktopVersionFile: missing,
  });
  const broken = await startRelay({ adminSecret: ADMIN_SECRET, desktopVersionFile: bad });
  try {
    const closed = await adminReq(live.port, 'GET', '/_admin/api/status');
    assert.equal(closed.status, 401);

    const logged = await adminReq(live.port, 'POST', '/_admin/login', {
      body: { username: 'admin', password: ADMIN_SECRET },
    });
    const cookie = adminCookie(logged);
    const desk = await registerAccount(live, 'live@example.com', 'password-12', 'desktop');
    desktopTokens.set(live.port, desk.token);
    await goOnline(live.port);
    const listed = await adminReq(live.port, 'GET', '/_admin/api/status', { cookie });
    const raw = listed.body.toString();
    assert.equal(raw.includes('passHash'), false);
    assert.equal(raw.includes(ADMIN_SECRET), false);
    assert.equal(raw.includes('LINGER_SMTP'), false);
    assert.equal(raw.includes(missing), false);
    const status = json(listed);
    assert.equal(status.mail, true);
    assert.equal(status.onlineDesktops, 1);
    assert.equal(status.queued, 0);
    assert.equal(status.startedAt > 0, true);
    assert.equal(typeof status.desktop.version, 'string');
    assert.equal(status.desktop.version.length > 0, true);
    assert.equal(status.desktop.downloadUrl.startsWith('https://'), true);
    assert.equal(typeof status.desktop.notes, 'string');
    assert.equal(status.desktopError, '');

    const quietLogin = await adminReq(quiet.port, 'POST', '/_admin/login', {
      body: { username: 'admin', password: ADMIN_SECRET },
    });
    const off = json(await adminReq(quiet.port, 'GET', '/_admin/api/status', { cookie: adminCookie(quietLogin) }));
    assert.equal(off.mail, false);
    assert.equal(off.desktop, null);
    assert.equal(off.desktopError, 'missing');
    assert.equal(off.onlineDesktops, 0);

    const brokenLogin = await adminReq(broken.port, 'POST', '/_admin/login', {
      body: { username: 'admin', password: ADMIN_SECRET },
    });
    const invalid = json(await adminReq(broken.port, 'GET', '/_admin/api/status', { cookie: adminCookie(brokenLogin) }));
    assert.equal(invalid.desktop, null);
    assert.equal(invalid.desktopError, 'invalid');
  } finally {
    desktopTokens.delete(live.port);
    await live.relay.close();
    await quiet.relay.close();
    await broken.relay.close();
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('admin login locks an address after eight wrong secrets', async () => {
  const { relay, port } = await startRelay({ adminSecret: ADMIN_SECRET });
  try {
    const headers = { 'X-Real-IP': '203.0.113.44' };
    for (let i = 0; i < 8; i += 1) {
      const res = await adminReq(port, 'POST', '/_admin/login', {
        body: { username: 'admin', password: `wrong-${i}` },
        headers,
      });
      assert.equal(res.status, 401, `attempt ${i}`);
    }
    const locked = await adminReq(port, 'POST', '/_admin/login', {
      body: { username: 'admin', password: ADMIN_SECRET },
      headers,
    });
    assert.equal(locked.status, 429);
    const other = await adminReq(port, 'POST', '/_admin/login', {
      body: { username: 'admin', password: ADMIN_SECRET },
      headers: { 'X-Real-IP': '203.0.113.45' },
    });
    assert.equal(other.status, 200);
  } finally {
    await relay.close();
  }
});

test('changing the admin password replaces the old one and survives a restart', async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'linger-admin-pw-'));
  const adminFile = path.join(dir, 'admin.json');
  const next = 'new-password-1';
  const first = await startRelay({ adminSecret: ADMIN_SECRET, adminUser: 'Admin', adminFile });
  try {
    const logged = await adminReq(first.port, 'POST', '/_admin/login', {
      body: { username: 'admin', password: ADMIN_SECRET },
    });
    assert.equal(logged.status, 200);
    const cookie = adminCookie(logged);
    const wrongName = await adminReq(first.port, 'POST', '/_admin/login', {
      body: { username: 'root', password: ADMIN_SECRET },
    });
    assert.equal(wrongName.status, 401);

    const bad = await adminReq(first.port, 'POST', '/_admin/api/password', {
      cookie,
      body: { current: 'not-the-password', next },
    });
    assert.equal(bad.status, 401);
    const same = await adminReq(first.port, 'POST', '/_admin/api/password', {
      cookie,
      body: { current: ADMIN_SECRET, next: ADMIN_SECRET },
    });
    assert.equal(same.status, 400);
    const tiny = await adminReq(first.port, 'POST', '/_admin/api/password', {
      cookie,
      body: { current: ADMIN_SECRET, next: 'short' },
    });
    assert.equal(tiny.status, 400);
    const changed = await adminReq(first.port, 'POST', '/_admin/api/password', {
      cookie,
      body: { current: ADMIN_SECRET, next },
    });
    assert.equal(changed.status, 200);
    const still = await adminReq(first.port, 'GET', '/_admin/api/users', { cookie });
    assert.equal(still.status, 200);
    const old = await adminReq(first.port, 'POST', '/_admin/login', {
      body: { username: 'admin', password: ADMIN_SECRET },
    });
    assert.equal(old.status, 401);
    const neu = await adminReq(first.port, 'POST', '/_admin/login', {
      body: { username: 'admin', password: next },
    });
    assert.equal(neu.status, 200);
    const saved = fs.readFileSync(adminFile, 'utf8');
    assert.equal(saved.includes(ADMIN_SECRET), false);
    assert.equal(saved.includes(next), false);
    assert.match(saved, /"username":"admin"/);
  } finally {
    await first.relay.close();
  }

  const again = await startRelay({ adminSecret: ADMIN_SECRET, adminFile });
  try {
    const old = await adminReq(again.port, 'POST', '/_admin/login', {
      body: { username: 'admin', password: ADMIN_SECRET },
    });
    assert.equal(old.status, 401);
    const neu = await adminReq(again.port, 'POST', '/_admin/login', {
      body: { username: 'admin', password: next },
    });
    assert.equal(neu.status, 200);
  } finally {
    await again.relay.close();
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('admin list counts keep a disabled user who is still online', () => {
  const users = [
    { email: 'live@example.com', disabled: true, online: true },
    { email: 'paused@example.com', disabled: true, online: false },
    { email: 'quiet@example.com', disabled: false, online: false },
  ];
  const counts = adminUserCounts(users);
  assert.equal(counts.all, 3);
  assert.equal(counts.disabled, 2);
  assert.equal(counts.online, 1);
  assert.equal(counts.offline, 2);
  assert.equal(adminUserMatches(users[0], 'disabled'), true);
  assert.equal(adminUserMatches(users[0], 'online'), true);
  assert.equal(adminUserMatches(users[0], 'offline'), false);

  const ok = adminUsersOutcome(200, { users, username: 'admin' });
  assert.equal(ok.login, false);
  assert.equal(ok.appError, '');
  assert.equal(ok.users.length, 3);
  assert.equal(ok.username, 'admin');
  const bad = adminUsersOutcome(500, {});
  assert.equal(bad.login, false);
  assert.equal(bad.appError, '名单没有读出来');
  const gone = adminUsersOutcome(401, { error: 'unauthorized' });
  assert.equal(gone.login, true);

  assert.deepEqual(adminLogoutOutcome(200), { login: true, appError: '' });
  assert.equal(adminLogoutOutcome(500).login, false);
  assert.equal(adminLogoutOutcome(500).appError, '没有退出');
  assert.equal(adminLogoutOutcome(0).login, false);

  assert.equal(adminStatusOutcome(200, { ok: true }).runError, '');
  assert.equal(adminStatusOutcome(503, null).runError, '运行情况没有读出来');
  assert.equal(adminStatusOutcome(401, {}).login, true);

  const left = adminNextEpoch(0);
  assert.equal(left, 1);
  const stale = adminTakeUsers(0, left, 200, { users, username: 'admin' });
  assert.equal(stale.ignore, true);
  assert.equal(stale.users, undefined);
  const fresh = adminTakeUsers(left, left, 200, { users, username: 'admin' });
  assert.equal(fresh.ignore, false);
  assert.equal(fresh.users.length, 3);
  assert.equal(adminTakeStatus(0, left, 200, { ok: true }).ignore, true);
  assert.equal(adminTakeStatus(left, left, 503, null).runError, '运行情况没有读出来');

  assert.equal(adminDropResponse(1, 2, 0, 0), true);
  assert.equal(adminDropResponse(2, 2, 0, 1), true);
  assert.equal(adminDropResponse(2, 2, 1, 1), false);
  const older = adminTakeUsers(1, 2, 200, { users, username: 'admin' });
  assert.equal(older.ignore, true);
  assert.equal(older.users, undefined);
  const loggedOut = adminTakeUsers(2, 2, 200, { users, username: 'admin' }, 0, 1);
  assert.equal(loggedOut.ignore, true);
  const current = adminTakeUsers(2, 2, 200, { users, username: 'admin' }, 1, 1);
  assert.equal(current.ignore, false);
  assert.equal(current.users.length, 3);
  assert.equal(adminTakeStatus(1, 2, 200, { ok: true }, 1, 1).ignore, true);
  assert.equal(adminTakeStatus(2, 2, 503, null, 1, 1).runError, '运行情况没有读出来');

  assert.equal(adminEmptyText(0, 0, 0), '还没有注册用户');
  assert.equal(adminEmptyText(3, 1, 0), '当前筛选下没有用户');
  assert.equal(adminEmptyText(3, 0, 0), '没有匹配的用户');
  assert.equal(adminEmptyText(3, 3, 1), '');
  assert.equal(adminRunPlaceholder(0), '正在读取…');
  assert.equal(adminRunPlaceholder(2), '');

  assert.equal(adminTakePassword(1, 2, 200, { ok: true }).ignore, true);
  const saved = adminTakePassword(2, 2, 200, { ok: true });
  assert.equal(saved.ignore, false);
  assert.equal(saved.ok, true);
  assert.equal(saved.message, '密码已更新');
  assert.equal(adminTakePassword(2, 2, 401, { error: 'unauthorized' }).login, true);
  assert.equal(adminTakePassword(2, 2, 401, { error: '当前密码不正确' }).message, '当前密码不正确');
  assert.equal(adminTakePassword(2, 2, 400, {}).message, '没有改成');
});

test('desktop version.json rejects a file without version', async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'linger-ver-bad-'));
  const file = path.join(dir, 'desktop-version.json');
  fs.writeFileSync(file, JSON.stringify({ release_notes: 'x', files: [] }));
  const { relay, port } = await startRelay({ desktopVersionFile: file });
  try {
    const got = await phone(port, 'GET', '/desktop/version.json');
    assert.equal(got.status, 500);
    assert.equal(json(got).error, 'version_invalid');
  } finally {
    await relay.close();
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('quick commands belong to the desktop account and survive only after they hit disk', async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'linger-commands-'));
  const commandFile = path.join(dir, 'user-commands.json');
  const accountFile = path.join(dir, 'accounts.json');
  const ctx = await startRelay({ adminSecret: ADMIN_SECRET, accountFile, commandFile });
  try {
    const owner = await registerAccount(ctx, 'owner@example.com', 'password-12', 'desktop');
    const other = await registerAccount(ctx, 'other@example.com', 'password-12', 'desktop');
    const phoneSession = await loginAccount(ctx, 'owner@example.com', 'password-12', 'phone');
    const anon = await phone(ctx.port, 'GET', '/_account/commands');
    assert.equal(anon.status, 401);

    const phoneGet = await request(ctx.port, 'GET', '/_account/commands', {
      headers: { Authorization: `Bearer ${phoneSession.token}` },
    });
    assert.equal(phoneGet.status, 403);
    const phonePut = await request(ctx.port, 'PUT', '/_account/commands', {
      headers: { Authorization: `Bearer ${phoneSession.token}`, 'Content-Type': 'application/json' },
      body: JSON.stringify({ commands: [{ text: 'no' }] }),
    });
    assert.equal(phonePut.status, 403);

    const empty = await request(ctx.port, 'GET', '/_account/commands', {
      headers: { Authorization: `Bearer ${owner.token}` },
    });
    assert.equal(empty.status, 200);
    assert.equal(json(empty).updatedAt, 0);
    assert.deepEqual(json(empty).commands, []);

    const saved = await request(ctx.port, 'PUT', '/_account/commands', {
      headers: { Authorization: `Bearer ${owner.token}`, 'Content-Type': 'application/json' },
      body: JSON.stringify({ commands: [{ id: 'c_keep', text: '  审查  ' }, { id: 'c_keep', text: '第二条' }, { text: '   ' }] }),
    });
    assert.equal(saved.status, 200);
    const wrote = json(saved);
    assert.equal(wrote.updatedAt > 0, true);
    assert.equal(wrote.commands[0].id, 'c_keep');
    assert.equal(wrote.commands[0].text, '审查');
    assert.notEqual(wrote.commands[1].id, 'c_keep');
    assert.equal(wrote.commands.length, 2);
    const disk = fs.readFileSync(commandFile, 'utf8');
    assert.equal(disk.includes('审查'), true);
    assert.equal(disk.includes(owner.userId), true);

    const theirs = await request(ctx.port, 'GET', '/_account/commands', {
      headers: { Authorization: `Bearer ${other.token}` },
    });
    assert.equal(theirs.status, 200);
    assert.equal(json(theirs).updatedAt, 0);
    assert.equal(json(theirs).commands.some((item) => item.text === '审查'), false);

    const cleared = await request(ctx.port, 'PUT', '/_account/commands', {
      headers: { Authorization: `Bearer ${owner.token}`, 'Content-Type': 'application/json' },
      body: JSON.stringify({ commands: [] }),
    });
    assert.equal(cleared.status, 200);
    assert.equal(json(cleared).updatedAt > wrote.updatedAt, true);
    assert.deepEqual(json(cleared).commands, []);

    const tooMany = await request(ctx.port, 'PUT', '/_account/commands', {
      headers: { Authorization: `Bearer ${owner.token}`, 'Content-Type': 'application/json' },
      body: JSON.stringify({ commands: Array.from({ length: 41 }, (_, i) => ({ text: `n${i}` })) }),
    });
    assert.equal(tooMany.status, 400);

    const kickedLogin = await loginAccount(ctx, 'owner@example.com', 'password-12', 'desktop');
    const kicked = await request(ctx.port, 'GET', '/_account/commands', {
      headers: { Authorization: `Bearer ${owner.token}` },
    });
    assert.equal(kicked.status, 401);
    assert.equal(json(kicked).error, 'kicked');
    const still = await request(ctx.port, 'GET', '/_account/commands', {
      headers: { Authorization: `Bearer ${kickedLogin.token}` },
    });
    assert.equal(still.status, 200);
    assert.deepEqual(json(still).commands, []);

    const logged = await adminReq(ctx.port, 'POST', '/_admin/login', {
      body: { username: 'admin', password: ADMIN_SECRET },
    });
    const removed = await adminReq(ctx.port, 'POST', '/_admin/api/users/delete', {
      cookie: adminCookie(logged),
      body: { email: 'owner@example.com' },
    });
    assert.equal(removed.status, 200);
    const after = fs.readFileSync(commandFile, 'utf8');
    assert.equal(after.includes(owner.userId), false);
    assert.equal(after.includes('审查'), false);
  } finally {
    await ctx.relay.close();
    fs.rmSync(dir, { recursive: true, force: true });
  }
});


test('connection metadata restores only a missing identity from the authenticated owner', async () => {
  const ctx = await startSignedIn({ pullWaitMs: 40 });
  try {
    const owner = json(await request(ctx.port, 'GET', '/_account/me', { headers: { Authorization: 'Bearer ' + ctx.desktopToken } })).userId;
    const base = { ok: true, workspaceId: 'legacy-workspace', generation: 1, capabilities: ['workspace-guard-v1'] };
    await goOnline(ctx.port);
    async function connection(metadata) {
      const pending = phoneApi(ctx.port, 'GET', '/api/connection?relayUserId=forged&userId=forged');
      const [req] = await pull(ctx.port);
      await desktop(ctx.port, 'POST', '/_relay/respond', { id: req.id, status: 200, contentType: 'application/json', body: JSON.stringify(metadata) });
      const response = await pending;
      assert.equal(Number(response.headers['content-length']), response.body.length);
      return json(response);
    }
    for (const missing of [{ userId: null }, { userId: '' }, {}]) {
      const metadata = await connection({ ...base, ...missing });
      assert.equal(metadata.userId, owner);
      assert.equal(metadata.identitySource, 'authenticated-relay');
      assert.equal(metadata.desktopUserId, missing.userId ?? null);
    }
    assert.deepEqual(await connection({ ...base, userId: owner }), { ...base, userId: owner });
    const wrong = await connection({ ...base, userId: 'another-user' });
    assert.equal(wrong.userId, 'another-user');
    assert.equal(wrong.identitySource, undefined, 'A real identity conflict is never repaired');
    for (const unguarded of [{ capabilities: [] }, { generation: 0 }, { workspaceId: '' }, { ok: false }]) {
      assert.equal((await connection({ ...base, userId: null, ...unguarded })).userId, null);
    }
  } finally { await ctx.relay.close(); }
});

test('optional startup identity probe runs once per owner and accepts only its desktop response', async () => {
  const logs = [], ctx = await startSignedIn({ pullWaitMs: 40, probeConnectionOnPull: true, log: (...args) => logs.push(args) });
  try {
    const [probe] = await pull(ctx.port);
    assert.match(probe.id, /^identity-probe-/);
    assert.equal(probe.path, '/api/connection');
    const other = await registerAccount(ctx, 'startup-other@example.com', 'password-12', 'desktop');
    assert.equal((await desktop(ctx.port, 'POST', '/_relay/respond', { id: probe.id, body: '{}' }, other.token)).status, 404);
    assert.equal((await desktop(ctx.port, 'POST', '/_relay/respond', { id: probe.id, status: 200, body: JSON.stringify({ ok: true, userId: null, workspaceId: 'legacy', generation: 1, capabilities: ['workspace-guard-v1'] }) })).status, 200);
    assert.deepEqual(await pull(ctx.port), []);
    const logged = JSON.parse(logs.find(args => args[0] === 'desktop_connection_identity')[1]);
    assert.equal(logged.reported, null);
    assert.equal(logged.matches, false);
    assert.equal(logged.guarded, true);
    assert.equal(logged.effectiveMatches, true);
    assert.match(logged.owner, /^[a-f0-9]{12}$/);
    assert.equal(JSON.stringify(logs).includes(ctx.desktopToken), false);
  } finally { await ctx.relay.close(); }
});

test('desktop connection self-check is authenticated, read-only and stays in its owner lane', async () => {
  const ctx = await startSignedIn({ pullWaitMs: 40 });
  try {
    assert.equal((await request(ctx.port, 'GET', '/_relay/connection')).status, 401);
    assert.equal((await desktop(ctx.port, 'GET', '/_relay/connection', undefined, ctx.phoneToken)).status, 401);
    assert.equal((await desktop(ctx.port, 'GET', '/_relay/connection')).status, 503);
    await goOnline(ctx.port);
    const other = await registerAccount(ctx, 'connection-other@example.com', 'password-12', 'desktop');
    const pending = desktop(ctx.port, 'GET', '/_relay/connection');
    const [probe] = await pull(ctx.port);
    assert.equal(probe.path, '/api/connection');
    assert.equal(probe.method, 'GET');
    assert.equal(probe.query, 'relayAuth=1');
    assert.equal((await desktop(ctx.port, 'POST', '/_relay/respond', { id: probe.id, body: '{}' }, other.token)).status, 404);
    const metadata = { ok: true, userId: 'fixture-owner', workspaceId: 'fixture-workspace', generation: 1 };
    await desktop(ctx.port, 'POST', '/_relay/respond', { id: probe.id, status: 200, contentType: 'application/json', body: JSON.stringify(metadata) });
    const response = await pending;
    assert.equal(response.status, 200);
    assert.deepEqual(json(response), metadata);
    assert.equal(response.headers['cache-control'], 'no-store');
  } finally { await ctx.relay.close(); }
});

test('account identity inspection preserves sessions and distinguishes device kinds', async () => {
  const ctx = await startSignedIn();
  try {
    const me = token => request(ctx.port, 'GET', '/_account/me', { headers: { Authorization: `Bearer ${token}` } });
    const desk = await me(ctx.desktopToken);
    const handset = await me(ctx.phoneToken);
    assert.equal(desk.status, 200);
    assert.equal(handset.status, 200);
    assert.equal(json(desk).kind, 'desktop');
    assert.equal(json(handset).kind, 'phone');
    assert.equal(json(desk).userId, json(handset).userId);
    assert.equal(json(desk).email, ctx.email);
    assert.equal(desk.headers['cache-control'], 'no-store');
    assert.equal('token' in json(desk), false);
    assert.equal((await me(ctx.desktopToken)).status, 200);
    assert.equal((await me(ctx.phoneToken)).status, 200);
    assert.equal((await me('invalid')).status, 401);
    const missing = await request(ctx.port, 'GET', '/_account/me');
    assert.equal(json(missing).error, 'credential_required');
    await loginAccount(ctx, ctx.email, ctx.password, 'desktop');
    assert.equal(json(await me(ctx.desktopToken)).error, 'session_replaced');
    assert.equal((await me(ctx.phoneToken)).status, 200);
    await postJson(ctx.port, '/_account/logout', {}, { Authorization: `Bearer ${ctx.phoneToken}` });
    assert.equal((await me(ctx.phoneToken)).status, 401);
  } finally { await ctx.relay.close(); }
});
