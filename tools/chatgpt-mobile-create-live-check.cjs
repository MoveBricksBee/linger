// Actual phone creation through the running HTTP server. Sends no model prompts.
'use strict';
const fs = require('node:fs');
const path = require('node:path');
const assert = require('node:assert/strict');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const { evaluate } = require('./chatgpt-desktop-probe.cjs');
const settings = JSON.parse(fs.readFileSync(path.join(process.env.APPDATA, 'com.linger.app/settings.json'), 'utf8'));
const origin = 'http://127.0.0.1:' + settings.mobileSyncPort;
const auth = encodeURIComponent(settings.mobileSyncToken);
const created = new Set();
let phase = 'initial state';
const api = async (route, body) => {
  const response = await fetch(origin + route + (route.includes('?') ? '&' : '?') + 'k=' + auth, {
    signal: AbortSignal.timeout(30000), ...(body === undefined ? {} : {
      method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body),
    }),
  });
  return { status: response.status, body: await response.json() };
};
const selection = `Array.from(document.querySelectorAll("[data-app-action-sidebar-thread-selected='true']"))
  .filter(node => node.getBoundingClientRect().width > 0).map(node => node.getAttribute('data-app-action-sidebar-thread-id'))`;
// An auxiliary desktop probe can be unavailable while the phone API is healthy.
// Report that check as unknown instead of failing independent mobile assertions.
const officialSelection = () => evaluate(selection).catch(() => null);

(async () => {
  const before = (await api('/api/state')).body;
  assert.equal((await fetch(origin + '/api/chatgpt/create', { method: 'POST', body: '{}' })).status, 401);
  assert.equal((await api('/api/chatgpt/create', { cwd: ' ' })).status, 400);
  const browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless: true });
  let page;
  try {
    page = await browser.newPage();
    const errors = [], replies = [], createRequests = [];
    page.on('pageerror', error => errors.push(error.message));
    page.on('request', request => {
      if (request.method() === 'POST' && new URL(request.url()).pathname === '/api/reply') replies.push(true);
      if (request.method() === 'POST' && new URL(request.url()).pathname === '/api/chatgpt/create') createRequests.push(true);
    });
    await page.setViewport({ width: 390, height: 844, isMobile: true });
    await page.evaluateOnNewDocument(() => localStorage.setItem('linger.mobile.clientEngine.v1', 'chatgpt'));
    await page.goto(origin + '/#k=' + auth, { waitUntil: 'domcontentloaded', timeout: 30000 });
    phase = 'project groups';
    await page.waitForSelector('.group-head .group-add', { timeout: 30000 });
    const officialBefore = await officialSelection();
    await page.$eval('.group-head .group-add', button => button.click());
    phase = 'compose sheet';
    await page.waitForSelector('#compose-sheet:not([hidden])');
    phase = 'compose readiness';
    await page.waitForFunction(() => !document.getElementById('compose-grok-model-peek').disabled &&
      !document.getElementById('compose-send').disabled);
    assert.equal(await page.$eval('#compose-grok-text', input => input.value), '');
    const responsePending = page.waitForResponse(response => response.request().method() === 'POST' &&
      new URL(response.url()).pathname === '/api/chatgpt/create', { timeout: 30000 });
    const createStarted = performance.now();
    phase = 'create response';
    await page.$eval('#compose-send', button => { button.click(); button.click(); });
    const response = await responsePending;
    const result = await response.json();
    const createLatencyMs = Math.round(performance.now() - createStarted);
    if (result.sessionId) created.add(result.sessionId);
    assert.equal(response.status(), 200);
    assert.equal(result.ok, true);
    assert.equal(result.draft, true);
    assert.equal(result.threadId, '');
    const payload = JSON.parse(response.request().postData());
    const current = (await api('/api/state?view=' + encodeURIComponent(result.sessionId))).body;
    const row = current.sessions.find(row => row.id === result.sessionId);
    assert.equal(row.platform, 'chatgpt');
    assert.equal(row.workspaceSource, 'authoritative');
    assert.equal(row.workspace.replace(/\\/g, '/').toLowerCase(), payload.cwd.replace(/\\/g, '/').toLowerCase());
    phase = 'created session';
    await page.waitForSelector('#chat-screen:not([hidden])');
    await page.type('#input', 'mobile draft input availability check');
    phase = 'chat input readiness';
    await page.waitForFunction(() => !document.getElementById('send-btn').disabled);
    await page.$eval('#input', input => { input.value = ''; input.dispatchEvent(new Event('input', { bubbles: true })); });
    await page.reload({ waitUntil: 'domcontentloaded' });
    const restored = (await api('/api/state')).body;
    assert.ok(restored.sessions.some(row => row.id === result.sessionId), 'Phone-created draft survives reload');
    assert.ok(before.sessions.every(row => restored.sessions.some(saved => saved.id === row.id)), 'Original sessions retained');
    assert.equal(restored.sessions.filter(row => !before.sessions.some(old => old.id === row.id) && row.id === result.sessionId).length, 1);
    const officialAfter = await officialSelection();
    const officialChecked = officialBefore !== null && officialAfter !== null;
    if (officialChecked) assert.deepEqual(officialAfter, officialBefore, 'Phone creation does not navigate ChatGPT');
    assert.equal(createRequests.length, 1, 'Double tapping sends one create request');
    assert.equal(replies.length, 0);
    assert.deepEqual(errors, []);
    console.log(JSON.stringify({ ok: true, viewport: '390x844', draftsCreated: created.size,
      project: row.workspace, reloadVerified: true, sendEnabled: true, doubleTapVerified: true, originalSessionsRetained: true,
      officialThreadPreserved: officialChecked ? true : null, createLatencyMs, promptsSent: 0, pageErrors: errors.length }));
  } catch (error) {
    if (page) console.error(JSON.stringify(await page.evaluate(() => ({
      composeHidden: document.getElementById('compose-sheet')?.hidden,
      sendDisabled: document.getElementById('compose-send')?.disabled,
      chatHidden: document.getElementById('chat-screen')?.hidden,
      status: document.getElementById('compose-status')?.textContent,
    })).catch(() => ({}))));
    throw error;
  } finally {
    if (created.size) await api('/api/sessions/delete', { sessionIds: [...created] });
    await browser.close();
  }
})().catch(error => {
  console.error(('[' + phase + '] ' + String(error.message)).replaceAll(auth, '<redacted>').replaceAll(settings.mobileSyncToken, '<redacted>'));
  process.exitCode = 1;
});
