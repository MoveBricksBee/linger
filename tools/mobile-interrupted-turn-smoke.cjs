// The real phone page with an isolated transcript and mirror transport.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { pathToFileURL } = require('node:url');
const runtime = require('./decision-test-runtime.cjs');
const fixture = fs.readFileSync(path.join(__dirname, 'mobile-chat-scroll-smoke.cjs'), 'utf8');
const host = new Function('require', '__dirname', fixture.slice(0, fixture.indexOf('(async()=>')) + `
  return { server, streams, errors, sid, message, emitState, emitMirror,
    configure(map, history) { files = map; messages = history; runtime = 'idle'; },
    setRuntime(value) { runtime = value; } };
`)(require, __dirname);
const engine = process.argv.includes('--webkit') ? 'webkit' : 'chromium';
const playwright = require(process.env.LINGER_PLAYWRIGHT_MODULE || 'D:/Python/Lib/site-packages/playwright/driver/package');
const wait = ms => new Promise(resolve => setTimeout(resolve, ms));
let browser;

(async () => {
  const files = (await import(pathToFileURL(path.resolve(__dirname, '../relay/phone-shell.mjs')).href)).phoneSourceFiles();
  const history = [host.message('prior-user', 'user', '先核查任务'), host.message('prior-answer', 'assistant', '新版已构建。'),
    host.message('cutover', 'user', '切换新版，恢复原任务并核对推送')];
  host.configure(files, history);
  const rows = Array.from({ length: 83 }, (_, i) => ({
    bubbleId: 'check-' + i, kind: 'tool', status: 'completed', label: '命令 ' + i,
    facet: { sourceUserId: 'cutover', type: 'term', command: 'echo ' + i, exitCode: 0 },
  }));
  host.emitMirror(rows);
  await new Promise(resolve => host.server.listen(0, '127.0.0.1', resolve));
  browser = await playwright[engine].launch({ headless: true,
    ...(engine === 'chromium' ? { executablePath: runtime.browserPath() } : {}) });
  const page = await browser.newPage({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true });
  page.setDefaultTimeout(12000);
  page.on('pageerror', err => host.errors.push(err.message));
  await page.addInitScript(() => {
    const prefix = 'linger.partition.' + JSON.stringify([location.origin, 'fixture-user', 'chat-scroll-fixture']) + '.';
    localStorage.setItem(prefix + 'linger.mobile.clientEngine.v1', 'chatgpt');
    localStorage.setItem(prefix + 'linger.mobile.statusFilter.v1', 'all');
  });
  await page.goto('http://127.0.0.1:' + host.server.address().port + '/#k=fixture');
  const enter = () => page.locator('.session-item[data-session-id="' + host.sid + '"]').click();
  await enter();
  const head = page.locator('#turn-live .turn-live-head');
  await head.click();
  const body = page.locator('#turn-live .turn-live-steps');
  await body.locator('[data-step-id="check-82"]').waitFor({ state: 'attached' });
  await wait(450);
  const start = await body.evaluate(el => {
    const panel = el.closest('#turn-live');
    window.panelRemovals = 0;
    new MutationObserver(records => {
      for (const record of records) if ([...record.removedNodes].includes(panel)) window.panelRemovals++;
    }).observe(panel.parentNode, { childList: true });
    el.scrollTop = (el.scrollHeight - el.clientHeight) / 2;
    return el.scrollTop;
  });
  assert.ok(start > 100, 'The reader is partway through a long execution record');
  for (let i = 0; i < 3; i++) { host.emitState(); host.emitMirror(rows); await wait(180); }
  const reading = await body.evaluate((el, start) => ({
    drift: Math.abs(el.scrollTop - start), removals: window.panelRemovals,
    rows: el.querySelectorAll('.turn-step').length,
  }), start);
  assert.ok(reading.drift <= 1 && !reading.removals && reading.rows === 83, JSON.stringify(reading));

  history.push({ ...host.message('cutover-notice', 'system', '本轮执行已中断，未收到最终回复。'),
    chatgptNativeOutcome: 'interrupted', chatgptNativeUserMessageId: 'cutover' });
  host.emitState();
  rows[82].status = 'loading';
  host.emitMirror(rows);
  const interrupted = page.locator('#messages #turn-live.settled .turn-live-status');
  await page.waitForFunction(() => document.querySelector('#messages #turn-live.settled .turn-live-status')?.textContent === '已中断');
  assert.equal(await interrupted.isVisible(), true);
  const notice = page.locator('#messages > [data-msg-id="cutover-notice"][role="note"]');
  assert.equal(await notice.count(), 1);
  assert.match(await notice.textContent(), /未收到最终回复/);
  await page.locator('#back-btn').click();
  await enter();
  await interrupted.waitFor();
  assert.equal(await interrupted.textContent(), '已中断');
  assert.match(await page.locator('#messages > [data-msg-id="prior-answer"]').textContent(), /新版已构建/);
  history.push(host.message('next', 'user', '核对切换结果'));
  host.setRuntime('replying'); host.emitState();
  await page.waitForFunction(() => document.querySelector('.turn-history[data-turn-user-key="cutover"] .turn-live-status')?.textContent === '已中断'
    && document.querySelector('#turn-dock #turn-live')?.getAttribute('aria-busy') === 'true');
  assert.deepEqual(host.errors, []);
  console.log(JSON.stringify({ engine, ...reading, interruption: true, reentry: true, nextTurn: true }));
})().catch(error => { console.error(error); process.exitCode = 1; }).finally(async () => {
  await browser?.close();
  for (const stream of host.streams) stream.end();
  host.server.closeAllConnections();
  await new Promise(resolve => host.server.close(resolve));
});
