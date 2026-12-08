// Real phone assets with held create/send responses. No desktop/model calls.
// Use --webkit for iPhone WebKit coverage when that browser is installed.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const { pathToFileURL } = require('node:url');
const cp = require('node:child_process'), spawn = cp.spawn;
cp.spawn = (command, args, options) => spawn(command, args, { ...options, windowsHide: true });
require('node:module').syncBuiltinESMExports();
const { chromium, webkit, devices } = require(process.env.LINGER_PLAYWRIGHT_MODULE ||
  (process.platform === 'win32' ? 'D:/Python/Lib/site-packages/playwright/driver/package' : 'playwright'));
const useWebkit = process.argv.includes('--webkit');
const output = path.resolve(process.env.LINGER_TEST_OUTPUT || path.join(__dirname, '../output/mobile-compose-transaction'),
  useWebkit ? 'webkit' : 'chromium');

(async () => {
  const { loadPhoneShell } = await import(pathToFileURL(path.resolve(__dirname, '../relay/phone-shell.mjs')));
  const shell = loadPhoneShell(path.resolve(__dirname, '../src-tauri/src/mobile/web'));
  const workspace = 'C:/fixture/linger', streams = new Map(), requests = [], errors = [];
  const sessions = [{ id: 'chatgpt-original', platform: 'chatgpt', title: '已有会话', workspace,
    workspaceSource: 'authoritative', lastTs: 1, messages: [] }];
  let createPending, replyPending, holdReply = true, revision = 0, heldViewId = '', viewPending;
  let waitingForStreamId = '', mirrorDownId = '';
  let firstReplyReceipt;
  const receipts = new Map();
  const frame = view => ({ sessions: sessions.map(({ messages, ...session }) => ({ ...session, messageCount: messages.length })), viewSessionId: view || null,
    activeSession: sessions.find(session => session.id === view) || null,
    bridgeConnected: true, chatgptPortUp: true,
    waitSnapshot: { queueLength: 0, sessionQueueCounts: {},
      sessionRuntimeStatuses: { 'chatgpt-original': { status: 'waitingUser', since: 1 } },
      sessionFronts: { 'chatgpt-original': { front: { requestId: 'wait-original', text: 'ready', since: 1 } } } },
    composerLive: {}, outbox: [], outboxCounts: {},
    busyAuto: { sessions: {}, sent: {}, pending: [], draftSessionIds: [] }, ts: ++revision });
  const push = (listOnly = false) => { for (const entry of streams.values()) entry.res.write('event: state\ndata: ' + JSON.stringify(frame(listOnly ? null : entry.view)) + '\n\n'); };
  const server = http.createServer(async (req, res) => {
    const url = new URL(req.url, 'http://fixture'), route = url.pathname;
    const json = (body, status = 200) => { res.writeHead(status, { 'content-type': 'application/json' }); res.end(JSON.stringify(body)); };
    let raw = ''; for await (const chunk of req) raw += chunk;
    const body = raw ? JSON.parse(raw) : {};
    if (route.startsWith('/api/')) requests.push({ route, body });
    if (route === '/_account/me') return json({ ok: true, kind: 'phone', userId: 'fixture-user', email: 'fixture@example.com' });
    if (route === '/api/connection') return json({ ok: true, userId: 'fixture-user', workspaceId: 'fixture-workspace', generation: 1, capabilities: ['workspace-guard-v1'] });
    if (route === '/api/events') {
      res.writeHead(200, { 'content-type': 'text/event-stream' });
      const client = url.searchParams.get('client');
      const entry = { res, view: null }; streams.set(client, entry);
      res.on('close', () => { if (streams.get(client) === entry) streams.delete(client); });
      return push();
    }
    if (route === '/api/state') return json(frame(url.searchParams.get('view')));
    if (route === '/api/view') {
      const entry = streams.get(url.searchParams.get('client')); if (entry) entry.view = body.sessionId;
      if (body.includeFrame && body.sessionId === heldViewId) {
        viewPending = () => json({ ok: true, frame: frame(body.sessionId) });
        return;
      }
      return json({ ok: true, frame: frame(body.sessionId) });
    }
    if (route === '/api/mirror/subscribe') {
      if (body.composerId === waitingForStreamId) {
        waitingForStreamId = '';
        return json({ ok: false, error: 'client not connected' }, 404);
      }
      if (body.composerId === mirrorDownId) return json({ ok: false, error: 'fixture subscription unavailable' }, 502);
      return json({ composerId: body.composerId, order: [], steps: [] });
    }
    if (route === '/api/mirror/archive') return json({ sourcePending: true });
    if (route === '/api/chatgpt/models' || route === '/api/session-model') return json({
      ok: true, engine: 'chatgpt', model: 'gpt-6.1-sol', effort: 'max', serviceTier: 'fast',
      models: [{ id: 'gpt-6.1-sol', label: 'GPT-6.1-Sol', efforts: ['max'] }],
    });
    if (route === '/api/chatgpt/create') { createPending = { body, json }; return; }
    if (route === '/api/reply') {
      const reply = (result, status = 200) => {
        if (result.queued || result.accepted || result.deliveryRejected) receipts.set(body.requestId, result);
        json(result, status);
      };
      if (firstReplyReceipt && url.searchParams.get('retryOriginal') === '1') {
        firstReplyReceipt.recoveryUploads.push(body);
        firstReplyReceipt.accepted = true;
        return reply({ ok: true, accepted: true, requestId: body.requestId });
      }
      if (holdReply) { replyPending = { body, json: reply }; return; }
      return reply({ ok: true, accepted: true, requestId: body.requestId });
    }
    if (route === '/api/reply-status' && firstReplyReceipt?.id === url.searchParams.get('requestId')) {
      const { id, accepted, recoverable } = firstReplyReceipt;
      return accepted ? json({ ok: true, accepted, requestId: id })
        : json({ ok: false, deliveryUnknown: true, retryOriginal: recoverable, requestId: id }, 404);
    }
    if (route === '/api/reply-status') {
      const requestId = url.searchParams.get('requestId');
      return receipts.has(requestId) ? json(receipts.get(requestId)) : json({ ok: false, deliveryUnknown: true, requestId }, 404);
    }
    if (route.startsWith('/api/')) return json({ ok: true, models: [], clients: [], commands: [], steps: [] });
    const asset = shell.resources.get(route === '/phone/' ? '/index.html' : route);
    if (!asset) { res.writeHead(404); return res.end(); }
    res.writeHead(200, { 'content-type': asset.type }); res.end(asset.bytes);
  });
  let browser;
  const count = route => requests.filter(request => request.route === route).length;
  try {
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    browser = await (useWebkit ? webkit : chromium).launch({ headless: true,
      ...(!useWebkit && process.platform === 'win32' ? { executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe' } : {}) });
    const context = await browser.newContext({ ...devices['iPhone 13'], serviceWorkers: 'block' });
    await context.addInitScript(() => {
      localStorage.setItem('linger.mobile.clientEngine.v1', 'chatgpt');
      localStorage.setItem('linger.mobile.theme.v1', 'light');
      let start;
      Object.defineProperty(window, 'lingerStartMobile', { configurable: true, get: () => start,
        set: fn => { start = ctx => { window.__composeContext = ctx; return fn(ctx); }; } });
    });
    const page = await context.newPage(); page.setDefaultTimeout(10000);
    page.on('pageerror', error => errors.push(error.message));
    fs.mkdirSync(output, { recursive: true });
    const shot = name => page.screenshot({ path: path.join(output, name + '.png') });
    const openChat = async id => {
      await page.locator('#status-filter [data-status="all"]').evaluate(button => { if (!button.classList.contains('on')) button.click(); });
      await page.locator('#session-list .session-item[data-session-id="' + id + '"]').evaluate(button => button.click());
    };
    const open = async () => {
      await page.waitForFunction(() => document.querySelector('.group-add') &&
        !document.querySelector('.group-add').disabled && !document.getElementById('compose-btn').disabled);
      await page.locator('.group-add').first().evaluate(button => button.click());
      await page.waitForFunction(() => !document.getElementById('compose-sheet').hidden && !document.getElementById('compose-send').disabled);
    };
    const waitPending = async kind => {
      const until = Date.now() + 10000;
      while (!(kind === 'create' ? createPending : kind === 'send' ? replyPending : viewPending)) {
        if (Date.now() > until) throw Error(kind + ' request missing');
        await new Promise(resolve => setTimeout(resolve, 10));
      }
    };
    const locked = async () => {
      const state = await page.evaluate(() => ({
        fields: document.getElementById('compose-fields').disabled,
        disabled: ['compose-grok-text', 'compose-grok-workspace-trigger', 'compose-grok-model-peek',
          'compose-grok-attach-btn', 'compose-attach-input', 'compose-close', 'compose-send']
          .every(id => document.getElementById(id).matches(':disabled')),
        transport: [...document.querySelectorAll('#compose-chatgpt-transport button')].every(button => button.matches(':disabled')),
        label: document.getElementById('compose-send').textContent,
        focus: document.activeElement?.tagName,
      }));
      assert.ok(state.fields && state.disabled && state.transport, JSON.stringify(state));
      assert.equal(state.label, '正在创建');
      assert.notEqual(state.focus, 'TEXTAREA', 'Submitting dismisses the editing focus');
    };
    const submit = () => page.locator('#compose-send').evaluate(button => { button.click(); button.click(); });
    const pendingChat = async (sessionId, text, imageCount) => {
      await waitPending('send');
      await page.locator('#messages .msg-user .msg-delivery[data-state="sending"]').waitFor();
      assert.equal(await page.locator('#compose-sheet').isVisible(), false);
      assert.equal(await page.locator('#chat-screen').isVisible(), true);
      assert.equal(await page.evaluate(() => history.state?.view), sessionId);
      const bubble = page.locator('#messages .msg-user');
      assert.equal(await bubble.count(), 1);
      assert.ok((await bubble.innerText()).includes(text));
      assert.equal(await bubble.locator('img').count(), imageCount);
      assert.equal(await bubble.getAttribute('data-reply-id'), replyPending.body.requestId);
    };
    const acceptCreate = ({ holdView = false, retryMirror = false } = {}) => {
      const id = 'chatgpt-created-' + sessions.length;
      const transport = createPending.body.transport || 'desktop';
      sessions.push({ id, title: '首句草稿', platform: 'chatgpt', workspace, workspaceSource: 'authoritative',
        chatgptTransport: transport, draft: true, lastTs: Date.now(), messages: [] });
      const pending = createPending; createPending = null;
      if (holdView) heldViewId = id;
      if (retryMirror) waitingForStreamId = id;
      pending.json({ ok: true, sessionId: id, draft: true, transport });
      if (!holdView) push();
      return id;
    };
    const releaseView = () => { heldViewId = ''; viewPending(); viewPending = null; };
    async function verifySilentFirstReplies() {
      holdReply = true;
      const png = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/lWQAAAAASUVORK5CYII=';
      const archived = 'chatgpt-archived-storage-test';
      await page.waitForFunction(() => window.__composeContext?.hooks && document.querySelector('.group-add'));
      const revision = await page.evaluate(async id => {
        const db = await LingerAccountStore.AccountStore.open(), versions = new Map();
        try {
          for (const text of ['previous draft', '']) {
            await db.saveDrafts(window.__composeContext.scope, [[id, { text, images: [] }]], versions, 'previous-tab');
          }
          return versions.get(id);
        } finally { db.db.close(); }
      }, archived);
      await page.reload({ waitUntil: 'domcontentloaded' });
      await page.waitForFunction(() => window.__composeContext?.hooks && document.querySelector('.group-add'));
      const restored = await page.evaluate(async ({ id, revision }) => {
        const ctx = window.__composeContext, db = await LingerAccountStore.AccountStore.open();
        const drafts = ctx.hooks.drafts, recent = id + '-this-tab';
        try {
          await db.saveDrafts(ctx.scope, [[id, { text: 'new draft in another tab', images: [] }]], new Map([[id, revision]]), 'other-tab');
          ctx.hooks.drafts = async () => (await drafts()).set(recent, { text: 'recent draft', images: [] });
          await ctx.flush();
          ctx.hooks.drafts = drafts;
          await ctx.flush(); // The recent draft was cleared while this page stayed open.
          const sibling = new Map([[recent, ctx.versions.get(recent)]]);
          await db.saveDrafts(ctx.scope, [[recent, { text: 'reopened elsewhere', images: [] }]], sibling, 'other-tab');
          await ctx.flush();
          const recentDraft = await db.get('drafts', LingerAccountStore.recordKey(ctx.scope, recent));
          const draft = await db.get('drafts', LingerAccountStore.recordKey(ctx.scope, id));
          const conflicts = (await db.partition('conflicts', ctx.scope)).filter(row => [id, recent].includes(row.sessionId));
          return { localRevision: ctx.versions.get(id), text: draft.text, recent: recentDraft.text, conflicts: conflicts.length };
        } finally { ctx.hooks.drafts = drafts; db.db.close(); }
      }, { id: archived, revision });
      assert.deepEqual(restored, { localRevision: revision, text: 'new draft in another tab', recent: 'reopened elsewhere', conflicts: 0 });
      const reads = new Set();
      let lastRead = Date.now();
      page.on('request', request => {
        if (/^\/api\/(view|session-model|mirror\/[^/]+)$/.test(new URL(request.url()).pathname)) {
          reads.add(request); lastRead = Date.now();
        }
      });
      const finish = request => { if (reads.delete(request)) lastRead = Date.now(); };
      page.on('requestfinished', finish); page.on('requestfailed', finish);
      const reloadChat = async sessionId => {
        // Let same-origin view hydration finish before testing persisted state.
        // WebKit reports a navigation-cancelled fetch as a page error.
        const until = Date.now() + 5000;
        while (reads.size || Date.now() - lastRead < 150) {
          assert.ok(Date.now() < until, 'View requests settle before the reload');
          await new Promise(resolve => setTimeout(resolve, 30));
        }
        await page.reload({ waitUntil: 'domcontentloaded' });
        await openChat(sessionId);
      };
      for (const mode of ['lost-upload', 'unconfirmed', 'storage-failure']) {
        if (await page.locator('#back-btn').isVisible()) await page.locator('#back-btn').tap();
        const creates = count('/api/chatgpt/create'), uploads = count('/api/reply');
        const text = '静默首句 ' + mode + '\n' + '图文原稿完整保留。'.repeat(22);
        await open();
        await page.locator('[data-chatgpt-transport="silent"]').click();
        await page.locator('#compose-grok-text').fill(text);
        await page.locator('#compose-attach-input').setInputFiles({ name: 'first.png', mimeType: 'image/png', buffer: Buffer.from(png, 'base64') });
        await page.waitForSelector('#compose-grok-attach-strip .attach-chip');
        if (mode === 'storage-failure') await page.evaluate(() => {
          const ctx = window.__composeContext, prepare = ctx.prepareSubmission;
          ctx.prepareSubmission = async () => { ctx.prepareSubmission = prepare; throw Error('fixture storage failure'); };
        });
        await submit(); await waitPending('create');
        assert.equal(createPending.body.transport, 'silent');
        const sessionId = acceptCreate();
        if (mode === 'storage-failure') {
          await page.locator('.linger-notice-message').filter({ hasText: 'fixture storage failure' }).waitFor();
        } else {
          await pendingChat(sessionId, text, 1);
          const { body, json } = replyPending; replyPending = null;
          const original = { requestId: body.requestId, sessionId };
          assert.equal(body.sessionId, sessionId);
          const draft = await page.evaluate(async ({ requestId, sessionId }) => {
            const value = await window.__composeContext.submissionDraft(requestId, sessionId);
            return { text: value.text, images: value.images.map(({ name, data }) => ({ name, data })) };
          }, original);
          assert.deepEqual(draft, { text, images: [{ name: 'first.png', data: png }] });
          firstReplyReceipt = { id: body.requestId, recoverable: mode === 'lost-upload', accepted: false, recoveryUploads: [] };
          if (mode === 'lost-upload') json({ ok: false, error: 'first upload lost before receipt' }, 504);
          else {
            json({ ok: true, pending: true, requestId: body.requestId }, 202);
            await page.evaluate(() => { const now = Date.now; Date.now = () => now() + 120001; });
          }
          if (mode === 'lost-upload') {
            await page.locator('.msg-delivery[data-state="accepted"]').waitFor();
            assert.deepEqual(firstReplyReceipt.recoveryUploads, [body], 'Recover one identical upload into the already created session');
            assert.equal(await page.evaluate(({ requestId, sessionId }) => window.__composeContext.replyReceiptState(requestId, sessionId), original), 'accepted');
          } else {
            await page.locator('.msg-delivery[data-state="failed"]').waitFor();
            assert.equal(await page.getByText('操作未完成', { exact: true }).isVisible(), false);
            await page.evaluate(() => { for (const k of Object.keys(localStorage)) if (k.includes('deliveryUnknown')) localStorage.removeItem(k); });
          }
        }
        if (mode !== 'lost-upload') {
          await page.waitForFunction(expected => document.getElementById('input').value === expected &&
            document.querySelectorAll('#attach-strip img').length === 1, text);
          await reloadChat(sessionId);
          await page.waitForFunction(expected => document.getElementById('input').value === expected &&
            document.querySelectorAll('#attach-strip img').length === 1, text);
          const sourceDraft = await page.evaluate(() => window.__composeContext.initialDrafts.get('__compose__:chatgpt')?.text);
          assert.ok(!sourceDraft, 'Reload cannot offer the submitted first message in a second new chat');
          if (mode === 'unconfirmed') {
            await page.locator('.msg-delivery[data-state="failed"]').waitFor();
            assert.equal(await page.getByRole('button', { name: '恢复内容', exact: true }).count(), 0);
          }
        }
        assert.equal(count('/api/chatgpt/create') - creates, 1);
        assert.equal(count('/api/reply') - uploads, mode === 'lost-upload' ? 2 : mode === 'unconfirmed' ? 1 : 0);
        firstReplyReceipt = null;
      }
      assert.deepEqual(errors, []);
    }
    async function verifyFirstReplyTiming(entry) {
      const samples = () => page.evaluate(() => window.__composeContext.syncDiagnostics.report().firstReplies);
      const accepted = page.locator('#messages .msg-delivery[data-state="accepted"]');
      const send = async text => {
        await open();
        await page.locator('[data-chatgpt-transport="silent"]').click();
        await page.locator('#compose-grok-text').fill(text);
        await page.locator('#compose-send').tap();
        await waitPending('create');
      };
      const finish = state => {
        const { body, json } = replyPending; replyPending = null;
        json({ ok: true, [state]: true, requestId: body.requestId });
        return body;
      };
      await send('普通新会话');
      acceptCreate(); await waitPending('send'); finish('accepted');
      await accepted.waitFor();
      assert.deepEqual(await samples(), [], 'Normal launches do not record first replies');
      assert.equal(await accepted.innerText(), '已发送');

      await page.goto(entry + '?measureFirstReply=1', { waitUntil: 'domcontentloaded' });
      await page.waitForFunction(() => window.__composeContext?.hooks && document.querySelector('.group-add'));
      await page.evaluate(() => {
        const ctx = window.__composeContext, prepare = ctx.prepareSubmission;
        ctx.prepareSubmission = async (...args) => {
          ctx.prepareSubmission = prepare;
          await new Promise(resolve => setTimeout(resolve, 90));
          return prepare(...args);
        };
      });
      await send('只在手机内采样的首句');
      assert.deepEqual(await samples(), []);
      await new Promise(resolve => setTimeout(resolve, 120));
      const sessionId = acceptCreate();
      await waitPending('send');
      assert.deepEqual(await samples(), [], 'Creating the session does not finish the measurement');
      const body = finish('queued'), requestId = body.requestId;
      assert.deepEqual(Object.keys(body).sort(), ['images', 'queue', 'requestId', 'sessionId', 'text']);
      await page.locator('#messages .msg-delivery[data-state="queued"]').waitFor();
      await page.evaluate(() => window.__composeContext.hooks.replyReceipt('unrelated-id', 'accepted', { ok: true }));
      assert.deepEqual(await samples(), [], 'A queued or unrelated receipt cannot finish the measurement');
      await new Promise(resolve => setTimeout(resolve, 120));
      receipts.set(requestId, { ok: true, accepted: true, requestId, sessionId });
      await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
      await accepted.waitFor({ timeout: 16000 });
      const [sample] = await samples();
      assert.deepEqual(Object.keys(sample).sort(), ['createMs', 'prepareMs', 'receiptMs', 'totalMs']);
      assert.ok(sample.createMs >= 115 && sample.prepareMs >= 85 && sample.receiptMs >= 115, JSON.stringify(sample));
      assert.ok(Math.abs(sample.createMs + sample.prepareMs + sample.receiptMs - sample.totalMs) <= 0.21);
      assert.equal(await accepted.innerText(), '已发送 · ' + sample.totalMs + ' 毫秒');
      await page.evaluate(id => window.__composeContext.hooks.replyReceipt(id, 'accepted', { ok: true, requestId: id }), requestId);
      assert.deepEqual(await samples(), [sample], 'Duplicate receipts do not overwrite the first timestamp');
      await page.locator('#back-btn').tap();
      await page.locator('#mobile-account-entry').click();
      await page.locator('#sync-diagnostics-btn').click();
      assert.ok((await page.locator('#sync-diagnostics-dialog [data-summary]').innerText()).includes('点击到发送回执 ' + sample.totalMs + ' 毫秒'));
      await page.waitForFunction(() => !document.querySelector('#sync-diagnostics-dialog [data-measure]').disabled);
      await page.reload({ waitUntil: 'domcontentloaded' });
      await page.locator('#mobile-account-entry').click();
      await page.locator('#sync-diagnostics-btn').click();
      assert.deepEqual(await samples(), [], 'Reload starts a fresh local measurement window');
      await page.locator('#sync-diagnostics-dialog [data-close]').click();
      await send('从同步诊断开启首发计时');
      acceptCreate(); await waitPending('send'); finish('accepted');
      await accepted.waitFor();
      const manual = await samples();
      assert.equal(manual.length, 1, 'Manual opt-in also measures the direct acceptance path');
      assert.equal(await accepted.innerText(), '已发送 · ' + manual[0].totalMs + ' 毫秒');
      assert.deepEqual(errors, []);
    }
    const entry = 'http://127.0.0.1:' + server.address().port + '/phone/';
    await page.goto(entry + '#s=phone-fixture', { waitUntil: 'domcontentloaded' });
    if (process.argv.includes('--timing')) {
      await verifyFirstReplyTiming(entry);
      console.log('PASS opt-in first reply timing: trusted tap through matching acceptance, queued and duplicate receipts, local report (' + (useWebkit ? 'WebKit' : 'Chromium') + ').');
      return;
    }
    if (process.argv.includes('--first-reply')) {
      await verifySilentFirstReplies();
      console.log('PASS silent first replies: lost upload recovered once, uncertain text and image survive reload, local storage failure sends nothing (' + (useWebkit ? 'WebKit' : 'Chromium') + ').');
      return;
    }
    await page.waitForSelector('.group-add'); await open();
    const prompt = '检查创建与发送的事务状态\n保留原始文字和图片';
    await page.locator('#compose-grok-text').fill(prompt);
    await page.evaluate(() => {
      const read = FileReader.prototype.readAsDataURL;
      FileReader.prototype.readAsDataURL = function(file) {
        if (file.name === 'slow-snapshot.png') window.__releaseImage = () => { FileReader.prototype.readAsDataURL = read; read.call(this, file); };
        else read.call(this, file);
      };
    });
    await page.locator('#compose-attach-input').setInputFiles({ name: 'slow-snapshot.png', mimeType: 'image/png',
      buffer: Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/lWQAAAAASUVORK5CYII=', 'base64') });
    assert.equal(await page.locator('#compose-send').textContent(), '正在处理图片');
    assert.equal(await page.locator('#compose-send').isDisabled(), true);
    assert.equal(await page.locator('#compose-grok-text').isEnabled(), true, 'Image preparation still permits editing the unsubmitted draft');
    await submit(); assert.equal(count('/api/chatgpt/create'), 0, 'Creation waits for the selected image');
    await page.evaluate(() => window.__releaseImage());
    await page.waitForSelector('#compose-grok-attach-strip .attach-chip');
    const thumbnail = page.locator('#compose-grok-attach-strip .attach-preview');
    const preview = page.locator('#image-lightbox');
    await thumbnail.tap();
    await preview.waitFor();
    assert.equal(await preview.evaluate(box => {
      const { left, top } = box.getBoundingClientRect();
      return box.contains(document.elementFromPoint(left + 8, top + 8));
    }), true, 'The attachment preview must receive taps above the compose sheet');
    assert.ok(await preview.evaluate(box => Math.abs(box.getBoundingClientRect().width - innerWidth) < 1),
      'The preview fills the viewport throughout its entrance');
    await preview.tap({ position: { x: 8, y: 8 } });
    await preview.waitFor({ state: 'hidden' });
    await thumbnail.tap();
    await page.keyboard.press('Escape');
    await preview.waitFor({ state: 'hidden' });
    await thumbnail.tap();
    await preview.dispatchEvent('wheel', { deltaY: -120, clientX: 190, clientY: 420 });
    assert.match(await page.locator('#image-lightbox-img').evaluate(img => img.style.transform), /scale\(/);
    const closePreview = preview.getByRole('button', { name: '关闭图片预览' });
    assert.ok(await closePreview.evaluate(button => {
      const { width, height } = button.getBoundingClientRect();
      return width >= 44 && height >= 44;
    }));
    await closePreview.tap();
    await preview.waitFor({ state: 'hidden' });
    assert.equal(await thumbnail.evaluate(button => document.activeElement === button), true);
    assert.equal(await page.locator('#compose-grok-text').inputValue(), prompt);
    assert.equal(await thumbnail.count(), 1);
    await page.locator('#compose-grok-text').focus(); await submit(); await waitPending('create'); await locked();
    await page.keyboard.type('should not enter');
    await page.locator('#compose-grok-text').evaluate(element => {
      const paste = new Event('paste', { bubbles: true, cancelable: true });
      Object.defineProperty(paste, 'clipboardData', { value: { files: [], items: [], getData: () => 'unexpected paste' } });
      element.dispatchEvent(paste);
    });
    await page.evaluate(() => {
      for (const selector of ['#compose-close', '#compose-grok-workspace-trigger', '#compose-grok-model-peek',
        '#compose-chatgpt-transport button:not(.on)', '#compose-grok-attach-strip .attach-remove', '.group-add']) {
        document.querySelector(selector)?.click();
      }
    });
    await page.keyboard.press('Escape');
    assert.equal(await page.locator('#compose-grok-text').inputValue(), prompt);
    assert.equal(await page.locator('#compose-grok-attach-strip .attach-chip').count(), 1);
    assert.equal(await page.locator('#compose-sheet').evaluate(element => element.hidden), false);
    assert.equal(await page.locator('#compose-model-sheet').evaluate(element => element.hidden), true);
    assert.equal(await page.locator('#compose-grok-workspaces').evaluate(element => element.hidden), true);
    assert.equal(createPending.body.cwd, workspace); assert.equal(createPending.body.transport, 'desktop');
    assert.equal(count('/api/chatgpt/create'), 1, 'Repeated submit/reopen cannot create a second request');
    for (const theme of ['light', 'dark']) {
      await page.evaluate(theme => document.documentElement.dataset.theme = theme, theme);
      for (const [width, height] of [[320, 568], [390, 844], [430, 932], [844, 390]]) {
        await page.setViewportSize({ width, height });
        await page.waitForFunction(() => document.getElementById('compose-sheet').getBoundingClientRect().bottom <= innerHeight + 1);
        const projectGap = await page.locator('#compose-fields').evaluate(fields => {
          fields.scrollTop = 0;
          const title = document.getElementById('compose-title').getBoundingClientRect();
          const label = fields.querySelector('#compose-grok-block > .field-label').getBoundingClientRect();
          return label.top - title.bottom;
        });
        assert.ok(projectGap >= 8 && projectGap <= 18, `${theme} ${width} project label gap: ${projectGap}px`);
        assert.ok(await page.locator('#compose-send').evaluate(button => {
          const rect = button.getBoundingClientRect(), hit = document.elementFromPoint(rect.x + rect.width / 2, rect.y + rect.height / 2);
          return rect.height >= 44 && rect.bottom <= innerHeight + 1 && rect.left >= 0 && rect.right <= innerWidth + 1 &&
            (hit === button || button.contains(hit)) && document.documentElement.scrollWidth <= innerWidth;
        }), theme + ' ' + width + ' keeps the pending action in view');
        await shot(theme + '-' + width + '-create');
      }
    }
    await page.setViewportSize({ width: 390, height: 844 });
    await page.evaluate(() => document.documentElement.dataset.theme = 'light');
    createPending.json({ ok: false, error: '桌面端暂时不可用，请重试' }, 500); createPending = null;
    await page.waitForFunction(() => !document.getElementById('compose-send').disabled);
    assert.equal(await page.locator('#compose-grok-text').inputValue(), prompt);
    assert.equal(await page.locator('#compose-grok-attach-strip .attach-chip').count(), 1);
    assert.equal(await page.locator('#compose-fields').evaluate(element => element.disabled), false);
    assert.equal(await page.locator('#compose-close').isEnabled(), true);
    assert.equal(await page.locator('#compose-grok-model-peek').isEnabled(), true);
    assert.ok((await page.locator('#compose-status').textContent()).includes('请重试'));
    await shot('create-failed');
    const edited = prompt + '\n恢复编辑后重试';
    await page.locator('#compose-grok-text').fill(edited); await submit(); await waitPending('create');
    assert.equal(await page.locator('#compose-status').evaluate(element => element.hidden && !element.textContent), true);
    await locked();
    await page.emulateMedia({ reducedMotion: 'reduce' });
    assert.equal(await page.locator('#compose-send').evaluate(button => getComputedStyle(button, '::before').animationName), 'none');
    await page.evaluate(() => {
      const ctx = window.__composeContext, prepare = ctx.prepareSubmission;
      ctx.prepareSubmission = (...args) => {
        ctx.prepareSubmission = prepare;
        return new Promise((resolve, reject) => { window.__saveFirstReply = () => prepare(...args).then(resolve, reject); });
      };
    });
    const id = acceptCreate();
    await page.locator('#chat-screen').waitFor();
    assert.equal(await page.locator('#compose-sheet').isVisible(), false);
    assert.equal(await page.locator('#input').inputValue(), edited, 'The chat owns the first draft even while local storage is stalled');
    assert.equal(await page.locator('#attach-strip .attach-chip').count(), 1);
    assert.equal(count('/api/reply'), 0);
    await page.evaluate(() => window.__saveFirstReply());
    await pendingChat(id, edited, 1); await shot('sending');
    assert.equal(replyPending.body.text, edited); assert.equal(replyPending.body.images.length, 1);
    assert.equal(replyPending.body.sessionId, id);
    await submit(); assert.equal(count('/api/chatgpt/create'), 2); assert.equal(count('/api/reply'), 1);
    await page.locator('#input').fill('下一条');
    assert.equal(await page.locator('#send-btn').isDisabled(), true, 'A second message cannot overtake the first');
    await page.locator('#input').fill('');
    await page.locator('#back-btn').tap(); await openChat('chatgpt-original');
    await page.locator('#input').fill('留在原会话的另一份草稿');
    assert.equal(await page.locator('#send-btn').isEnabled(), true, 'A pending first send only locks its own chat');
    replyPending.json({ ok: false, deliveryRejected: true, error: '首句发送失败，可在当前会话重试' }); replyPending = null;
    await page.waitForFunction(async ({ id, edited }) => (await window.__composeContext.hooks.drafts()).get(id)?.text === edited, { id, edited });
    assert.equal(await page.evaluate(() => history.state?.view), 'chatgpt-original');
    assert.equal(await page.locator('#input').inputValue(), '留在原会话的另一份草稿');
    await page.locator('#back-btn').tap(); await openChat(id);
    await page.waitForFunction(expected => document.getElementById('input').value === expected, edited);
    assert.equal(await page.locator('#attach-strip .attach-chip').count(), 1, 'Rejected first image follows its session draft');
    assert.equal(await page.locator('#compose-fields').evaluate(element => element.disabled), false);
    await shot('send-failed-draft');
    const noticeClose = page.getByRole('button', { name: '关闭提示' });
    if (await noticeClose.isVisible()) await noticeClose.evaluate(button => button.click());
    holdReply = false;
    await page.waitForFunction(() => !document.getElementById('send-btn').disabled);
    const retriedResponse = page.waitForResponse(response => new URL(response.url()).pathname === '/api/reply');
    await page.locator('#send-btn').evaluate(button => button.click());
    await retriedResponse;
    await page.waitForFunction(() => document.getElementById('input').value === '');
    assert.equal(count('/api/chatgpt/create'), 2, 'Retrying the first message never creates another session');
    assert.equal(count('/api/reply'), 2); assert.equal(sessions.length, 2);
    const retried = requests.filter(request => request.route === '/api/reply').at(-1).body;
    assert.equal(retried.sessionId, id); assert.equal(retried.text, edited); assert.equal(retried.images.length, 1);
    await page.locator('#back-btn').evaluate(button => button.click());
    await open();
    assert.equal(await page.locator('#compose-grok-text').inputValue(), '');
    assert.equal(await page.locator('#compose-send').textContent(), '创建会话');
    await submit(); await waitPending('create'); await locked(); acceptCreate({ holdView: true });
    await page.waitForFunction(() => document.getElementById('compose-sheet').hidden);
    await waitPending('view');
    assert.equal(await page.locator('#chat-loading').isVisible(), false, 'New empty chats open during a pending view handshake');
    assert.equal(await page.locator('#messages .msg').count(), 0);
    assert.equal(await page.locator('#messages').getAttribute('aria-busy'), 'false');
    assert.equal(await page.locator('#input').isEditable(), true);
    releaseView();
    assert.equal(count('/api/reply'), 2, 'Empty creation does not send a first message');
    assert.equal(await page.locator('#compose-fields').evaluate(element => element.disabled), false);
    await page.locator('#back-btn').evaluate(button => button.click()); await open();
    await page.locator('#compose-grok-text').fill('创建成功后自动进入会话');
    holdReply = true; await submit(); await waitPending('create'); const queuedId = acceptCreate();
    await pendingChat(queuedId, '创建成功后自动进入会话', 0);
    await page.locator('#back-btn').tap(); await open();
    await page.locator('#compose-grok-text').fill('这是一份新的创建草稿');
    const queuedRequest = replyPending.body.requestId;
    replyPending.json({ ok: true, queued: true, requestId: replyPending.body.requestId }); replyPending = null;
    await page.waitForFunction(async ([id, sid]) => await window.__composeContext.replyReceiptState(id, sid) === 'queued', [queuedRequest, queuedId]);
    assert.equal(await page.locator('#compose-sheet').isVisible(), true, 'A late acknowledgement does not close a newer form');
    assert.equal(await page.locator('#compose-grok-text').inputValue(), '这是一份新的创建草稿');
    assert.equal(await page.locator('#compose-fields').evaluate(element => element.disabled), false);
    assert.equal(count('/api/chatgpt/create'), 4); assert.equal(count('/api/reply'), 3);
    await page.locator('#compose-close').tap(); await openChat(queuedId);
    await page.locator('#messages .msg-user .msg-delivery[data-state="queued"]').waitFor();
    assert.equal(await page.locator('#messages .msg-delivery[data-state="accepted"]').count(), 0);
    const firstCaption = '首条消息附图应该立即出现在对话里';
    const firstImage = fs.readFileSync(path.join(__dirname, '../frontend/assets/linger-icon.png'));
    const otherMessage = {
      id: 'other-same-question', role: 'user',
      body: `![first.png](data:image/png;base64,${firstImage.toString('base64')})\n\n${firstCaption}`, ts: 1,
    };
    sessions[0].messages.push(otherMessage);
    await page.locator('#back-btn').evaluate(button => button.click());
    await openChat('chatgpt-original');
    await page.locator('#messages [data-msg-id="other-same-question"]').waitFor();
    await page.locator('#back-btn').evaluate(button => button.click()); await open();
    await page.locator('#compose-grok-text').fill(firstCaption);
    await page.locator('#compose-attach-input').setInputFiles({ name: 'first.png', mimeType: 'image/png', buffer: firstImage });
    await page.waitForSelector('#compose-grok-attach-strip .attach-chip');
    await submit(); await waitPending('create');
    let firstId;
    const recovered = page.waitForResponse(response => new URL(response.url()).pathname === '/api/mirror/subscribe' &&
      response.status() === 200 && response.request().postDataJSON()?.composerId === firstId);
    await page.evaluate(() => {
      const notice = document.getElementById('execution-sync');
      window.__unexpectedRetry = false;
      window.__syncWatch = new MutationObserver(() => { if (!notice.hidden) window.__unexpectedRetry = true; });
      window.__syncWatch.observe(notice, { attributes: true, attributeFilter: ['hidden'] });
      Object.defineProperty(navigator, 'clipboard', { configurable: true, value: {
        async write(items) { window.__copiedFirst = await (await items[0].getType('text/html')).text(); },
      } });
      document.execCommand = command => {
        if (command !== 'copy') return false;
        window.__copiedFirst = document.querySelector('[contenteditable][aria-hidden="true"]')?.innerHTML;
        return true;
      };
    });
    firstId = acceptCreate({ holdView: true, retryMirror: true });
    await pendingChat(firstId, firstCaption, 1);
    assert.equal(replyPending.body.sessionId, firstId);
    const acceptedImages = replyPending.body.images;
    await waitPending('view');
    await page.waitForFunction(() => document.querySelector('#messages .msg-user img')?.naturalWidth > 100);
    assert.equal(await page.locator('#chat-loading').isVisible(), false);
    assert.equal(await page.locator('#execution-sync').isVisible(), false);
    assert.ok((await page.locator('#messages .msg-user').innerText()).includes(firstCaption));
    assert.equal(await page.locator('#messages .msg-resend').isDisabled(), true, 'Resend awaits the stored message ID');
    await page.locator('#messages .msg-copy').tap();
    await page.waitForFunction(caption => window.__copiedFirst?.includes(caption) &&
      window.__copiedFirst.includes('data:image/png;base64,'), firstCaption);
    await page.locator('#messages .msg-user img').tap();
    await page.locator('#image-lightbox:not([hidden])').waitFor();
    await page.locator('#image-lightbox').tap({ position: { x: 8, y: 8 } });
    await page.locator('#image-lightbox').waitFor({ state: 'hidden' });
    await recovered;
    assert.equal(await page.evaluate(() => { window.__syncWatch.disconnect(); return window.__unexpectedRetry; }), false,
      'An initial SSE registration race recovers without showing manual retry');
    await page.evaluate(() => { window.__firstImage = document.querySelector('#messages .msg-user img'); });
    await shot('first-image-before-history');
    replyPending.json({ ok: true, accepted: true, requestId: replyPending.body.requestId }); replyPending = null;
    await page.locator('#messages .msg-delivery[data-state="accepted"]').waitFor();

    const first = sessions.find(session => session.id === firstId);
    push(true);
    mirrorDownId = 'chatgpt-original';
    await page.locator('#back-btn').evaluate(button => button.click());
    await openChat('chatgpt-original');
    await page.locator('#messages [data-msg-id="other-same-question"] img').waitFor();
    assert.equal(await page.evaluate(() => window.__firstImage === document.querySelector('#messages .msg-user img')), false,
      'A cached chat with the same text and image cannot adopt the pending node from another chat');
    await page.locator('#execution-sync:not([hidden])').waitFor();
    mirrorDownId = '';
    assert.equal(await page.locator('#execution-sync button').count(), 0, 'Live sync recovers without a manual retry');
    await page.locator('#execution-sync').waitFor({ state: 'hidden' });
    await page.locator('#back-btn').evaluate(button => button.click());
    viewPending = null;
    await openChat(firstId); await waitPending('view');
    await page.waitForFunction(() => document.querySelector('#messages .msg-pending img')?.naturalWidth > 100);
    await page.evaluate(() => { window.__firstImage = document.querySelector('#messages .msg-user img'); });

    const image = acceptedImages[0];
    const stored = { id: 'canonical-first', role: 'user', body: `![${image.name}](data:${image.mimeType};base64,${image.data})\n\n${firstCaption}`, ts: Date.now() };
    first.messages.push(stored);
    first.lastMessage = { ...stored, body: '[图片]\n\n' + firstCaption, imagePreviewCount: 1 };
    push(true);
    const bubble = page.locator('#messages .msg-user[data-msg-id="canonical-first"]');
    await bubble.waitFor();
    assert.equal(await page.locator('#messages .msg-user').count(), 1, 'List metadata adopts the first send without adding a second bubble');
    releaseView();
    await page.locator('#chat-loading').waitFor({ state: 'hidden' });
    await page.waitForFunction(() => document.querySelector('#messages [data-msg-id="canonical-first"] img')?.naturalWidth > 100);
    assert.equal(await page.evaluate(() => window.__firstImage === document.querySelector('#messages .msg-user img')), true, 'The acknowledged attachment stays mounted');
    assert.equal(await page.locator('#messages .msg-user').count(), 1);
    assert.equal(await page.locator('#chat-loading').isVisible(), false);
    assert.equal(count('/api/chatgpt/create'), 5); assert.equal(count('/api/reply'), 4);
    await bubble.locator('.msg-resend').tap();
    await waitPending('send');
    assert.equal(replyPending.body.sessionId, firstId);
    assert.equal(replyPending.body.text, firstCaption, 'Rich resend submits the caption separately from the attachments');
    assert.deepEqual(replyPending.body.images, acceptedImages);
    replyPending.json({ ok: true, queued: true, requestId: replyPending.body.requestId }); replyPending = null;
    await bubble.locator('.msg-resend:enabled').waitFor();
    assert.equal(count('/api/reply'), 5);
    assert.deepEqual(errors, []);
    await verifySilentFirstReplies();
    console.log('PASS compose transaction: immediate empty chat and first image, copy and preview during sync, image resend, cross-chat isolation, automatic SSE recovery, submit guards and viewport checks (' + (useWebkit ? 'WebKit' : 'Chromium') + '). Screenshots: ' + output);
  } catch (error) {
    const page = browser && (await browser.contexts()[0]?.pages())?.at(-1);
    if (page) {
      console.error(await page.evaluate(() => ({ body: document.body.innerText.slice(-1500),
        fields: document.getElementById('compose-fields')?.outerHTML.slice(0, 200),
        button: document.getElementById('compose-send')?.outerHTML, input: document.getElementById('input')?.value })));
      await page.screenshot({ path: path.join(output, 'failure.png') }).catch(() => {});
    }
    throw error;
  } finally {
    if (browser) await browser.close();
    for (const entry of streams.values()) entry.res.end();
    server.closeAllConnections();
    await new Promise(resolve => server.close(resolve));
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
