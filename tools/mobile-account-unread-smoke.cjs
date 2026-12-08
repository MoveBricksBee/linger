// Private phone-shell/IndexedDB fixtures. No production accounts or model calls.
'use strict';
const assert = require('node:assert/strict');
const crypto = require('node:crypto'), fs = require('node:fs'), http = require('node:http'), path = require('node:path');
const { pathToFileURL } = require('node:url');
const { chromium, webkit, devices } = require(process.env.LINGER_PLAYWRIGHT_MODULE || 'playwright');
const { browserPath } = require('./decision-test-runtime.cjs');
const output = path.resolve(process.env.LINGER_UNREAD_OUTPUT || 'output/mobile-account-unread-20261117');
const reviewOnly = process.argv.includes('--review-only');
const reliabilityOnly = process.argv.includes('--reliability-only');
const secret = 'a'.repeat(64), challenge = 'c'.repeat(64);
const key = crypto.createHash('sha256').update('linger-e2ee-v1\0' + secret).digest();
const aad = (direction, envelope) => Buffer.from(JSON.stringify([1, direction, 'workspace-secure', challenge, envelope.requestId, envelope.issuedAt]));
function decrypt(envelope) {
  const bytes = Buffer.from(envelope.ciphertext, 'base64');
  const cipher = crypto.createDecipheriv('aes-256-gcm', key, Buffer.from(envelope.iv, 'base64'));
  cipher.setAAD(aad('request', envelope)); cipher.setAuthTag(bytes.subarray(-16));
  return JSON.parse(Buffer.concat([cipher.update(bytes.subarray(0, -16)), cipher.final()]));
}
function encrypt(value, request) {
  const iv = crypto.randomBytes(12);
  const envelope = { version: 1, workspaceId: 'workspace-secure', challenge, requestId: request.requestId, issuedAt: request.issuedAt, iv: iv.toString('base64') };
  const cipher = crypto.createCipheriv('aes-256-gcm', key, iv); cipher.setAAD(aad('response', envelope));
  envelope.ciphertext = Buffer.concat([cipher.update(JSON.stringify(value)), cipher.final(), cipher.getAuthTag()]).toString('base64');
  return envelope;
}
(async () => {
  fs.mkdirSync(output, { recursive: true });
  const { loadPhoneShell } = await import(pathToFileURL(path.resolve(__dirname, '../relay/phone-shell.mjs')));
  const shell = loadPhoneShell(path.resolve(__dirname, '../src-tauri/src/mobile/web'));
  const reports = [];
  for (const [name, type, device] of [['android-chromium', chromium, 'Pixel 5'], ['iphone-webkit', webkit, 'iPhone 13']]) {
    const streams = new Set(), calls = [], errors = [];
    let offlineA = false, offlineB = false, unauthorizedB = false, inspectFailB = false, activeReplying = false, sinceB = 200, holdB = false, releaseB, heldB = false;
    const frame = account => ({
      sessions: ['s1', 's2', 'busy', 'grokbot-idle', ...(account === 'direct' ? ['direct-extra'] : [])].map(id => ({ id, title: account + ' · ' + id, messageCount: 0 })),
      waitSnapshot: { sessionRuntimeStatuses: {
        s1: { status: 'waitingUser', since: 100 }, s2: { status: account === 'a' && activeReplying ? 'replying' : 'waitingUser', since: account === 'b' ? sinceB : 200 },
        busy: { status: 'waitingUser', since: 200 }, 'grokbot-idle': { status: 'waitingUser', since: 200, cdpUp: true },
        ghost: { status: 'waitingUser', since: 200 },
        ...(account === 'direct' ? { 'direct-extra': { status: 'waitingUser', since: 200 } } : {}),
      }, sessionFronts: {}, sessionQueueCounts: {} },
      busyAuto: { pending: [{ sessionId: 'busy' }] }, composerLive: {}, ts: Date.now(),
    });
    const json = (res, status, value, headers = {}) => { res.writeHead(status, { 'Content-Type': 'application/json', ...headers }); res.end(JSON.stringify(value)); };
    const server = http.createServer(async (req, res) => {
      try {
        const url = new URL(req.url, 'http://fixture'), account = url.searchParams.get('s')?.replace('phone-', '')
          || (url.searchParams.get('k') === 'direct-key' ? 'direct' : undefined);
        calls.push({ path: url.pathname, method: req.method, account, device: url.searchParams.get('device') });
        if (url.pathname === '/_account/me') {
          const id = String(req.headers.authorization || '').replace('Bearer phone-', '');
          if (id === 'b' && inspectFailB) return json(res, 503, { error: 'offline' });
          return json(res, 200, { kind: 'phone', userId: 'user-' + id, email: id + '@example.com' });
        }
        if (url.pathname === '/api/devices') {
          if (account === 'b' && unauthorizedB) return json(res, 401, { error: 'unauthorized' });
          if (account === 'relay-busy') return json(res, 503, { error: 'relay busy' });
          if (account === 'invalid-directory') return json(res, 200, { ok: true, devices: [{ id: 'machine-invalid', online: 'unknown' }] });
          const devices = account === 'unknown' ? [] : [{ id: account === 'offline' ? 'machine-offline' : 'machine-' + account.padEnd(8, 'x'),
            online: !(account === 'a' && offlineA || account === 'b' && offlineB || account === 'offline') }];
          if (account === 'a' && offlineA || ['offline', 'multiple'].includes(account)) devices.push({ id: 'machine-other', online: true });
          return json(res, 200, { ok: true, devices });
        }
        if (url.pathname === '/api/connection') {
          if (account === 'b' && unauthorizedB) return json(res, 401, { error: 'unauthorized' });
          if (account === 'offline') return json(res, 503, { error: 'selected_device_offline', devices: [{ id: 'machine-other', online: true }] });
          if (account === 'unknown' || account === 'b' && offlineB) return json(res, 503, { error: 'desktop offline' });
          if (account === 'a' && offlineA) {
            const alternative = [{ id: 'machine-other', online: true }];
            if (url.searchParams.get('device') === 'machine-axxxxxxx') return json(res, 503, { error: 'selected_device_offline', devices: alternative });
            return json(res, 200, { userId: 'user-a', workspaceId: 'workspace-alternative', generation: 1, capabilities: ['workspace-guard-v1'] }, { 'X-Linger-Device': 'machine-other' });
          }
          if (account === 'relay-busy') return json(res, 503, { error: 'relay busy' });
          if (account === 'multiple') return json(res, 409, { error: 'device_selection_required', devices: [{ online: true }, { online: true }] });
          return json(res, 200, { userId: 'user-' + account, workspaceId: 'workspace-' + account, generation: 1,
            capabilities: ['workspace-guard-v1'], ...(account === 'secure' ? { e2ee: { version: 1, required: true, challenge, serverNowMs: Date.now() } } : {}) },
          { 'X-Linger-Device': 'machine-' + account.padEnd(8, 'x') });
        }
        if (url.pathname === '/api/secure') {
          let body = ''; for await (const chunk of req) body += chunk;
          const envelope = JSON.parse(body), request = decrypt(envelope), query = new URLSearchParams(request.query);
          assert.equal(account, 'secure'); assert.equal(request.method, 'GET'); assert.equal(request.path, '/api/state');
          assert.equal(query.get('workspaceId'), 'workspace-secure'); assert.equal(query.get('generation'), '1');
          assert.equal(url.searchParams.get('device'), 'machine-securexx');
          return json(res, 200, encrypt({ status: 200, contentType: 'application/json', bodyB64: Buffer.from(JSON.stringify(frame(account))).toString('base64') }, envelope));
        }
        if (url.pathname === '/api/state') {
          assert.notEqual(account, 'secure', 'encrypted accounts never use a plaintext state read');
          assert.equal(url.searchParams.get('workspaceId'), 'workspace-' + account);
          assert.equal(url.searchParams.get('generation'), '1');
          if (account === 'b') assert.equal(url.searchParams.get('device'), 'machine-bxxxxxxx');
          const result = frame(account);
          if (account === 'b' && holdB) { holdB = false; heldB = true; await new Promise(resolve => { releaseB = resolve; }); }
          if (!res.destroyed) json(res, 200, result); return;
        }
        if (url.pathname === '/api/events') {
          res.writeHead(200, { 'Content-Type': 'text/event-stream' }); streams.add(res); res.on('close', () => streams.delete(res));
          return res.write('event: state\ndata: ' + JSON.stringify(frame(account)) + '\n\n');
        }
        if (url.pathname.startsWith('/api/')) return json(res, 200, { ok: true, commands: [], models: [], sessions: [] });
        if (url.pathname === '/peer') { res.writeHead(200, { 'Content-Type': 'text/html' }); return res.end('<!doctype html><title>Unread peer fixture</title>'); }
        const asset = shell.resources.get(url.pathname === '/phone/' ? '/index.html' : url.pathname);
        if (!asset) return json(res, 404, {});
        res.writeHead(200, { 'Content-Type': asset.type }); res.end(asset.bytes);
      } catch (error) { errors.push(error.message); if (!res.headersSent) json(res, 500, { error: 'fixture_error' }); else res.end(); }
    });
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    const origin = 'http://127.0.0.1:' + server.address().port;
    let browser, page;
    try {
      browser = await type.launch({ headless: true, ...(type === chromium ? { executablePath: browserPath() }
        : process.env.LINGER_WEBKIT_EXECUTABLE ? { executablePath: process.env.LINGER_WEBKIT_EXECUTABLE } : {}) });
      const context = await browser.newContext({ ...devices[device], serviceWorkers: 'block' });
      page = await context.newPage(); page.setDefaultTimeout(10000);
      page.on('pageerror', error => errors.push(error.message));
      await page.goto(origin + '/phone/#s=phone-a', { waitUntil: 'domcontentloaded' });
      await page.waitForFunction(() => document.getElementById('turn-badge')?.textContent === '全部未读 2');
      await page.evaluate(async ({ origin, secret }) => {
        const db = await LingerAccountStore.AccountStore.open();
        await db.identity(null, (_, accounts) => accounts.push(...['b', 'offline', 'unknown', 'expired', 'secure', 'relay-busy', 'multiple', 'invalid-directory'].map(id => ({
          id, userId: 'user-' + id, email: id + '@example.com', token: 'phone-' + id, status: id === 'expired' ? 'reauth_required' : 'saved', lastUsedAt: 0,
          ...(id === 'offline' ? { selectedDeviceId: 'machine-offline' } : {}),
        }))));
        const scope = id => JSON.stringify([origin, 'user-' + id, 'workspace-' + id]);
        localStorage.setItem('linger.partition.' + scope('b') + '.linger.mobile.seenTurns.v1', JSON.stringify({ s1: 100 }));
        await db.put('meta', { id: 'unread:offline', accountId: 'offline', scope: scope('offline'), count: 7 });
        await db.put('meta', { id: 'e2ee:workspace-secure', secret });
      }, { origin, secret });
      await page.reload({ waitUntil: 'domcontentloaded' });
      await page.waitForSelector('.session-item');
      const unread = id => page.locator('[data-account-unread="' + id + '"]');
      const presence = id => page.locator('[data-account-row="' + id + '"] .account-presence');
      const waitPresence = (id, state, timeout = 10000) => presence(id).and(page.locator('[data-presence="' + state + '"]')).waitFor({ timeout });
      const open = () => page.evaluate(() => LingerMobileAccounts.open());
      const close = () => page.evaluate(() => document.getElementById('mobile-account-panel').close());
      const ready = (id, text, timeout = 10000) => page.waitForFunction(({ id, text }) => {
        const node = document.querySelector('[data-account-unread="' + id + '"]');
        return node?.textContent === text && node.getAttribute('aria-busy') !== 'true';
      }, { id, text }, { timeout });
      const scopeBefore = await page.evaluate(() => LingerMobileAccounts.activeScope());
      await open();
      await ready('b', '1 未读');
      await ready('secure', '2 未读');
      await ready('offline', '上次 7 未读');
      assert.equal(await unread('unknown').textContent(), '未同步', 'offline without a cached count is unknown, not zero');
      assert.match(await unread('expired').textContent(), /登录/);
      assert.equal(await page.locator('.account-select[aria-current="true"] [data-account-unread]').textContent(), '2 未读');
      const a = page.locator('.account-select[aria-current="true"]');
      await a.locator('[data-presence="online"]').waitFor();
      assert.equal(await a.locator('.account-presence').textContent(), '在线');
      assert.equal(await a.getAttribute('aria-describedby'), await a.locator('.account-presence').getAttribute('id'));
      for (const [id, state, label] of [['b', 'online', '在线'], ['offline', 'offline', '离线'], ['unknown', 'offline', '离线'],
        ['expired', 'unknown', '状态未知'], ['relay-busy', 'unknown', '状态未知'], ['multiple', 'online', '在线'], ['invalid-directory', 'unknown', '状态未知']]) {
        await waitPresence(id, state);
        assert.equal(await presence(id).textContent(), label);
      }
      assert.ok(calls.some(call => call.path === '/api/connection' && call.account === 'offline' && call.device === 'machine-offline'));
      assert.equal(await page.evaluate(() => LingerMobileAccounts.activeScope()), scopeBefore, 'opening summaries leaves the active workspace unchanged');
      assert.equal(calls.some(call => call.path === '/api/events' && call.account !== 'a'), false, 'inactive accounts do not subscribe to SSE');
      assert.equal(calls.some(call => ['/api/connection', '/api/devices'].includes(call.path) && call.account === 'expired'), false, 'expired accounts are not probed');
      assert.equal(calls.some(call => call.method === 'POST' && call.account !== 'a' && call.path !== '/api/secure'), false, 'summary reads never send or change account state');
      await page.screenshot({ path: path.join(output, name + '-account-counts.png') });
      if (!reviewOnly && !reliabilityOnly) {
        await page.evaluate(() => {
          const row = document.querySelector('[data-account-row="b"]');
          window.__networkAccountMenu = row.querySelector('details');
          window.__networkAccountMenu.open = true;
          window.__networkAccountMenu.querySelector('summary').focus();
        });
        await context.setOffline(true);
        await page.waitForFunction(() => !navigator.onLine);
        await waitPresence('b', 'unknown', 3000);
        await a.locator('[data-presence="unknown"]').waitFor({ timeout: 3000 });
        await ready('b', '上次 1 未读', 3000);
        await context.setOffline(false);
        await page.waitForFunction(() => navigator.onLine);
        await waitPresence('b', 'online', 5000);
        await a.locator('[data-presence="online"]').waitFor({ timeout: 5000 });
        await ready('b', '1 未读', 5000);
        assert.equal(await page.evaluate(() => window.__networkAccountMenu.isConnected && window.__networkAccountMenu.open
          && document.activeElement === window.__networkAccountMenu.querySelector('summary')), true,
        'disconnecting and reconnecting preserve the management menu and keyboard focus');
      }
      if (reliabilityOnly) {
        await close();
        await page.evaluate(origin => {
          localStorage.setItem('linger.partition.' + JSON.stringify([origin, 'user-b', 'workspace-b'])
            + '.linger.mobile.seenTurns.v1', JSON.stringify({ s1: 100, s2: 200 }));
          const proto = LingerAccountStore.AccountStore.prototype, original = proto.cacheUnread;
          proto.cacheUnread = function (account, ...args) {
            return account.id === 'b' ? Promise.reject(new DOMException('fixture quota', 'QuotaExceededError')) : original.call(this, account, ...args);
          };
          window.__restoreUnreadCache = () => { proto.cacheUnread = original; };
        }, origin);
        await open();
        await page.waitForFunction(() => document.querySelector('[data-account-unread="b"]').getAttribute('aria-busy') === 'false');
        assert.equal(await unread('b').textContent(), '0 未读', 'a failed local cache write must still display the successfully fetched count');
        assert.equal(await page.evaluate(async () => (await (await LingerAccountStore.AccountStore.open()).get('meta', 'unread:b')).count), 1,
          'the fixture actually prevented persistence');
        await close(); offlineB = true;
        await open(); await ready('b', '上次 0 未读');
        await page.evaluate(() => {
          window.__restoreUnreadCache();
          window.__peerAccountRow = document.querySelector('[data-account-unread="b"]').closest('.account-panel-row');
          window.__peerAccountRow.querySelector('details').open = true;
          window.__peerAccountRow.querySelector('summary').focus();
        });
        const peer = await context.newPage(); await peer.goto(origin + '/peer');
        await peer.addScriptTag({ url: origin + '/account-store.js' });
        await peer.evaluate(async () => {
          const db = await LingerAccountStore.AccountStore.open(), old = await db.get('meta', 'unread:b');
          await db.put('meta', { ...old, count: 9, updatedAt: Date.now() });
          window.__fixtureChannel = new BroadcastChannel('linger-accounts-v1');
          window.__fixtureChannel.postMessage({ type: 'unread', accountId: 'b', tabId: 'fixture-peer' });
        });
        await ready('b', '上次 9 未读');
        assert.equal(await page.evaluate(() => window.__peerAccountRow.isConnected && window.__peerAccountRow.querySelector('details').open
          && document.activeElement === window.__peerAccountRow.querySelector('summary')), true, 'a peer unread update must preserve the open account menu and focus');
        await peer.evaluate(async origin => {
          const db = await LingerAccountStore.AccountStore.open(), meta = await db.meta();
          const scope = JSON.stringify([origin, 'user-a', 'workspace-a']);
          localStorage.setItem('linger.partition.' + scope + '.linger.mobile.seenTurns.v1', JSON.stringify({ s1: 100 }));
          await db.put('meta', { id: 'unread:' + meta.activeAccountId, accountId: meta.activeAccountId, scope, count: 1, updatedAt: Date.now() });
          window.__fixtureChannel.postMessage({ type: 'unread', accountId: meta.activeAccountId, tabId: 'fixture-peer' });
        }, origin);
        await page.waitForFunction(() => document.getElementById('turn-badge').textContent === '全部未读 1'
          && document.querySelector('.account-select[aria-current="true"] [data-account-unread]').textContent === '1 未读');
        assert.equal(await page.evaluate(() => window.__peerAccountRow.isConnected && window.__peerAccountRow.querySelector('details').open), true);
        await peer.evaluate(async origin => {
          const db = await LingerAccountStore.AccountStore.open(), meta = await db.meta(), scope = JSON.stringify([origin, 'user-a', 'workspace-a']);
          // A stale second page has only its own read mark. Merging it must
          // retain the first page's mark instead of making that session unread.
          localStorage.setItem('linger.partition.' + scope + '.linger.mobile.seenTurns.v1', JSON.stringify({ s2: 200 }));
          await db.put('meta', { id: 'unread:' + meta.activeAccountId, accountId: meta.activeAccountId, scope, count: 1, updatedAt: Date.now() });
          window.__fixtureChannel.postMessage({ type: 'unread', accountId: meta.activeAccountId, tabId: 'fixture-peer' });
        }, origin);
        await page.waitForFunction(() => document.getElementById('turn-badge').hidden
          && document.querySelector('.account-select[aria-current="true"] [data-account-unread]').textContent === '0 未读');
        assert.deepEqual(await peer.evaluate(origin => JSON.parse(localStorage.getItem('linger.partition.'
          + JSON.stringify([origin, 'user-a', 'workspace-a']) + '.linger.mobile.seenTurns.v1')), origin), { s1: 100, s2: 200 });
        await peer.close();
        assert.deepEqual(errors, []);
        reports.push({ browser: name, version: browser.version(), cacheWriteFailureKeepsFetchedCount: true, peerUnreadPreservesFocus: true, peerReadLedgerSync: true, peerReadMarksMerge: true });
        continue;
      }
      if (reviewOnly) {
        // Hold an IndexedDB read of the old count while an earlier HTTP read
        // commits a newer one. Reopening offline must retain the newer cache.
        await close();
        await page.evaluate(origin => localStorage.setItem('linger.partition.' + JSON.stringify([origin, 'user-b', 'workspace-b'])
          + '.linger.mobile.seenTurns.v1', JSON.stringify({ s1: 100, s2: 200 })), origin);
        holdB = true; heldB = false; await open();
        const heldDeadline = Date.now() + 10000;
        while (!heldB) {
          if (Date.now() > heldDeadline) throw Error('held review state read was not started');
          await new Promise(resolve => setTimeout(resolve, 25));
        }
        await page.evaluate(() => {
          const proto = LingerAccountStore.AccountStore.prototype, original = proto.get;
          let hold = true;
          proto.get = async function (name, id) {
            const row = await original.call(this, name, id);
            if (hold && name === 'meta' && id === 'unread:b') {
              hold = false; window.__oldUnreadCaptured = true;
              await new Promise(resolve => { window.__releaseOldUnread = resolve; });
            }
            return row;
          };
          window.__restoreUnreadGet = () => { proto.get = original; };
          window.__slowAccountOpen = LingerMobileAccounts.open();
        });
        await page.waitForFunction(() => window.__oldUnreadCaptured);
        releaseB(); releaseB = null; await ready('b', '0 未读'); offlineB = true;
        await page.evaluate(async () => { window.__releaseOldUnread(); await window.__slowAccountOpen; window.__restoreUnreadGet(); });
        await page.waitForFunction(() => document.querySelector('[data-account-unread="b"]').getAttribute('aria-busy') === 'false');
        assert.equal(await unread('b').textContent(), '上次 0 未读', 'a slow directory snapshot cannot roll back a freshly synchronized count');
        offlineB = false; await close(); await open(); await ready('b', '0 未读');
        await page.evaluate(() => {
          window.__reviewAccountRow = document.querySelector('[data-account-unread="b"]').closest('.account-panel-row');
          window.__reviewAccountRow.querySelector('details').open = true;
          window.__reviewAccountRow.querySelector('summary').focus();
        });
        activeReplying = true;
        for (const stream of streams) stream.write('event: state\ndata: ' + JSON.stringify(frame('a')) + '\n\n');
        await page.waitForFunction(() => document.querySelector('.account-select[aria-current="true"] [data-account-unread]').textContent === '1 未读');
        assert.equal(await page.evaluate(() => window.__reviewAccountRow.isConnected && window.__reviewAccountRow.querySelector('details').open
          && document.activeElement === window.__reviewAccountRow.querySelector('summary')), true, 'active unread updates preserve the account menu and focus');
        await close();
        holdB = true; heldB = false; inspectFailB = true; await open();
        const cancelDeadline = Date.now() + 10000;
        while (!heldB) {
          if (Date.now() > cancelDeadline) throw Error('cancel review state read was not started');
          await new Promise(resolve => setTimeout(resolve, 25));
        }
        await waitPresence('b', 'online');
        await page.locator('.account-select[aria-label="切换到，b@example.com"]').click();
        await page.waitForFunction(() => document.querySelector('[data-account-error]').textContent.includes('暂时无法检查登录态')
          && document.getElementById('mobile-account-panel').getAttribute('aria-busy') === 'false');
        assert.equal(await unread('b').getAttribute('aria-busy'), 'false', 'a failed account switch cannot leave a cancelled unread read spinning');
        assert.equal(await presence('b').textContent(), '在线', 'a failed switch preserves the device status already confirmed');
        releaseB(); releaseB = null; inspectFailB = false; await close();
        const originalCache = await page.evaluate(async () => {
          const db = await LingerAccountStore.AccountStore.open(), meta = await db.meta();
          window.__reviewAccountId = meta.activeAccountId;
          const cache = await db.get('meta', 'unread:' + meta.activeAccountId);
          await db.identity(null, next => { next.mode = 'direct'; next.directToken = 'direct-key'; });
          return cache;
        });
        await page.reload({ waitUntil: 'domcontentloaded' });
        await page.waitForFunction(() => document.getElementById('turn-badge')?.textContent === '全部未读 3');
        assert.equal(await page.evaluate(() => JSON.parse(LingerMobileAccounts.activeScope())[1]), 'user-direct', 'direct workspace ownership comes from its connection');
        assert.match(await page.locator('#mobile-account-entry').textContent(), /直连/);
        const afterDirect = await page.evaluate(async () => {
          const db = await LingerAccountStore.AccountStore.open(), meta = await db.meta();
          return db.get('meta', 'unread:' + meta.activeAccountId);
        });
        assert.deepEqual(afterDirect, originalCache, 'a direct connection must not write its workspace/count into a saved account cache');
        assert.deepEqual(errors, []);
        reports.push({ browser: name, version: browser.version(), staleSnapshotGuard: true, activeUnreadPreservesFocus: true, cancelledReadSettles: true, directCacheIsolation: true });
        continue;
      }
      await close();
      await page.evaluate(origin => localStorage.setItem('linger.partition.' + JSON.stringify([origin, 'user-b', 'workspace-b']) + '.linger.mobile.seenTurns.v1', JSON.stringify({ s1: 100, s2: 200 })), origin);
      holdB = true; heldB = false;
      await open(); await waitPresence('b', 'online');
      const summaryStartedAt = Date.now();
      while (!heldB) {
        if (Date.now() - summaryStartedAt > 10000) throw Error('periodic refresh fixture did not start the unread request');
        await new Promise(resolve => setTimeout(resolve, 25));
      }
      await page.evaluate(() => {
        window.__unreadRow = document.querySelector('[data-account-unread="b"]').closest('.account-panel-row');
        window.__unreadRow.querySelector('details').open = true;
        window.__unreadRow.querySelector('summary').focus();
      });
      await new Promise(resolve => setTimeout(resolve, 6500));
      releaseB(); releaseB = null;
      await ready('b', '0 未读');
      sinceB = 300; offlineA = true;
      await a.locator('[data-presence="offline"]').waitFor({ timeout: Math.max(1000, 19500 - (Date.now() - summaryStartedAt)) });
      await ready('b', '1 未读', 20000);
      assert.equal(await page.evaluate(() => window.__unreadRow === document.querySelector('[data-account-unread="b"]').closest('.account-panel-row')
        && window.__unreadRow.querySelector('details').open && document.activeElement === window.__unreadRow.querySelector('summary')), true,
      'periodic refresh preserves the account button, open management menu and focus');
      await close();
      offlineA = false; offlineB = true;
      await open(); await ready('b', '上次 1 未读');
      await a.locator('[data-presence="online"]').waitFor();
      await waitPresence('b', 'offline');
      assert.match(await unread('b').getAttribute('title'), /离线|失败|同步/);
      await close(); offlineB = false; unauthorizedB = true;
      await open(); await ready('b', '上次 1 未读');
      await waitPresence('b', 'unknown');
      assert.match(await unread('b').getAttribute('title'), /重新登录/);
      await close(); unauthorizedB = false;
      // An aborted old read must not replace the fresh active-account count.
      holdB = true; heldB = false;
      await open(); await page.waitForFunction(() => document.querySelector('[data-account-unread="b"]').getAttribute('aria-busy') === 'true');
      await waitPresence('b', 'online');
      await new Promise((resolve, reject) => {
        const end = Date.now() + 10000;
        const poll = () => heldB ? resolve() : Date.now() > end ? reject(Error('held state read was not started')) : setTimeout(poll, 25); poll();
      });
      await page.evaluate(origin => localStorage.setItem('linger.partition.' + JSON.stringify([origin, 'user-b', 'workspace-b']) + '.linger.mobile.seenTurns.v1', JSON.stringify({ s1: 100, s2: 300 })), origin);
      await page.locator('.account-select[aria-label="切换到，b@example.com"]').click();
      await page.waitForFunction(() => document.getElementById('mobile-account-entry')?.textContent === 'b@example.com' && document.getElementById('turn-badge').hidden);
      releaseB(); releaseB = null;
      await open(); await ready('b', '0 未读');
      assert.equal(await page.evaluate(async () => (await (await LingerAccountStore.AccountStore.open()).get('meta', 'unread:b'))?.count), 0);
      // A removed account cannot be resurrected by an already-started cache write.
      const savedAfterRemoval = await page.evaluate(async () => {
        const db = await LingerAccountStore.AccountStore.open(), meta = await db.meta(), account = await db.get('accounts', 'secure');
        await db.identity(null, (_, accounts) => accounts.splice(accounts.findIndex(row => row.id === 'secure'), 1), { accountId: 'secure', userId: 'user-secure' });
        const saved = await db.cacheUnread(account, { id: 'unread:secure', accountId: 'secure', count: 9, updatedAt: Date.now() }, meta.revision);
        return { saved, row: await db.get('meta', 'unread:secure') || null };
      });
      assert.deepEqual(savedAfterRemoval, { saved: false, row: null });
      assert.deepEqual(errors, []);
      reports.push({ browser: name, version: browser.version(), unopenedAccount: true, sharedReadLedger: true, periodicRefreshPreservesFocus: true,
        offlineCache: true, invalidCredentialPreservesCache: true, encryptedRead: true, switchRace: true, removedAccountGuard: true,
        accountPresence: true, phoneReconnectPreservesFocus: true, slowUnreadKeepsPresenceCadence: true });
    } catch (error) {
      if (page) await page.screenshot({ path: path.join(output, name + '-failure.png') }).catch(() => {});
      if (page) console.error(name, await page.evaluate(() => ({
        panel: document.getElementById('mobile-account-panel').open,
        rows: [...document.querySelectorAll('[data-account-unread]')].map(node => ({ id: node.dataset.accountUnread, text: node.textContent, title: node.title, busy: node.getAttribute('aria-busy') })),
      })).catch(() => null), { calls: calls.filter(call => ['/api/connection', '/api/devices', '/api/state', '/api/secure'].includes(call.path)), errors });
      throw error;
    } finally {
      releaseB?.();
      if (browser) await browser.close();
      for (const stream of streams) stream.destroy();
      server.closeAllConnections(); await new Promise(resolve => server.close(resolve));
    }
  }
  fs.writeFileSync(path.join(output, reliabilityOnly ? 'reliability-report.json' : reviewOnly ? 'review-report.json' : 'report.json'), JSON.stringify({ ok: true, physicalDevice: false, reports }, null, 2) + '\n');
  console.log('PASS account unread summaries before switching: ' + reports.map(row => row.browser).join(', ') + '. Evidence: ' + output);
})().catch(error => { console.error(error); process.exitCode = 1; });
