'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const path = require('node:path');
const source = fs.readFileSync(process.env.LINGER_MOBILE_APP || path.join(__dirname, '../src-tauri/src/mobile/web/app.js'), 'utf8');
const start = source.indexOf('  async function replyRequest(');
const end = source.indexOf('  function replyLabel(', start);
assert.ok(start > 0 && end > start);

const lifecycleChanges = new Set(['archived-after-submit', 'restored-after-submit']);
const missingBeforeAck = new Set(['lost-submit', 'late-receipt', 'legacy-missing', 'missing-after-retry', 'retry-rate-limited', 'account-switched', 'wrong-receipt', ...lifecycleChanges]);
const retrySubmission = new Set(['lost-submit', 'missing-after-retry', 'retry-rate-limited']);

async function scenario(mode, sessionId = 'chatgpt-slow') {
  let now = 0, posts = 0, polls = 0, requestId;
  let retries = 0;
  const context = { stopped: false, frozen: false, replyRecord: async () => ({
    recoverUntil: 120000, ...(lifecycleChanges.has(mode) ? { expectedLifecycleRevision: 1 } : {}),
  }),
    claimReplyRetry: async () => retries < 2 && ++retries };
  const body = { sessionId, requestId: 'durable-fixture-id', text: 'slow image send', images: [{ name: 'original.png', data: 'png', mimeType: 'image/png' }], queue: false };
  if (lifecycleChanges.has(mode)) body.expectedLifecycleRevision = 1;
  const frame = { sessions: [] };
  const send = vm.runInNewContext(source.slice(start, end) + '\nsendReplyRequest', {
    context, frame, document: { hidden: false }, activeReplyTasks: new Map(),
    chatgptLifecycleUi: { blocked: row => row?.chatgptLifecycle?.state === 'archived' },
    Date: { now: () => now }, Math, AbortController,
    setTimeout: (fn, ms) => {
      if (!String(fn).includes('controller.abort')) { now += ms; Promise.resolve().then(fn); }
      return 1;
    }, clearTimeout: () => {},
    api: async (route, payload) => {
      const url = new URL(route, 'https://fixture');
      if (url.pathname === '/api/reply') {
        posts++;
        requestId = payload.requestId;
        assert.deepEqual(JSON.parse(JSON.stringify(payload)), body, 'Each upload carries the original ID and complete content');
        assert.equal(url.searchParams.get('retryOriginal'), posts === 1 ? null : '1');
        if ((missingBeforeAck.has(mode) && posts === 1) || mode === 'missing-after-retry') {
          throw Object.assign(Error('desktop did not answer'), { serverResponse: true, status: 504 });
        }
        if (mode === 'retry-rate-limited') throw Object.assign(Error('retry rate limited'), { serverResponse: true, status: 429 });
        if (mode === 'lost-ack') throw Object.assign(Error('desktop did not answer'), { serverResponse: true, status: 504 });
        if (mode === 'rejected') throw Object.assign(Error('native refused'), { serverResponse: true, status: 500, deliveryRejected:true });
        if (mode === 'post-gateway') throw Object.assign(Error('gateway response lost'), { serverResponse:true,status:502 });
        if (mode === 'post-auth') throw Error('auth 401');
        if (mode === 'post-rate-limited') throw Object.assign(Error('send rate limited'), { serverResponse: true, status: 429 });
        return { ok: true, pending: true };
      }
      polls++;
      if (lifecycleChanges.has(mode)) {
        frame.sessions = [{ id:sessionId, chatgptLifecycle:{ state:mode === 'archived-after-submit' ? 'archived' : 'active', revision:2 } }];
      }
      assert.equal(url.searchParams.get('requestId'), requestId);
      assert.equal(url.searchParams.get('sessionId'), sessionId);
      if (mode === 'missing-after-ack' || mode === 'missing-after-retry' || missingBeforeAck.has(mode) && posts === 1 && (mode !== 'late-receipt' || polls === 1)) {
        if (mode === 'account-switched' && polls === 2) context.frozen = true;
        throw Object.assign(Error('missing'), {
          serverResponse: true, status: 404, deliveryUnknown: true, retryOriginal: mode !== 'legacy-missing',
          requestId: mode === 'wrong-receipt' ? 'another-delivery' : requestId,
        });
      }
      if (mode === 'late-receipt' || (mode === 'lost-submit' || mode === 'retry-rate-limited') && posts === 2) {
        return { ok: true, accepted: true };
      }
      if (mode === 'poll-rejected') throw Object.assign(Error('original desktop error'), { serverResponse: true, status: 500, deliveryRejected:true });
      if (mode === 'poll-gateway') throw Object.assign(Error('gateway failed to read receipt'), {serverResponse:true,status:500});
      if (mode === 'poll-gateway-once' && polls === 1) throw Object.assign(Error('temporary gateway failure'), {serverResponse:true,status:502});
      if (mode === 'poll-auth') throw Error('auth 401');
      if (mode === 'malformed') return {};
      if (mode === 'poll-rate-limited-timeout' || mode === 'poll-rate-limited' && polls === 1) throw Object.assign(Error('receipt rate limited'), { serverResponse: true, status: 429, retryAfterMs: 60000 });
      if (mode === 'retired') return { ok: false, deliveryCancelled: true, error: 'removed by user' };
      if (mode === 'missing') throw Object.assign(Error('missing'), { serverResponse: true, status: 404, deliveryUnknown: true });
      if (mode === 'lost-poll' && polls === 2) throw Error('connection reset');
      if (mode === 'timeout' || now < 36000) return { ok: true, pending: true };
      return { ok: true, queued: mode === 'queued', position: 1 };
    },
  });
  if (lifecycleChanges.has(mode) || ['missing', 'timeout', 'poll-rate-limited-timeout','poll-gateway','poll-auth','malformed','missing-after-ack','legacy-missing','missing-after-retry','account-switched','wrong-receipt'].includes(mode)) await assert.rejects(send(body), error => error.deliveryUnknown === true);
  else if (mode === 'rejected') await assert.rejects(send(body), /native refused/);
  else if (mode === 'post-rate-limited') { assert.equal((await send(body)).ok, true); assert.ok(polls > 0); }
  else if (mode === 'post-auth') {await assert.rejects(send(body),/auth 401/);assert.equal(polls,0);}
  else if (mode === 'poll-rejected') await assert.rejects(send(body), /original desktop error/);
  else if (mode === 'retired') {
    const result = await send(body);
    assert.equal(result.ok, false);
    assert.equal(result.deliveryCancelled, true);
  }
  else if (['lost-submit', 'late-receipt', 'retry-rate-limited'].includes(mode)) {
    assert.equal((await send(body)).accepted, true);
  }
  else {
    const result = await send(body);
    assert.equal(result.ok, true);
    assert.equal(result.queued, mode === 'queued');
    assert.ok(now > 30000, 'Continue waiting beyond the old relay deadline');
  }
  assert.equal(posts, mode === 'missing-after-retry' ? 3 : retrySubmission.has(mode) ? 2 : 1, 'Only matching missing receipts permit up to two more uploads');
  if (['missing-after-ack','missing-after-retry','timeout','poll-rate-limited-timeout'].includes(mode)) assert.equal(now, 120000);
  assert.equal(requestId, body.requestId, 'Preserve the persisted identity');
  return { mode, sessionId, elapsedMs: now, posts, polls };
}
(async () => {
  const results = [];
  for (const mode of ['slow', 'lost-ack', 'lost-poll', 'queued', 'missing', 'timeout', 'rejected', 'post-rate-limited', 'poll-rate-limited', 'poll-rate-limited-timeout','post-gateway','post-auth','poll-gateway','poll-gateway-once','poll-auth','malformed']) results.push(await scenario(mode));
  for (const mode of ['lost-submit', 'late-receipt', 'missing-after-ack', 'legacy-missing', 'missing-after-retry', 'retry-rate-limited', 'account-switched', 'wrong-receipt', ...lifecycleChanges]) results.push(await scenario(mode));
  for (const sessionId of ['mcp-18096-1', 'cursor-fixture', 'chatgpt-slow']) {
    for (const mode of ['slow', 'poll-rejected', 'retired']) results.push(await scenario(mode, sessionId));
  }
  console.log(JSON.stringify({ ok: true, results }));
})().catch(error => { console.error(error); process.exitCode = 1; });
