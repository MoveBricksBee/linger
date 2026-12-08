// Exercise HTTP/SSE transcript races in isolated phone browsers. No live requests.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path'), http = require('node:http'), crypto = require('node:crypto');
const cp = require('node:child_process'), spawn = cp.spawn;
cp.spawn = (command, args, options) => spawn(command, args, { ...options, windowsHide: true });
require('node:module').syncBuiltinESMExports();
const { chromium, webkit, devices } = require(process.env.LINGER_PLAYWRIGHT_MODULE || 'D:/Python/Lib/site-packages/playwright/driver/package');
const arg = name => process.argv.find(value => value.startsWith('--' + name + '='))?.slice(name.length + 3);
const output = path.resolve(arg('out') || path.join(__dirname, '../output/history-preview-20261117/candidate'));
const sid = 'chatgpt-history-cache-race';
const seed = () => Array.from({ length: 3 }, (_, i) => [
  { id: 'user-' + i, role: 'user', body: '历史提问 ' + i, ts: 100 + i * 2 },
  { id: 'answer-' + i, role: 'assistant', body: '完整历史回答 ' + i, ts: 101 + i * 2 },
]).flat();
const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
(async () => {
  fs.mkdirSync(output, { recursive: true });
  const { loadPhoneShell } = await import('../relay/phone-shell.mjs');
  const shell = loadPhoneShell(path.resolve(__dirname, '../src-tauri/src/mobile/web'));
  if (arg('resource-dir')) for (const [route, asset] of shell.resources) {
    const file = path.join(path.resolve(arg('resource-dir')), route.slice(1));
    if (fs.existsSync(file)) asset.bytes = fs.readFileSync(file);
  }
  if (arg('app-file')) shell.resources.get('/app.js').bytes = fs.readFileSync(path.resolve(arg('app-file')));
  const streams = new Set(), sockets = new Set(), pending = new Set();
  const errors = [], results = [], failures = [];
  let rows, revision = Date.now(), hold = false, stale = null, reads = 0, sends = 0;
  let recentCase = '', pages = 0;
  let validateCache = false, compact = false, historyTransfers = [];
  const recentCount = () => recentCase === 'recent-long' ? 12 : 2;
  const idleSession = () => compact || recentCase === 'recent-long';
  const revisionOf = messages => crypto.createHash('sha256').update(JSON.stringify(messages)).digest('hex');
  const frame = (view = false) => ({ ts: ++revision, viewSessionId: view ? sid : null,
    sessions: [{ id: sid, title: '历史缓存竞态', platform: 'chatgpt', messageCount: rows.length,
      ...(idleSession() ? {lastPreview: '已在列表里的摘要', lastTs: rows.at(-1).ts, lastRole: rows.at(-1).role} : {lastMessage: rows.at(-1)}) }],
    activeSession: view ? { id: sid, title: '历史缓存竞态', platform: 'chatgpt', messages: structuredClone(rows),
      ...(validateCache ? {historyRevision: revisionOf(rows)} : {}) } : null,
    bridgeConnected: true, chatgptPortUp: true, composerLive: {}, outbox: [], outboxCounts: {},
    busyAuto: { sessions: {}, pending: [] },
    waitSnapshot: { sessionFronts: {}, sessionRuntimeStatuses: idleSession() ? {} : { [sid]: { status: 'waitingUser', since: 1 } } } });
  const emit = data => { for (const stream of streams) stream.write('event: state\ndata: ' + JSON.stringify(data) + '\n\n'); };
  const release = () => { hold = false; for (const reply of [...pending]) { pending.delete(reply); reply(); } };
  const server = http.createServer(async (req, res) => {
    try {
      const url = new URL(req.url, 'http://fixture');
      let raw = ''; for await (const chunk of req) raw += chunk;
      const body = raw ? JSON.parse(raw) : {};
      const json = value => { if (!res.destroyed) { res.setHeader('content-type', 'application/json'); res.end(JSON.stringify(value)); } };
      if (url.pathname === '/api/connection') return json({ ok: true, workspaceId: 'history-cache-fixture', userId: 'fixture-user', generation: 1, capabilities: ['workspace-guard-v1'] });
      if (url.pathname === '/api/events') {
        res.writeHead(200, { 'content-type': 'text/event-stream' }); streams.add(res); res.on('close', () => streams.delete(res));
        return res.write('event: state\ndata: ' + JSON.stringify(frame()) + '\n\n');
      }
      if (url.pathname === '/api/view' && !body.includeFrame) return json({ ok: true });
      if (url.pathname === '/api/view' || url.pathname === '/api/state') {
        const post = url.pathname === '/api/view', view = post ? body.sessionId : url.searchParams.get('view');
        if (!view) return json(frame());
        reads++;
        if (post && body.preferRecent) {
          assert.equal(body.historyFirst === true, idleSession());
          assert.equal(body.includeMirror, true);
        }
        const snapshot = stale ? structuredClone(stale) : frame(true);
        if (validateCache) {
          const known = post ? body.knownHistoryRevision : url.searchParams.get('knownHistoryRevision');
          if (known === snapshot.activeSession.historyRevision) {
            delete snapshot.activeSession.messages;
            snapshot.activeSession.historyUnchanged = true;
          }
          historyTransfers.push(snapshot.activeSession.messages?.length || 0);
        }
        const recent = post && (recentCase || compact && body.historyFirst) && body.preferRecent;
        if (recent) pages++;
        const reply = () => json(recent ? { ok: true, recentSession: { id: sid, messageCount: snapshot.sessions[0].messageCount,
          ...(compact ? { messages: snapshot.activeSession.messages, historyRevision: snapshot.activeSession.historyRevision }
            : { messages: snapshot.activeSession.messages.slice(-recentCount()) }) } } : post ? { ok: true, frame: snapshot } : snapshot);
        if (recent && recentCase && recentCase !== 'late-recent') return reply();
        if (hold) { pending.add(reply); res.on('close', () => pending.delete(reply)); return; }
        return reply();
      }
      if (url.pathname === '/api/reply' || url.pathname === '/api/compose') sends++;
      if (url.pathname.startsWith('/api/')) return json({ ok: true, models: [], steps: [], order: [], commands: [], clients: [] });
      const asset = shell.resources.get(url.pathname === '/' ? '/index.html' : url.pathname);
      if (!asset) { res.statusCode = 404; return res.end(); }
      res.setHeader('content-type', asset.type); res.end(asset.bytes);
    } catch (error) { errors.push(error.stack); if (!res.headersSent) res.writeHead(500); res.end(); }
  });
  server.on('connection', socket => { sockets.add(socket); socket.on('close', () => sockets.delete(socket)); });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  try {
    for (const [engine, type, device] of [['chromium', chromium, 'Pixel 5'], ['webkit', webkit, 'iPhone 13']]) {
      if (arg('engine') && arg('engine') !== engine) continue;
      const browser = await type.launch({ headless: true, ...(type === chromium ? { executablePath: process.env.CHROME_PATH || 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe' } : {}) });
      try {
        for (const scenario of ['sse-before-http', 'cached-reentry', 'same-count-content', 'newer-trim', 'recent-first', 'late-recent', 'recent-long',
          'cache-current', 'cache-edit', 'cache-late', 'idle-first', 'idle-late', 'idle-refresh-race']) {
          if (arg('case') && !arg('case').split(',').includes(scenario)) continue;
          rows = seed(); hold = false; stale = null; reads = 0; pages = 0;
          if (scenario === 'recent-long') rows = Array.from({length: 320}, (_, i) => ({
            id: 'history-' + i, ts: 1000 + i, role: i % 2 ? 'assistant' : 'user', body: '第' + i + '条 ' + '历史正文'.repeat(40),
          }));
          recentCase = scenario.includes('recent') ? scenario : '';
          compact = scenario.startsWith('idle-');
          validateCache = compact || scenario.startsWith('cache-'); historyTransfers = [];
          const context = await browser.newContext({ ...devices[device], serviceWorkers: 'block' });
          await context.addInitScript(() => localStorage.setItem('linger.partition.' + JSON.stringify([location.origin, 'fixture-user', 'history-cache-fixture']) + '.linger.mobile.clientEngine.v1', 'chatgpt'));
          const page = await context.newPage(); page.setDefaultTimeout(6000);
          page.on('pageerror', error => errors.push(error.message));
          const inspect = () => page.locator('#messages').evaluate(box => Array.from(box.querySelectorAll(':scope > .msg')).map(node => ({ id: node.dataset.msgId, body: node.querySelector('.bubble')?.textContent.trim() })));
          const waitForRows = () => page.waitForFunction(expected => {
            const actual = Array.from(document.querySelectorAll('#messages > .msg')).map(node => node.dataset.msgId);
            return JSON.stringify(actual) === JSON.stringify(expected);
          }, rows.map(row => row.id));
          const open = () => page.locator('.session-item[data-session-id="' + sid + '"]').evaluate(node => node.click());
          try {
            await page.goto('http://127.0.0.1:' + server.address().port + '/#k=fixture', { waitUntil: 'domcontentloaded' });
            if (compact) {
              await page.locator('.session-item[data-session-id="' + sid + '"]').waitFor();
              hold = true;
              const opened = page.waitForRequest(req => req.url().includes('/api/view') && req.postDataJSON()?.includeFrame);
              await open();
              assert.equal((await opened).postDataJSON().historyFirst, true);
              await page.locator('#chat-loading-preview:visible').getByText('已在列表里的摘要').waitFor();
              assert.equal(await page.locator('.chat-load-skel').isVisible(), false);
              assert.deepEqual(await inspect(), [], 'A list excerpt is never a confirmed message');
              if (scenario === 'idle-late') {
                rows[1].body = '新到的完整正文';
                emit(frame(true)); await waitForRows(); emit(frame());
              }
              const followup = page.waitForRequest(req => new URL(req.url()).searchParams.get('view') === sid);
              const deadline = Date.now() + 4000;
              while (!pending.size && Date.now() < deadline) await pause(10);
              assert.equal(pending.size, 1);
              const first = [...pending][0]; pending.delete(first); first();
              const known = new URL((await followup).url()).searchParams.get('knownHistoryRevision');
              assert.equal(known, revisionOf(rows));
              await waitForRows();
              assert.deepEqual(await inspect(), rows.map(({ id, body }) => ({ id, body })));
              assert.equal(await page.locator('#chat-loading').isHidden(), true, 'All messages are readable before execution and state');
              if (scenario === 'idle-refresh-race') {
                rows[1].body = '详情校验期间的更新';
                emit(frame(true)); await page.locator('#messages').getByText(rows[1].body).waitFor();
                emit(frame()); await waitForRows();
              }
              const finished = page.waitForResponse(res => new URL(res.url()).searchParams.get('view') === sid);
              release(); await (await finished).finished();
              assert.deepEqual(await inspect(), rows.map(({ id, body }) => ({ id, body })));
              assert.deepEqual(historyTransfers, [rows.length, 0]);
              assert.equal(pages, 1);
              results.push({engine, scenario, historyTransfers}); continue;
            }
            if (validateCache) {
              await page.locator('.session-item[data-session-id="' + sid + '"]').waitFor();
              await open(); await waitForRows();
              await page.locator('#back-btn').evaluate(node => node.click());
              await page.locator('#list-screen:not([hidden])').waitFor();
              if (scenario === 'cache-edit') rows[1].body = 'modified while reading another chat';
              hold = true;
              const response = page.waitForResponse(res => res.url().includes('/api/view') && res.request().postDataJSON()?.includeFrame);
              await open(); await waitForRows();
              assert.equal(await page.locator('#chat-loading').isHidden(), true, 'Cached messages are readable during revalidation');
              assert.equal(await page.locator('#messages').getAttribute('aria-busy'), 'false');
              const limit = Date.now() + 4000;
              while (!pending.size && Date.now() < limit) await pause(10);
              assert.equal(pending.size, 1);
              if (scenario === 'cache-late') {
                rows[1].body = 'newer live message';
                emit(frame(true));
                await page.locator('#messages [data-msg-id="answer-0"]').getByText(rows[1].body).waitFor();
                emit(frame());
              }
              release(); await (await response).finished(); await pause(100);
              assert.deepEqual(await inspect(), rows.map(({ id, body }) => ({ id, body })));
              assert.deepEqual(historyTransfers, [6, scenario === 'cache-edit' ? 6 : 0]);
              results.push({engine, scenario, historyTransfers}); continue;
            }
            await page.locator('.session-item[data-session-id="' + sid + '"]').waitFor();
            if (recentCase) {
              hold = true;
              await open();
              const deadline = Date.now() + 5000;
              while (!pending.size && Date.now() < deadline) await pause(10);
              assert.equal(pages, 1, 'Cold opening requests a recent page');
              assert.ok(pending.size, 'A history response is held in flight');
              if (recentCase !== 'late-recent') {
                await page.waitForFunction(count => document.querySelectorAll('#messages > .msg').length === count, recentCount());
                assert.deepEqual((await inspect()).map(row => row.id), rows.slice(-recentCount()).map(row => row.id));
                assert.equal(await page.locator('#messages').getAttribute('aria-busy'), 'true');
              } else {
                emit(frame(true)); await waitForRows(); emit(frame()); await waitForRows();
                const received = page.waitForResponse(response => response.url().includes('/api/view'));
                const first = [...pending][0]; pending.delete(first); first();
                await (await received).finished(); await pause(100);
                assert.deepEqual((await inspect()).map(row => row.id), rows.map(row => row.id),
                  'A late preview cannot shrink the complete SSE history while the GET is held');
              }
              release(); await waitForRows(); await pause(100);
              assert.deepEqual(await inspect(), rows.map(({id, body}) => ({id, body})));
              await page.locator('#back-btn').evaluate(node => node.click());
              await page.locator('#list-screen:not([hidden])').waitFor();
              const refresh = page.waitForResponse(response => response.url().includes('/api/view') && response.request().postDataJSON()?.includeFrame);
              await open(); await (await refresh).finished(); await waitForRows();
              assert.equal(pages, 1, 'A cached opening does not request another preview');
              results.push({engine,scenario,pages,reads}); continue;
            }
            if (scenario === 'cached-reentry' || scenario === 'newer-trim') {
              await open(); await waitForRows();
              if (scenario === 'newer-trim') {
                rows = rows.slice(-2); emit(frame(true)); await waitForRows(); emit(frame());
                await pause(100); assert.deepEqual(await inspect(), rows.map(({ id, body }) => ({ id, body })));
                results.push({ engine, scenario, count: rows.length, reads }); continue;
              }
              await page.locator('#back-btn').evaluate(node => node.click());
              await page.locator('#list-screen:not([hidden])').waitFor();
            }
            stale = frame(true);
            if (scenario === 'same-count-content') {
              stale.activeSession.messages[1].body = '旧快照中的不完整正文';
            } else {
              // A snapshot taken before history backfill carries only its tail.
              stale.activeSession.messages = [structuredClone(rows.at(-1))];
              stale.sessions[0].messageCount = 1;
            }
            hold = true; const previousReads = reads;
            await open();
            const deadline = Date.now() + 5000; while (!pending.size && Date.now() < deadline) await pause(10);
            assert.ok(pending.size, 'The opening HTTP snapshot is delayed');
            emit(frame(true)); await waitForRows();
            // The routine status probe sends a newer list frame without bodies.
            emit(frame()); await pause(100); await waitForRows();
            // Deliver the old opening response, keeping gap reads delayed so a
            // transient erasure cannot be hidden by a subsequent fast response.
            const received = page.waitForResponse(response => response.url().includes('/api/view') && response.request().method() === 'POST');
            const first = [...pending][0]; pending.delete(first); first();
            await (await received).finished();
            await pause(150);
            const actual = await inspect();
            const result = { engine, scenario, expectedCount: rows.length, actualCount: actual.length, reads,
              initialReads: previousReads, ids: actual.map(row => row.id) };
            await page.screenshot({ path: path.join(output, engine + '-' + scenario + '.png') });
            assert.deepEqual(actual, rows.map(({ id, body }) => ({ id, body })), 'A late opening snapshot must not erase the newer complete transcript or revert its body');
            stale = null; release(); emit(frame()); await waitForRows();
            assert.ok(await page.locator('#chat-load-error').isHidden());
            results.push(result);
          } catch (error) {
            failures.push({ engine, scenario, reads, actual: await inspect().catch(() => null), error: error.message });
            await page.screenshot({ path: path.join(output, engine + '-' + scenario + '-failure.png') }).catch(() => {});
          } finally { await context.close(); release(); }
        }
      } finally { await browser.close(); }
    }
    const report = { ok: failures.length === 0 && !errors.length && !sends,
      appHash: crypto.createHash('sha256').update(shell.resources.get('/app.js').bytes).digest('hex'), results, failures, errors, sends };
    fs.writeFileSync(path.join(output, 'result.json'), JSON.stringify(report, null, 2));
    console.log(JSON.stringify(report));
    assert.equal(report.ok, true);
  } finally { release(); for (const stream of streams) stream.destroy(); for (const socket of sockets) socket.destroy(); await new Promise(resolve => server.close(resolve)); }
})().catch(error => { console.error(error.message); process.exitCode = 1; });
