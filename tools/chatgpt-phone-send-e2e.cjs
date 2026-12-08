// Explicit opt-in: submit one short prompt through the running mobile UI and
// verify both the native user bubble and the returned assistant message.
'use strict';
const fs = require('node:fs');
const path = require('node:path');
const assert = require('node:assert/strict');
const { evaluate } = require('./chatgpt-desktop-probe.cjs');
if (!process.argv.includes('--send-probe')) throw Error('Use --send-probe to run the real account submission');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const settings = JSON.parse(fs.readFileSync(path.join(process.env.APPDATA, 'com.linger.app/settings.json'), 'utf8'));
const origin = 'http://127.0.0.1:' + settings.mobileSyncPort;
const token = settings.mobileSyncToken;
const auth = encodeURIComponent(token);
const api = async (route, body) => {
  const response = await fetch(origin + route + (route.includes('?') ? '&' : '?') + 'k=' + auth, {
    signal: AbortSignal.timeout(60000), ...(body === undefined ? {} : {
      method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body),
    }),
  });
  const value = await response.json();
  if (!response.ok || value.ok === false) throw Error(value.error || 'HTTP ' + response.status);
  return value;
};
const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
const prompt = 'Linger 手机发送回归探针 ' + Date.now() + '：请只回复 OK，不调用工具。';
let sid, phase = 'create', browser;
(async () => {
  const created = await api('/api/chatgpt/create', { cwd: path.resolve(__dirname, '..') });
  sid = created.sessionId;
  assert.ok(sid);
  browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless: true });
  const page = await browser.newPage();
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.setViewport({ width: 390, height: 844, isMobile: true });
  await page.evaluateOnNewDocument(() => localStorage.setItem('linger.mobile.clientEngine.v1', 'chatgpt'));
  phase = 'mobile session';
  await page.goto(origin + '/#k=' + auth, { waitUntil: 'domcontentloaded', timeout: 30000 });
  await page.waitForSelector(`.session-item[data-session-id="${sid}"]`, { timeout: 30000 });
  await page.$eval(`.session-item[data-session-id="${sid}"]`, node => node.click());
  await page.waitForSelector('#chat-screen:not([hidden])');
  await page.type('#input', prompt);
  const imageProbe = process.argv.includes('--image-probe');
  if (imageProbe) {
    await (await page.$('#attach-input')).uploadFile(path.join(__dirname, '../frontend/assets/linger-icon.png'));
    await page.waitForSelector('#attach-strip:not([hidden])');
  }
  await page.waitForFunction(() => !document.getElementById('send-btn').disabled);
  const reply = page.waitForResponse(response => response.request().method() === 'POST' && new URL(response.url()).pathname === '/api/reply', { timeout: 60000 });
  phase = 'send';
  const started = Date.now();
  await page.$eval('#send-btn', node => node.click());
  const response = await reply;
  let result = await response.json();
  const initialAckMs = Date.now() - started;
  assert.ok([200, 202].includes(response.status()), result.error);
  const receiptId = result.requestId;
  while (result.pending) {
    assert.ok(Date.now() - started < 180000, 'Receipt must eventually resolve');
    await pause(1500);
    result = await api('/api/reply-status?requestId=' + encodeURIComponent(receiptId) + '&sessionId=' + encodeURIComponent(sid));
  }
  assert.equal(result.ok, true, result.error);
  assert.equal(!!result.queued, false, 'This test must exercise a real desktop submission');
  const sendLatencyMs = Date.now() - started;
  phase = 'native bubble';
  const nativeCount = await evaluate(`Array.from(document.querySelectorAll("[data-markdown-text-tone='user-message']"))
    .filter(node => node.textContent.includes(${JSON.stringify(prompt)})).length`);
  assert.equal(nativeCount, 1, 'Exactly one native user bubble confirms the click committed');
  phase = 'assistant reply';
  let state, session, answered = false;
  const deadline = Date.now() + 90000;
  while (Date.now() < deadline) {
    state = await api('/api/state?view=' + encodeURIComponent(sid));
    session = state.activeSession;
    const users = (session?.messages || []).filter(row => row.role === 'user' &&
      (imageProbe ? String(row.body || '').includes(prompt) : row.body === prompt));
    assert.equal(users.length, 1, 'The phone transcript contains one user message');
    answered = (session?.messages || []).some(row => row.role === 'assistant' && /OK/i.test(row.body || ''));
    if (answered) break;
    await pause(1000);
  }
  assert.equal(answered, true, 'A real assistant response returns to the phone');
  assert.deepEqual(errors, []);
  const summary = { ok: true, viewport: '390x844', initialAckMs, receiptUsed: !!receiptId, imageProbe, sendLatencyMs, nativeUserBubbles: nativeCount,
    phoneUserBubbles: 1, assistantReplyReceived: true, pageErrors: errors.length, promptsSent: 1, sessionId: sid };
  fs.writeFileSync(path.join(__dirname, '../.linger-recon/' + (receiptId ? 'chatgpt-reply-receipt-e2e.json' : 'chatgpt-phone-send-e2e.json')), JSON.stringify(summary, null, 2));
  console.log(JSON.stringify(summary));
})().catch(error => {
  console.error(('[' + phase + '] ' + error.message).replaceAll(auth, '<redacted>').replaceAll(token, '<redacted>'));
  process.exitCode = 1;
}).finally(async () => {
  if (browser) await browser.close();
  // Keep a successful real test conversation reviewable. Only an unused draft
  // is disposable; never delete a thread whose submission was ambiguous.
  if (sid && phase === 'mobile session') await api('/api/sessions/delete', { sessionIds: [sid] }).catch(() => {});
});
