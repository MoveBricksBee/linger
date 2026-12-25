// Isolated phone fixture: async errors, attachment restoration and retry.
// Both engines exercise attachment persistence, including binary fallback.
'use strict';
const assert = require('node:assert/strict');
const http = require('node:http'), fs = require('node:fs'), path = require('node:path');
const { pathToFileURL } = require('node:url');
const childProcess = require('node:child_process');
const spawn = childProcess.spawn;
childProcess.spawn = (command, args, options) => spawn(command, args, { ...options, windowsHide: true });
require('node:module').syncBuiltinESMExports();
const { webkit, chromium, devices } = require(process.env.LINGER_PLAYWRIGHT_MODULE || (process.platform==='win32'?'D:/Python/Lib/site-packages/playwright/driver/package':'playwright'));
const useChromium = process.argv.includes('--chromium') || process.platform === 'win32' && !process.argv.includes('--webkit');
const withImage = !process.argv.includes('--text-only');
const rateLimited = process.argv.includes('--rate-limited');
const draftBurst = process.argv.includes('--draft-burst');
const editDuringPrepare = process.argv.includes('--edit-during-prepare');
const chatgptNotReady = process.argv.includes('--chatgpt-not-ready');
const chatgptConnection = process.argv.includes('--chatgpt-connection');
const unknownReceipt = process.argv.includes('--unknown-receipt');
const connectionError = 'ChatGPT 已在运行，但本机调试端口 9334 暂不可用；已保留现有窗口，请稍后重试。如未启用调试连接，请自行退出后用 --remote-debugging-port=9334 启动';
const deviceName = process.argv.includes('--android') ? 'Pixel 5' : 'iPhone 13';
const sendError = chatgptNotReady ? 'ChatGPT 新聊天页面尚未就绪，请稍后重试；本次内容未发送'
  : chatgptConnection || unknownReceipt ? connectionError : process.env.LINGER_TEST_SEND_ERROR || 'fixture: desktop connection unavailable';
(async () => {
  const shellModule = process.env.LINGER_PHONE_SHELL
    ? path.resolve(process.env.LINGER_PHONE_SHELL, '../phone-shell.mjs') : path.resolve(__dirname, '../relay/phone-shell.mjs');
  const { loadPhoneShell } = await import(pathToFileURL(shellModule));
  const shell = loadPhoneShell(process.env.LINGER_PHONE_SHELL || path.resolve(__dirname,'../src-tauri/src/mobile/web')), streams = new Set(), submissions = [], errors = [];
  const draftReports = [];
  let releaseDraft, draftReleased = false;
  const draftResponse = new Promise(resolve => { releaseDraft = () => { draftReleased = true; resolve(); }; });
  const image = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/lWQAAAAASUVORK5CYII=', 'base64');
  const sid = 'mcp-legacy-chatgpt', prompt = 'inspect the attached screenshot';
  let accepted = false, repairs = 0;
  let desktopConnected = !chatgptConnection && !unknownReceipt;
  let receiptAvailable = !unknownReceipt;
  let receiptChecks = 0;
  const frame = view => {
    const session = { id: sid, title: 'Send regression', platform: 'chatgpt', workspace: 'C:/fixture', messageCount: accepted ? 2 : 1, lastTs: Date.now() };
    return { sessions: [session], viewSessionId: view || null,
      activeSession: view ? { ...session, messages: [{ id: 'assistant', role: 'assistant', ts: 1, body: 'ready' }, ...(accepted ? [{ id: 'user', role: 'user', ts: Date.now(), body: prompt }] : [])] } : null,
      waitSnapshot: { sessionRuntimeStatuses: { [sid]: { status: accepted ? 'replying' : 'waitingUser', since: 1 } }, sessionFronts: accepted ? {} : { [sid]: { front: { requestId: 'wait-fixture', text: 'ready', since: 1 } } } }, composerLive: {}, outboxCounts: {}, outbox: [], busyAuto: { sessions: {}, pending: [] }, ts: Date.now() };
  };
  const server = http.createServer(async (req, res) => {
    const url = new URL(req.url, 'http://fixture');
    const json = (code, value) => { res.writeHead(code, { 'Content-Type': 'application/json' }); res.end(JSON.stringify(value)); };
    if (url.pathname === '/_account/me') return json(200, { ok: true, kind: 'phone', userId: 'fixture-user', email: 'fixture@example.com' });
    if (url.pathname === '/api/connection') return json(200, { ok: true, userId: 'fixture-user', workspaceId: 'fixture-workspace', generation: 1, capabilities: ['workspace-guard-v1'] });
    if (url.pathname === '/api/chatgpt/environment') return json(200, {connected:false,canRepair:true,restartRequired:true,repairId:'fixture'});
    if (url.pathname === '/api/chatgpt/repair' && req.method === 'POST') {
      repairs++;
      return json(202, {pending:true});
    }
    if (url.pathname === '/api/chatgpt/repair') {
      desktopConnected = true;
      return json(200, {connected:true});
    }
    if (url.pathname === '/api/events') {
      res.writeHead(200, { 'Content-Type': 'text/event-stream' }); streams.add(res); res.on('close', () => streams.delete(res));
      return res.write('event: state\ndata: ' + JSON.stringify(frame(url.searchParams.get('view'))) + '\n\n');
    }
    if (url.pathname === '/api/state') return json(200, frame(url.searchParams.get('view')));
    if (url.pathname === '/api/view') {
      let raw = ''; for await (const chunk of req) raw += chunk;
      return json(200, { ok: true, frame: frame(JSON.parse(raw).sessionId) });
    }
    if (draftBurst && url.pathname === '/api/busy-auto') {
      let raw = ''; for await (const chunk of req) raw += chunk;
      const body = JSON.parse(raw);
      if (body.draftSessionId && body.draft && !draftReleased) {
        draftReports.push(body); await draftResponse;
      }
      return json(200, { ok: true });
    }
    if (url.pathname === '/api/reply') {
      let raw = ''; for await (const chunk of req) raw += chunk;
      const body = JSON.parse(raw); assert.ok(body.requestId); assert.equal(body.sessionId, sid);
      assert.equal(body.text, prompt);
      if (withImage) assert.equal(body.images[0].data, image.toString('base64'));
      else assert.equal(body.images.length, 0);
      submissions.push(body);
      if (rateLimited && submissions.length === 1) {
        res.writeHead(429, { 'Content-Type': 'text/html', 'Retry-After': '2' });
        return res.end('<html>Too Many Requests</html>');
      }
      return json(202, { ok: true, pending: true, requestId: body.requestId });
    }
    if (url.pathname === '/api/reply-status') {
      const id = url.searchParams.get('requestId'), index = submissions.findIndex(row => row.requestId === id);
      if (index < 0) return json(404, { ok: false, deliveryUnknown: true });
      assert.equal(url.searchParams.get('sessionId'), sid);
      receiptChecks++;
      if (!receiptAvailable) return json(202, { ok: true, pending: true, deliveryUnknown: true, requestId: id });
      if (index === 0 || !desktopConnected) return json(500, { ok: false, deliveryRejected: true, error: sendError, requestId: id });
      accepted = true; return json(200, { ok: true, accepted: true, requestId: id });
    }
    if (url.pathname.startsWith('/api/')) return json(200, { ok: true, models: [], clients: [], commands: [] });
    const asset = shell.resources.get(url.pathname === '/phone/' ? '/index.html' : url.pathname);
    if (!asset) return json(404, { error: 'not_found' });
    res.writeHead(200, { 'Content-Type': asset.type }); res.end(asset.bytes);
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const executablePath=process.env.CHROME_PATH||(process.platform==='win32'?'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe':null);
  let browser;
  const out = process.env.LINGER_TEST_OUTPUT ? path.resolve(process.env.LINGER_TEST_OUTPUT) : path.resolve(__dirname, rateLimited ? '../.linger-recon/mobile-rate-limit-20261103' : '../.linger-recon/mobile-send-failure-20261102'); fs.mkdirSync(out, { recursive: true });
  try {
    browser = await (useChromium ? chromium : webkit).launch({ headless: true,
      ...(useChromium && executablePath ? { executablePath } : {}) });
    const context = await browser.newContext({ ...devices[deviceName], serviceWorkers: 'block' });
    await context.addInitScript(() => localStorage.setItem('linger.mobile.clientEngine.v1', 'chatgpt'));
    if (chatgptNotReady || process.argv.includes('--light')) await context.addInitScript(() => localStorage.setItem('linger.mobile.theme.v1', 'light'));
    if (unknownReceipt) await context.addInitScript(() => {
      const now = Date.now;
      Date.now = () => now() + (window.__receiptClockOffset || 0);
    });
    await context.addInitScript(() => {
      let start;
      Object.defineProperty(window, 'lingerStartMobile', { configurable: true,
        get: () => start,
        set: fn => { start = ctx => { window.__testContext = ctx; return fn(ctx); }; },
      });
    });
    const routes = [], responses = [], finished = [];
    const detailReads = new Set();
    let lastDetailRead = 0;
    const page = await context.newPage(); page.on('pageerror', error => errors.push(error.message));
    page.on('request', req => {
      const route = new URL(req.url()).pathname;
      if (route.startsWith('/api/')) routes.push(route);
      if (/^\/api\/(?:view|session-model|mirror\/[^/]+)$/.test(route)) {
        detailReads.add(req);
        lastDetailRead = Date.now();
      }
    });
    const finishRead = req => { if (detailReads.delete(req)) lastDetailRead = Date.now(); };
    page.on('requestfinished', finishRead);
    page.on('requestfailed', finishRead);
    page.on('response', res => { const url = new URL(res.url()); if (url.pathname.startsWith('/api/')) responses.push([url.pathname, res.status()]); });
    page.on('requestfinished', req => { const url = new URL(req.url()); if (url.pathname.startsWith('/api/')) finished.push(url.pathname); });
    page.setDefaultTimeout(15000);
    await page.goto('http://127.0.0.1:' + server.address().port + '/phone/#s=phone-fixture', { waitUntil: 'domcontentloaded' });
    const open = async () => {
      await page.locator('.session-item[data-session-id="' + sid + '"]').tap();
      await page.waitForFunction(() => !document.getElementById('chat-screen').hidden);
    };
    const reload = async () => {
      // WebKit can report navigation-cancelled hydration as a page error.
      const deadline = Date.now() + 10000;
      while (detailReads.size || Date.now() - lastDetailRead < 200) {
        assert.ok(Date.now() < deadline, 'History hydration settles before reload');
        await page.waitForTimeout(30);
      }
      await page.reload();
      await open();
    };
    await open(); await page.locator('#input').fill(prompt);
    if (draftBurst) {
      const deadline = Date.now() + 10000;
      while (!draftReports.length) {
        assert.ok(Date.now() < deadline, 'Typing must report draft presence');
        await page.waitForTimeout(20);
      }
      await page.locator('#input').evaluate((input, text) => {
        for (let i = 0; i < 180; i++) {
          input.value = text + i; input.dispatchEvent(new Event('input', { bubbles: true }));
        }
        input.value = text; input.dispatchEvent(new Event('input', { bubbles: true }));
      }, prompt);
      await page.waitForTimeout(200);
      assert.equal(draftReports.length, 1, 'Slow draft response must not produce an input-event request storm');
      releaseDraft();
    }
    if (withImage) {
      await page.locator('#attach-input').setInputFiles({ name: 'one.png', mimeType: 'image/png', buffer: image });
      await page.waitForFunction(() => document.querySelectorAll('#attach-strip img').length === 1);
    }
    await page.locator('#input').evaluate(el => el.blur());
    await page.waitForFunction(() => !document.getElementById('send-btn').disabled);
    await page.evaluate(() => {
      window.__toasts = [];
      new MutationObserver(() => window.__toasts.push(document.querySelector('.linger-feedback-sr')?.textContent || ''))
        .observe(document.body, { childList: true, subtree: true });
    });
    await page.locator('#send-btn').evaluate(el => el.addEventListener('click', () => window.__sendClicks = (window.__sendClicks || 0) + 1));
    if(editDuringPrepare)await page.evaluate(()=>{
      const prepare=window.__testContext.prepareSubmission;
      window.__testContext.prepareSubmission=async body=>{
        const id=await prepare(body);
        await new Promise(resolve=>window.__releasePreparation=resolve);
        return id;
      };
    });
    const firstStatus = unknownReceipt ? page.waitForResponse(res => new URL(res.url()).pathname === '/api/reply-status') : null;
    await page.locator('#send-btn').tap();
    if (firstStatus) {
      await firstStatus;
      await page.evaluate(() => { window.__receiptClockOffset = 121000; });
    }
    if(editDuringPrepare){
      await page.waitForFunction(()=>typeof window.__releasePreparation==='function');
      await page.locator('#input').fill('New draft typed during preparation');
      await page.evaluate(()=>window.__releasePreparation());
    }
    const visibleFailure = unknownReceipt ? '发送状态待确认' : chatgptConnection ? '电脑端 ChatGPT 暂时无法连接，消息已保留' : sendError;
    try { await page.waitForFunction(expected => document.querySelector('.msg-delivery[data-state="failed"]')?.textContent.includes(expected), visibleFailure); }
    catch (error) {
      const storage = await page.evaluate(async () => {
        const db = await LingerAccountStore.AccountStore.open(), results = {};
        for (const [kind, value] of [['blob', new Blob(['ABC'])], ['bytes', new Uint8Array([65,66,67])], ['text', 'ABC']]) {
          try { await db.put('attachments', { id: 'probe-' + kind, scope: 'probe', blob: value }); results[kind] = 'ok'; }
          catch (e) { results[kind] = e.name + ': ' + e.message; }
        }
        return results;
      });
      console.error(JSON.stringify({ submissions: submissions.length, storage, routes, responses, finished, errors, debug: await page.evaluate(() => ({ clicks: window.__sendClicks, toasts: window.__toasts, stopped: window.__testContext?.stopped, frozen: window.__testContext?.frozen, visibility: document.visibilityState })), body: await page.locator('body').innerText() }));
      await page.screenshot({ path: path.join(out, 'unexpected.png') }); throw error;
    }
    assert.equal(submissions.length, 1);
    const retainedPrompt=editDuringPrepare?'New draft typed during preparation':prompt;
    await page.waitForFunction(text => document.getElementById('input').value === text, retainedPrompt);
    assert.equal(await page.locator('#attach-strip img').count(), withImage ? 1 : 0);
    assert.equal(await page.locator('#messages .msg-user').count(), 1);
    assert.equal(await page.locator('.linger-notice-message').count(), 0);
    const readSubmissions = () => page.evaluate(async () => {
      const db = await LingerAccountStore.AccountStore.open();
      return db.tx(['submissions'], 'readonly', stores => new Promise((resolve, reject) => {
        const request = stores.submissions.getAll(); request.onsuccess = () => resolve(request.result); request.onerror = () => reject(request.error);
      }));
    });
    assert.equal((await readSubmissions())[0].state, unknownReceipt ? 'unknown' : 'rejected');
    if (chatgptNotReady) {
      const originalViewport = page.viewportSize();
      for (const viewport of [{ width: 320, height: 568 }, originalViewport]) {
        await page.setViewportSize(viewport);
        const label = page.locator('.msg-delivery[data-state="failed"]');
        assert.match(await label.innerText(), /ChatGPT/);
        assert.equal(await label.evaluate(el => el.getBoundingClientRect().right <= innerWidth + 1), true);
        assert.equal(await page.locator('.linger-notice').count(), 0);
      }
    }
    if (chatgptConnection) {
      const originalViewport = page.viewportSize();
      const failure = page.locator('.msg-delivery[data-state="failed"]');
      const retry = page.getByRole('button', { name: '重试发送' });
      const help = page.locator('.msg-delivery-help');
      for (const width of [320, 390, 430]) {
        await page.setViewportSize({ width, height: originalViewport.height });
        assert.equal(await failure.innerText(), visibleFailure);
        assert.equal(await failure.evaluate(el => el.getBoundingClientRect().right <= innerWidth + 1), true);
        assert.ok((await retry.boundingBox()).height >= 44);
        assert.equal(await help.locator('.msg-delivery-diagnostic').isVisible(), false);
      }
      await help.getByText('查看修复方法', { exact: true }).tap();
      assert.equal(await help.getByText(/需处理.*ChatGPT 连接.*重启并修复/).isVisible(), true);
      assert.equal(await help.locator('.msg-delivery-diagnostic').isVisible(), false);
      await help.getByText('诊断详情', { exact: true }).tap();
      assert.match(await help.locator('.msg-delivery-diagnostic').innerText(), /9334.*--remote-debugging-port=9334/);
      await help.locator('.msg-delivery-diagnostic').scrollIntoViewIfNeeded();
      await page.screenshot({ path: path.join(out, 'connection-help.png') });
      await help.getByText('查看修复方法', { exact: true }).tap();
      await page.setViewportSize(originalViewport);
    }
    await page.screenshot({ path: path.join(out, 'failure-restored.png') });
    await reload();
    assert.equal(await page.locator('#input').inputValue(), retainedPrompt);
    assert.equal(await page.locator('#attach-strip img').count(), withImage ? 1 : 0);
    if(editDuringPrepare){
      const rows=await readSubmissions();assert.equal(rows[0].text,prompt);assert.equal(submissions.length,1);
      const result={ok:true,engine:useChromium?'Chromium':'WebKit',editDuringPrepare:true,newDraftAndImagesSurviveReload:true,originalSubmissionPreserved:true,posts:1};
      fs.writeFileSync(path.join(out,'prepare-edit-result.json'),JSON.stringify(result,null,2));console.log(JSON.stringify(result));return;
    }
    let expectedPosts = 2;
    let finalDraft = '';
    if (chatgptConnection || unknownReceipt) {
      const check = page.getByRole('button', { name: '核对发送状态' });
      const retry = page.getByRole('button', { name: '重试发送' });
      if (unknownReceipt) {
        assert.equal(await retry.count(), 0);
        const checksBefore = receiptChecks;
        await check.tap();
        await check.waitFor();
        assert.ok(receiptChecks > checksBefore, 'Explicit reconciliation queries the receipt');
        assert.equal(submissions.length, 1, 'An uncertain receipt must never cause a new submission');
        receiptAvailable = true;
        await check.tap();
        await retry.waitFor();
        assert.equal(submissions.length, 1, 'Confirming non-delivery does not submit the retry');
      } else {
        const previousId = submissions[0].requestId;
        await retry.evaluate(button => { button.click(); button.click(); });
        await page.waitForFunction(id => [...document.querySelectorAll('[data-reply-id] .msg-delivery[data-state="failed"]')]
          .some(label => label.closest('[data-reply-id]').dataset.replyId !== id), previousId);
        await page.waitForFunction(() => document.querySelectorAll('.msg-delivery-action[data-reply-action="retry"]').length === 1);
        assert.equal(submissions.length, 2, 'One tap sequence produces one additional submission');
        await page.waitForFunction(text => document.getElementById('input').value === text, prompt);
        finalDraft = '后来写的草稿';
        await page.locator('#input').fill(finalDraft);
        expectedPosts++;
      }
      if (chatgptConnection) {
        const repair = page.getByRole('button', {name:'修复连接', exact:true});
        await repair.tap();
        assert.match(await page.locator('#bridge-repair-dialog[open]').innerText(), /不会自动发送/);
        await page.locator('#bridge-repair-cancel').tap();
        assert.equal(repairs, 0);
        await repair.tap();
        await page.locator('#bridge-repair-confirm').tap();
        await page.getByText('连接已恢复，请点「重试发送」', {exact:true}).waitFor();
        assert.equal(repairs, 1);
        assert.equal(submissions.length, 2);
        assert.equal(await page.locator('#input').inputValue(), finalDraft);
      } else desktopConnected = true;
      await retry.tap();
    } else await page.locator('#send-btn').tap();
    const deadline = Date.now() + 15000;
    while (!(await readSubmissions()).some(row => row.state === 'accepted')) {
      assert.ok(Date.now() < deadline, 'Retry acceptance must reach the durable ledger');
      await page.waitForTimeout(50);
    }
    if (submissions.length !== expectedPosts) console.error(JSON.stringify({ routes, submissions: submissions.map(s => s.requestId), rows: await readSubmissions(), body: await page.locator('body').innerText() }));
    assert.equal(submissions.length, expectedPosts);
    assert.equal(new Set(submissions.map(row => row.requestId)).size, expectedPosts);
    assert.equal(await page.locator('#input').inputValue(), finalDraft);
    assert.equal(await page.locator('#attach-strip img').count(), finalDraft && withImage ? 1 : 0);
    if (chatgptConnection || unknownReceipt) {
      const rows = await readSubmissions();
      assert.equal(rows.filter(row => row.state === 'rejected' && row.noticeDismissed).length, expectedPosts - 1);
      await reload();
      assert.equal(await page.locator('#input').inputValue(), finalDraft);
      assert.equal(await page.locator('.msg-delivery[data-state="failed"]').count(), 0);
      assert.equal(submissions.length, expectedPosts);
    }
    assert.deepEqual(errors, []);
    const result = { ok: true, rateLimited, draftBurst, ...(draftBurst ? { pendingDraftReports: draftReports.length } : {}), ...(chatgptNotReady ? { compactNotice: true } : {}), chatgptConnection, unknownReceipt, shellVersion: shell.version, device:deviceName, engine: useChromium ? 'Chromium phone viewport' : 'WebKit iPhone 13', withImage, submissions: submissions.length, errorRestored: true, draftSurvivesReload: true, retryAccepted: true, errors };
    fs.writeFileSync(path.join(out, (useChromium ? 'chromium' : 'webkit') + '-result.json'), JSON.stringify(result, null, 2)); console.log(JSON.stringify(result));
  } finally { releaseDraft(); await browser?.close(); for (const stream of streams) stream.end(); server.closeAllConnections(); await new Promise(resolve => server.close(resolve)); }
})().catch(error => { console.error(error.stack); process.exitCode = 1; });
