// Isolated phone history/list/mirror races. Never connects to a live conversation.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path'), http = require('node:http'), crypto = require('node:crypto');
const { pathToFileURL } = require('node:url');
const cp = require('node:child_process'), spawn = cp.spawn;
cp.spawn = (command, args, options) => spawn(command, args, { ...options, windowsHide: true });
require('node:module').syncBuiltinESMExports();
const { chromium, webkit, devices } = require(process.env.LINGER_PLAYWRIGHT_MODULE ||
  'D:/Python/Lib/site-packages/playwright/driver/package');
const output = path.resolve(process.env.LINGER_TEST_OUTPUT || path.join(__dirname, '../output/mobile-transcript-race-20261116'));
const selectedEngine = process.argv.find(arg => arg.startsWith('--engine='))?.slice(9);
const selectedCase = process.argv.find(arg => arg.startsWith('--case='))?.slice(7);
const sid = 'chatgpt-transcript-race', other = 'chatgpt-transcript-other';
const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
const seed = () => Array.from({ length: 3 }, (_, i) => [
  { id: 'user-' + i, role: 'user', body: '历史提问 ' + i, ts: 100 + i * 2 },
  { id: 'answer-' + i, role: 'assistant', body: '完整回答 ' + i, ts: 101 + i * 2 },
]).flat();
const userMarker = { bubbleId: 'mirror-user', kind: 'user', detail: '历史提问 2', revision: '1', sequence: 0 };
const tool = { bubbleId: 'mirror-tool', kind: 'tool', status: 'completed', label: '检查文件', detail: '检查完成', revision: '1', sequence: 1 };
const imagePreview = { id: 'image-question', role: 'user', body: '[图片]\n\n检查这张图', ts: 100, imagePreviewCount: 1 };
const imageQuestion = { id: imagePreview.id, role: 'user', ts: imagePreview.ts,
  body: '![shot](data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aVhoAAAAASUVORK5CYII=)\n\n检查这张图' };
const requirement = '请检查分支切换后的验证结果';
const stepName = '代码编写';
const instruction = '检查分支';
const dispatchId = 'dispatch-123-1';
const workflowQuestion = { id: 'workflow-user', role: 'user', ts: 101, body: stepName + '\n' + instruction, workflowDispatchId: dispatchId };
const workflowAnswer = { id: 'workflow-answer', role: 'assistant', ts: 102, body: '分支验证已通过。' };
const workflowMarker = { ...userMarker, detail: 'Linger workflow step: ' + stepName + '\nDispatch: ' + dispatchId
  + '\nTask:\n' + instruction + '\n\nInput data (quoted JSON):\n' + JSON.stringify({ requirement })
  + '\n\nThis is an automated non-interactive workflow job.' };
const nativeAnswer = { bubbleId: 'workflow-reply', kind: 'text', label: '回复', revision: '1', sequence: 2, status: 'completed',
  detail: workflowAnswer.body + '\n```linger-workflow-result\n' + JSON.stringify({
    version: 1, dispatchId, status: 'completed', summary: workflowAnswer.body, review: null }) + '\n```' };
const longWorkflowResult = nativeAnswer.detail.replace('"review":null', '"review":{"findings":[{"description":"' +
  'x'.repeat(48_000) + '"}]}');
const truncatedWorkflowBody = longWorkflowResult.slice(0, 48_000);
const ordinaryQuestion = { id: 'other-question', role: 'user', ts: 199, body: 'Dispatch: 这个词是什么意思？' };
const ordinaryAnswer = { id: 'other-answer', role: 'assistant', ts: 200, body: '另一个会话' };

(async () => {
  fs.mkdirSync(output, { recursive: true });
  const { loadPhoneShell } = await import(pathToFileURL(path.resolve(__dirname, '../relay/phone-shell.mjs')));
  const shell = loadPhoneShell(process.env.LINGER_PHONE_SHELL || path.resolve(__dirname, '../src-tauri/src/mobile/web'));
  if (process.env.LINGER_MOBILE_APP) shell.resources.get('/app.js').bytes = fs.readFileSync(process.env.LINGER_MOBILE_APP);
  const streams = new Set(), sockets = new Set(), pending = new Set(), errors = [], results = [], failures = [], calls = [];
  let rows, revision = Date.now(), held = true, reads = 0, sends = 0, mirrorRows, runtime, staleSnapshot, firstImage, workflow;
  let partialWorkflow, workflowTail;
  const meta = id => ({ id, platform: 'chatgpt', title: id === other ? '切换目标' : workflow ? requirement : '历史与执行过程竞争',
    messageCount: id === sid ? rows.length : workflow ? 2 : 1, lastMessage: id === sid ? (firstImage ? imagePreview : workflowTail || rows.at(-1)) : undefined });
  const frame = id => ({ sessions: [meta(sid), meta(other)], viewSessionId: id || null,
    activeSession: id ? { ...meta(id), messages: id === sid ? structuredClone(rows) : workflow ? [ordinaryQuestion, ordinaryAnswer] : [ordinaryAnswer] } : null,
    ts: ++revision, bridgeConnected: true, chatgptPortUp: true, composerLive: {}, outbox: [], outboxCounts: {},
    busyAuto: { sessions: {}, pending: [] }, waitSnapshot: { sessionRuntimeStatuses: { [sid]: { status: runtime, since: 1 }, [other]: { status: 'waitingUser', since: 1 } }, sessionFronts: {} } });
  const snapshot = () => ({ composerId: sid, steps: mirrorRows, order: mirrorRows.map(row => row.bubbleId), totalSteps: mirrorRows.length });
  const emit = data => { for (const stream of streams) stream.write('event: state\ndata: ' + JSON.stringify(data) + '\n\n'); };
  const release = () => { held = false; for (const row of [...pending]) row.finish(); };
  const server = http.createServer(async (req, res) => {
    try {
      const url = new URL(req.url, 'http://fixture');
      let raw = ''; for await (const chunk of req) raw += chunk;
      const body = raw ? JSON.parse(raw) : {};
      if (url.pathname.startsWith('/api/')) calls.push({ path: url.pathname, body });
      const json = value => { if (!res.destroyed) { res.setHeader('content-type', 'application/json'); res.end(JSON.stringify(value)); } };
      if (url.pathname === '/api/connection') return json({ ok: true, workspaceId: 'race-fixture', userId: 'fixture-user', generation: 1, capabilities: ['workspace-guard-v1'] });
      if (url.pathname === '/api/events') {
        res.writeHead(200, { 'content-type': 'text/event-stream' }); streams.add(res); res.on('close', () => streams.delete(res));
        return res.write('event: state\ndata: ' + JSON.stringify(frame(null)) + '\n\n');
      }
      if (url.pathname === '/api/view' && !body.includeFrame) return json({ ok: true });
      if (url.pathname === '/api/view' || url.pathname === '/api/state') {
        const post = url.pathname === '/api/view', id = post ? body.sessionId : url.searchParams.get('view');
        if (!id) return json(frame(null));
        reads++; const next = staleSnapshot && id === sid && reads <= 5 ? structuredClone(staleSnapshot) : frame(id);
        const sendFrame = frame => json(post ? { ok: true, frame } : frame);
        if (held && id === sid) {
          const row = { res, finish() { pending.delete(row); sendFrame(partialWorkflow ? frame(id) : next); } }; pending.add(row);
          res.on('close', () => pending.delete(row)); return;
        }
        return sendFrame(next);
      }
      if (url.pathname === '/api/mirror/subscribe' || url.pathname === '/api/mirror/get') {
        return json(firstImage ? { ...snapshot(), steps: [], order: [], totalSteps: 0 } : snapshot());
      }
      if (url.pathname === '/api/mirror/archive') return json(body.kind === 'native'
        ? { steps: mirrorRows, cursor: mirrorRows.length, totalSteps: mirrorRows.length, reset: !body.since, sourceGeneration: 'race-generation' }
        : { body: { kind: 'none' } });
      if (url.pathname === '/api/reply' || url.pathname === '/api/compose') sends++;
      if (url.pathname.startsWith('/api/')) return json({ ok: true, models: [], steps: [], commands: [], clients: [] });
      const asset = shell.resources.get(url.pathname === '/' ? '/index.html' : url.pathname);
      if (!asset) { res.statusCode = 404; return res.end(); }
      res.setHeader('content-type', asset.type); res.end(asset.bytes);
    } catch (error) { errors.push(error.stack); if (!res.headersSent) res.writeHead(500); res.end(); }
  });
  server.on('connection', socket => { sockets.add(socket); socket.on('close', () => sockets.delete(socket)); });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  try {
    for (const [engine, type, device] of [['chromium', chromium, 'Pixel 5'], ['webkit', webkit, 'iPhone 13']]) {
      if (selectedEngine && selectedEngine !== engine) continue;
      const browser = await type.launch({ headless: true, ...(type === chromium ? { executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe' } : {}) });
      try {
        for (const scenario of ['first-image', 'mirror-first', 'markerless-first', 'tail-advances', 'stale-snapshots', 'gap-cancel', 'detail-first', 'switch-reenter', 'workflow-chat', 'workflow-cached-tail', 'workflow-partial-tail', 'workflow-truncated-tail']) {
          if (selectedCase && !selectedCase.split(',').includes(scenario)) continue;
          firstImage = scenario === 'first-image';
          rows = firstImage ? [imageQuestion] : seed();
          held = scenario !== 'detail-first'; reads = 0; runtime = firstImage ? 'replying' : 'waitingUser';
          mirrorRows = firstImage || scenario === 'markerless-first' ? [tool] : [userMarker, tool];
          const truncatedWorkflow = scenario === 'workflow-truncated-tail';
          partialWorkflow = scenario === 'workflow-partial-tail' || truncatedWorkflow;
          workflowTail = null;
          const cachedWorkflow = scenario === 'workflow-cached-tail' || partialWorkflow;
          workflow = scenario === 'workflow-chat' || cachedWorkflow;
          if (cachedWorkflow) {
            rows = [workflowQuestion, { ...workflowAnswer, body: truncatedWorkflow ? truncatedWorkflowBody : nativeAnswer.detail }];
            held = partialWorkflow;
            mirrorRows = [];
          } else if (workflow) {
            rows = [workflowQuestion]; mirrorRows = [workflowMarker, tool, nativeAnswer]; runtime = 'replying';
          }
          staleSnapshot = ['stale-snapshots', 'gap-cancel'].includes(scenario) ? frame(sid) : null;
          if (staleSnapshot) { staleSnapshot.activeSession.messages = [rows.at(-1)]; staleSnapshot.sessions[0].messageCount = 1; }
          const context = await browser.newContext({ ...devices[device], serviceWorkers: 'block' });
          await context.addInitScript(() => localStorage.setItem('linger.partition.' + JSON.stringify([location.origin, 'fixture-user', 'race-fixture']) + '.linger.mobile.clientEngine.v1', 'chatgpt'));
          const page = await context.newPage(); page.setDefaultTimeout(6000);
          page.on('pageerror', error => errors.push(error.message));
          const check = (condition, description) => { if (!condition) failures.push({ engine, scenario, description }); };
          try {
            await page.goto('http://127.0.0.1:' + server.address().port + '/#k=fixture', { waitUntil: 'domcontentloaded' });
            const tap = selector => page.locator(selector).evaluate(node => node.click());
            const sessionItem = page.locator('.session-item[data-session-id="' + sid + '"]');
            await sessionItem.waitFor();
            if (workflow) assert.ok((await sessionItem.innerText()).includes(requirement));
            await tap('.session-item[data-session-id="' + sid + '"]');
            if (cachedWorkflow) {
              const bubble = page.locator('#messages [data-msg-id="workflow-answer"] .bubble');
              const question = page.locator('#messages [data-msg-id="workflow-user"] .bubble');
              const oldBody = rows.at(-1).body;
              await page.waitForFunction(partial => document.getElementById('chat-loading').hidden === !partial &&
                document.querySelector('#messages [data-msg-id="workflow-answer"] .bubble')?.innerText.includes('"dispatchId"'), partialWorkflow);
              if (partialWorkflow) {
                assert.equal(await question.count(), 0, 'Only the old assistant tail has reached the phone');
                workflowTail = { ...workflowAnswer, workflowResultDispatchId: dispatchId };
              } else {
                await tap('#back-btn');
                await page.waitForFunction(() => !history.state?.view);
                held = true;
              }
              rows[1] = workflowAnswer;
              emit(frame(null));
              if (!partialWorkflow) await sessionItem.click();
              const deadline = Date.now() + 5000;
              while (!pending.size && Date.now() < deadline) await pause(10);
              assert.ok(pending.size, 'The fresh transcript request stays held while the compact tail is rendered');
              await page.waitForFunction(expected => document.querySelector('#messages [data-msg-id="workflow-answer"] .bubble')
                ?.innerText.trimEnd() === expected, workflowAnswer.body, { timeout: 8000 });
              assert.equal((await bubble.innerText()).trimEnd(), workflowAnswer.body);
              if (partialWorkflow) assert.equal(await question.count(), 0, 'The verified tail compacts the answer ahead of its user turn');
              const preserved = await page.evaluate(({ question, answer, oldBody, dispatchId }) => {
                const lastMessage = { ...answer, body: '简短预览' };
                const cachedBody = (messages, tail) => lingerMobileSessionWithLatest({ messages }, { lastMessage: tail }).messages.at(-1).body;
                const foreign = { ...lastMessage, workflowResultDispatchId: 'other-dispatch' };
                return [cachedBody([{ ...question, workflowDispatchId: 'other-dispatch' }, { ...answer, body: oldBody }], lastMessage),
                  cachedBody([{ ...answer, body: oldBody }], foreign),
                  cachedBody([{ ...answer, body: '仍在流式追加的较长实时回复' }], { ...lastMessage, workflowResultDispatchId: dispatchId })];
              }, { question: workflowQuestion, answer: workflowAnswer, oldBody, dispatchId });
              assert.deepEqual(preserved, [oldBody, oldBody, '仍在流式追加的较长实时回复'],
                'A foreign result and an ordinary streaming reply keep the longer cached body');
              release();
              if (partialWorkflow) {
                await question.waitFor();
                await page.waitForFunction(() => document.getElementById('chat-loading').hidden);
                assert.equal((await bubble.innerText()).trimEnd(), workflowAnswer.body);
              }
              results.push({ engine, scenario, reads, compactTailBeforeHistory: true, ordinaryLengthGuard: true,
                ...(partialWorkflow ? { assistantOnlyCache: true, fullHistoryRestored: true } : {}) });
              console.log(JSON.stringify(results.at(-1)));
              continue;
            }
            if (workflow) {
              const question = page.locator('#messages [data-msg-id="workflow-user"] .bubble');
              const answer = page.locator('#messages [data-msg-id="workflow-answer"] .bubble');
              const internal = /Input data \(quoted JSON\)|Dispatch:|Linger workflow step:|linger-workflow-result|"dispatchId"/;
              await question.waitFor();
              assert.equal(await question.innerText(), workflowQuestion.body);
              assert.equal(await page.locator('#chat-title').innerText(), requirement);
              // IDs and bodies both differ between the visible history and the native echo.
              // A visible tool here proves they were attached to the same question.
              await page.locator('#turn-dock [data-step-id="mirror-tool"]').waitFor();
              await page.waitForFunction(text => document.querySelector('#turn-dock')?.innerText.includes(text), workflowAnswer.body);
              assert.doesNotMatch(await page.locator('#chat-screen').innerText(), internal);
              release();
              await page.waitForFunction(() => document.getElementById('chat-loading').hidden);
              rows.push(workflowAnswer); runtime = 'waitingUser'; emit(frame(sid));
              // A chat entered from the replying filter can return to the waiting list on completion.
              await page.waitForFunction(() => !document.getElementById('list-screen').hidden ||
                document.querySelector('#messages [data-msg-id="workflow-answer"]'));
              if (await page.locator('#list-screen').isVisible()) await sessionItem.click();
              await answer.waitFor();
              assert.equal((await answer.innerText()).trimEnd(), workflowAnswer.body);
              assert.equal(await question.count(), 1);
              assert.doesNotMatch(await page.locator('#chat-screen').innerText(), internal);
              await page.screenshot({ path: path.join(output, engine + '-workflow-chat.png') });
              await tap('#back-btn'); await page.waitForFunction(() => !history.state?.view);
              await tap('.session-item[data-session-id="' + other + '"]');
              assert.equal(await page.locator('#messages [data-msg-id="other-question"] .bubble').innerText(), ordinaryQuestion.body);
              assert.equal((await page.locator('#messages [data-msg-id="other-answer"] .bubble').innerText()).trimEnd(), ordinaryAnswer.body);
              await tap('#back-btn'); await page.waitForFunction(() => !history.state?.view);
              await tap('.session-item[data-session-id="' + sid + '"]');
              assert.equal(await question.innerText(), workflowQuestion.body);
              assert.equal((await answer.innerText()).trimEnd(), workflowAnswer.body);
              assert.doesNotMatch(await page.locator('#chat-screen').innerText(), internal);
              results.push({ engine, scenario, reads, mirrorAnchored: true, historyRestored: true });
              console.log(JSON.stringify(results.at(-1)));
              continue;
            }
            if (firstImage) {
              const question = page.locator('#messages [data-msg-id="image-question"]');
              const activity = page.locator('#turn-dock #turn-live [data-step-id="mirror-tool"]');
              await question.locator('.message-image.is-preview').waitFor();
              await activity.waitFor();
              assert.ok(pending.size, 'Execution renders while the history request is held');
              assert.ok(await page.locator('#chat-loading').isVisible(), 'Execution does not settle the history loader');
              release();
              await page.waitForFunction(() => document.getElementById('chat-loading').hidden &&
                document.querySelector('#messages [data-msg-id="image-question"] img')?.naturalWidth > 0);
              assert.equal(await question.count(), 1);
              assert.ok(await activity.isVisible(), 'The loaded attachment keeps the execution anchored');
              results.push({ engine, scenario, reads, executionBeforeHistory: true, imageLoaded: true });
              console.log(JSON.stringify(results.at(-1)));
              continue;
            }
            await page.locator('#messages [data-msg-id="answer-2"]').waitFor();
            if (held) {
              await page.waitForFunction(() => document.querySelector('#turn-live:not([hidden])') || document.querySelector('#chat-loading:not([hidden])'));
              await pause(200);
              const preview = await page.evaluate(() => ({ loading: !document.getElementById('chat-loading').hidden,
                processInTranscript: !!document.querySelector('#messages > #turn-live:not([hidden])') }));
              check(preview.loading, 'A list tail never finishes transcript loading');
              check(!preview.processInTranscript, 'A process without its user anchor is not appended after the reply');
              if (scenario === 'tail-advances') rows.push({ id: 'answer-extra', role: 'assistant', body: '读取期间的新回复', ts: 107 });
              emit(frame(null)); await pause(100); release();
            }
            if (staleSnapshot) {
              const until = Date.now() + 3000; while (reads < 5 && Date.now() < until) await pause(10);
              check(reads === 5, 'Stale details receive one bounded burst of four gap reads');
              check(await page.locator('#chat-loading').isVisible(), 'The remaining history gap stays visibly loading after the initial request');
              if (scenario === 'gap-cancel') {
                await tap('#back-btn'); await page.waitForFunction(() => !history.state?.view);
                await tap('.session-item[data-session-id="' + other + '"]');
                await page.locator('#messages [data-msg-id="other-answer"]').waitFor();
                const before = reads; await pause(1800);
                check(reads === before, 'Leaving a session cancels its delayed history recovery');
                check(await page.locator('#messages > .msg').count() === 1, 'A delayed recovery cannot populate another session');
                await tap('#back-btn'); await page.waitForFunction(() => !history.state?.view);
                await tap('.session-item[data-session-id="' + sid + '"]');
              }
            }
            await page.waitForFunction(() => document.querySelectorAll('#messages > .msg').length >= 6 && document.getElementById('chat-loading').hidden);
            if (scenario === 'tail-advances') await page.locator('#messages [data-msg-id="answer-extra"]').waitFor();
            await pause(200); emit(frame(null)); await pause(100);
            const inspect = () => page.evaluate(() => {
              const box = document.getElementById('messages'), process = document.getElementById('turn-live');
              return { ids: Array.from(box.querySelectorAll(':scope > .msg')).map(row => row.dataset.msgId),
                processVisible: !process.hidden, processParent: process.parentElement.id,
                before: process.previousElementSibling?.dataset.msgId, after: process.nextElementSibling?.dataset.msgId };
            });
            await page.locator('#messages > #turn-live:not([hidden])').waitFor();
            let actual = await inspect();
            check(JSON.stringify(actual.ids) === JSON.stringify(rows.map(row => row.id)), 'Complete history survives list/detail ordering');
            check(actual.processVisible && actual.processParent === 'messages' && actual.before === 'user-2' && actual.after === 'answer-2',
              'The settled process is attached between its question and answer after hydration');
            if (scenario === 'switch-reenter') {
              await tap('#back-btn'); await page.waitForFunction(() => !history.state?.view);
              await tap('.session-item[data-session-id="' + other + '"]');
              await page.locator('#messages [data-msg-id="other-answer"]').waitFor();
              await tap('#back-btn'); await page.waitForFunction(() => !history.state?.view);
              await tap('.session-item[data-session-id="' + sid + '"]');
              await page.locator('#messages [data-msg-id="user-0"]').waitFor();
              await page.locator('#messages > #turn-live:not([hidden])').waitFor();
              actual = await inspect();
              check(JSON.stringify(actual.ids) === JSON.stringify(rows.map(row => row.id)), 'Reentry keeps this session history isolated');
            }
            const result = { engine, scenario, reads, ...actual }; results.push(result); console.log(JSON.stringify(result));
            await page.screenshot({ path: path.join(output, engine + '-' + scenario + '.png') });
            await page.locator('#messages [data-msg-id="user-2"]').evaluate(node => node.scrollIntoView({ block: 'start' }));
            await pause(80);
            await page.screenshot({ path: path.join(output, engine + '-' + scenario + '-history.png') });
          } catch (error) {
            const state = await page.evaluate(() => ({ ids: Array.from(document.querySelectorAll('#messages > .msg')).map(row => row.dataset.msgId),
              loading: !document.getElementById('chat-loading')?.hidden })).catch(() => null);
            failures.push({ engine, scenario, reads, state, error: error.stack });
            await page.screenshot({ path: path.join(output, engine + '-' + scenario + '-failure.png') }).catch(() => {});
          } finally { await context.close(); release(); }
        }
      } finally { await browser.close(); }
    }
    assert.equal(sends, 0); assert.deepEqual(errors, []);
    const report = { ok: failures.length === 0, hashes: { app: crypto.createHash('sha256').update(shell.resources.get('/app.js').bytes).digest('hex') }, results, failures, errors, sends, calls };
    fs.writeFileSync(path.join(output, 'result.json'), JSON.stringify(report, null, 2));
    assert.deepEqual(failures, []);
  } finally { release(); for (const stream of streams) stream.destroy(); for (const socket of sockets) socket.destroy(); await new Promise(resolve => server.close(resolve)); }
})().catch(error => { console.error(error.stack); process.exitCode = 1; });
