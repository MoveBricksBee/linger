// Read-only validation of the locally running release. Never prints its token,
// account identity, or conversation contents; never sends a model message.
const fs = require('node:fs');
const path = require('node:path');
const assert = require('node:assert/strict');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const settings = JSON.parse(fs.readFileSync(path.join(process.env.APPDATA, 'com.linger.app/settings.json'), 'utf8'));
const origin = 'http://127.0.0.1:' + settings.mobileSyncPort;
const auth = encodeURIComponent(settings.mobileSyncToken);

(async () => {
  const source = await (await fetch(origin + '/app.js', { signal: AbortSignal.timeout(30000) })).text();
  assert.ok(source.includes('ChatGPT 空闲后自动发出'), 'Offline followup phone assets are deployed');
  const state = await (await fetch(origin + '/api/state?k=' + auth, { signal: AbortSignal.timeout(30000) })).json();
  const c = state.accountQuota?.chatgpt;
  assert.ok(c, 'ChatGPT quota has its own state');
  const known = [c.primary, c.secondary].filter(w => typeof w?.usedPercent === 'number');
  const browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless: true });
  try {
    const page = await browser.newPage();
    const errors = [];
    const sends = [];
    page.on('pageerror', error => errors.push(error.message));
    page.on('request', request => {
      if (request.method() === 'POST' && ['/api/reply', '/api/chatgpt/create'].includes(new URL(request.url()).pathname)) {
        sends.push(new URL(request.url()).pathname);
      }
    });
    await page.setViewport({ width: 390, height: 844, isMobile: true });
    await page.evaluateOnNewDocument(() => localStorage.setItem('linger.mobile.clientEngine.v1', 'chatgpt'));
    await page.goto(origin + '/#k=' + auth, { waitUntil: 'domcontentloaded', timeout: 30000 });
    await page.waitForSelector('#quota-bar [aria-label="ChatGPT Work 额度"]', { timeout: 30000 });
    await page.$eval('#quota-bar button', el => el.click());
    const text = await page.$eval('#quota-bar', el => el.textContent);
    for (const window of known) assert.ok(text.includes(window.usedPercent + '%'), 'Actual cached usage is rendered');
    const requested = process.argv.slice(2);
    const targets = state.sessions.filter(s => s.platform === 'chatgpt' && s.workspace &&
      s.workspaceSource === 'authoritative' && (requested.length ? requested.includes(s.id) : state.waitSnapshot.sessionRuntimeStatuses[s.id]));
    if (requested.length) assert.equal(targets.length, requested.length, 'Each requested session has authoritative project ownership');
    assert.ok(targets.length > 0, 'At least one real session has project ownership');
    const expected = [...new Set(targets.map(s => s.workspace.replace(/\\/g, '/').split('/').filter(Boolean).at(-1)))];
    await page.waitForFunction(names => {
      const headings = Array.from(document.querySelectorAll('.group-head .group-name'), el => el.textContent);
      return names.every(name => headings.includes(name));
    }, { timeout: 30000 }, expected);
    await page.$eval('#quota-bar button', el => el.click());
    const mirrorSession = requested[0] || targets[0].id;
    const sessionStatus = state.waitSnapshot?.sessionRuntimeStatuses?.[mirrorSession]?.status || 'offline';
    await page.$$eval('.session-item', (rows, id) => {
      const row = rows.find(row => row.dataset.sessionId === id);
      if (!row) throw Error('Mirror test session is missing');
      row.click();
    }, mirrorSession);
    assert.equal(await page.$('#mirror-btn, #mirror-sheet'), null);
    assert.equal(await page.$('#chat-mirror-controls'), null);
    await page.waitForFunction(() => {
      for (const head of document.querySelectorAll('.turn-live:not([hidden]) .turn-live-head[aria-expanded="false"]:not(:disabled)')) head.click();
      return document.querySelectorAll('#chat-screen .turn-step').length > 0;
    }, { timeout: 15000 });
    const mirrorSteps = await page.$$eval('#chat-screen .turn-step', rows => rows.length);
    assert.equal(await page.$('.linger-archive'), null);
    assert.equal(await page.$('#mirror-toggle'), null);
    assert.equal(await page.$('#mirror-toggle'), null);
    await page.type('#input', 'offline composer availability check');
    await page.waitForFunction(() => !document.getElementById('send-btn').disabled);
    await page.$eval('#input', input => {
      input.value = '';
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    assert.deepEqual(sends, [], 'Live check never submits a prompt or creates a chat');
    assert.deepEqual(errors, []);
    console.log(JSON.stringify({ ok: true, renderedQuotaWindows: known.length,
      activeProjectGroups: expected.length, mappedActiveSessions: targets.length,
      mirrorSteps, sessionStatus, automaticMirrorVerified: true, composerSendEnabled: true,
      modelPromptsSent: sends.length, pageErrors: errors.length }));
  } finally {
    await browser.close();
  }
})().catch(error => { console.error(error.message); process.exitCode = 1; });
