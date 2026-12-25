// Real phone assets, isolated HTTP/SSE host and a separate headless browser.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { pathToFileURL } = require('node:url');
const fixture = fs.readFileSync(path.join(__dirname, 'mobile-chat-scroll-smoke.cjs'), 'utf8');
const task = {
  goal: { id: 'review', mode: 'unattended', phase: 'verifying', requirement: '检查业务流程和手机布局',
    requirement_revision: 1, control_revision: 1, rounds_used: 4 },
  preparingAcceptance: true, revision: 1,
  runtime: { finalizeSent: true, message: '验收准备：原回合及写入已收束，正在验证检查器基线' },
  report: { requirementRevision: 1, sequence: 1, summary: '验收准备完成，基线复现 31 项失败断言' },
};
const host = new Function('require', '__dirname', 'task', fixture.slice(0, fixture.indexOf('(async()=>')) + `
  task.sessionId = sid;
  const originalState = state;
  state = (...args) => {
    const frame = originalState(...args);
    Object.assign(frame.sessions[0], { title: '功能实现评审清单', sessionAutonomyManaged: true,
      sessionAutonomyVisible: true, sessionAutonomyMode: task.goal.mode, sessionAutonomyRevision: task.revision });
    frame.waitSnapshot.sessionRuntimeStatuses[other].status = 'idle';
    return frame;
  };
  const [handler] = server.listeners('request');
  server.off('request', handler).on('request', (req, res) => {
    if (new URL(req.url, 'http://fixture').pathname !== '/api/session-autonomy') return handler(req, res);
    req.resume();
    res.setHeader('content-type', 'application/json');
    res.end(JSON.stringify({available:true, accountScope:'fixture-user', accountStatus:'identified', goals:[task]}));
  });
  return { server, streams, errors, sid, other, message, emitState, emitMirror, puppeteer, browserRuntime,
    configure(map, history) { files = map; messages = history; runtime = 'idle'; },
    setRuntime(value) { runtime = value; emitState(); } };
`)(require, __dirname, task);
let browser;
(async () => {
  const files = (await import(pathToFileURL(path.resolve(__dirname, '../relay/phone-shell.mjs')).href)).phoneSourceFiles();
  const history = [];
  for (let i = 1; i < 4; i++) history.push(host.message('q' + i, 'user', '检查第 ' + i + ' 项'), host.message('a' + i, 'assistant', '已检查。'));
  const managed = id => ({ ...host.message(id, 'user', '自动执行 · 准备验收\n' + task.goal.requirement), autonomyControl: true });
  history.push(managed('prepare'), host.message('report', 'assistant', '已完成验收准备，提交主机核对基线。\n\n通过 8 项，失败 31 项。'));
  host.configure(files, history);
  const step = (sourceUserId, status, bubbleId = sourceUserId) => ({
    bubbleId, kind: 'tool', status, label: '执行验收检查', facet: { sourceUserId, type: 'term', command: 'node --test check.cjs' },
  });
  const rows = Array.from({ length: 89 }, (_, i) => step('prepare', i === 80 ? 'error' : 'completed', 'check-' + i));
  host.emitMirror(rows);
  await new Promise(resolve => host.server.listen(0, '127.0.0.1', resolve));
  browser = await host.puppeteer.launch({ executablePath: host.browserRuntime.browserPath(), headless: true });
  const page = await browser.newPage();
  page.setDefaultTimeout(10000);
  page.on('pageerror', error => host.errors.push(error.message));
  await page.setViewport({ width: 428, height: 926, isMobile: true, hasTouch: true });
  await page.evaluateOnNewDocument(() => {
    const prefix = 'linger.partition.' + JSON.stringify([location.origin, 'fixture-user', 'chat-scroll-fixture']) + '.';
    localStorage.setItem(prefix + 'linger.mobile.clientEngine.v1', 'chatgpt');
    localStorage.setItem(prefix + 'linger.mobile.statusFilter.v1', 'all');
  });
  await page.goto('http://127.0.0.1:' + host.server.address().port + '/#k=fixture', { waitUntil: 'domcontentloaded' });
  const tap = async selector => { await page.waitForSelector(selector); await page.$eval(selector, node => node.click()); };
  const enter = id => tap('.session-item[data-session-id="' + id + '"]');
  const hint = () => page.$eval('#input', node => node.placeholder);
  await enter(host.sid);
  await page.waitForSelector('#messages [data-msg-id="report"]');
  await page.waitForSelector('#turn-live.settled .turn-live-status', { visible: true });
  await page.waitForSelector('.lsa-progress[data-tone="active"]:not([hidden])');
  const baseline = await page.evaluate(() => ({
    state: document.querySelector('.lsa-state').textContent, note: document.querySelector('.lsa-brief').textContent,
    status: document.querySelector('#turn-live .turn-live-status').textContent,
    outcome: document.querySelector('#turn-live').dataset.outcome, hint: document.querySelector('#input').placeholder,
  }));
  const out = path.resolve(__dirname, '../.linger-recon/mobile-autonomy-baseline');
  fs.mkdirSync(out, { recursive: true });
  await page.screenshot({ path: path.join(out, 'verifying.png') });
  console.log({ baseline });
  host.setRuntime('waitingUser');
  await page.waitForSelector('#wait-bar:not([hidden])');
  assert.match(await hint(), /回复 agent/);
  host.setRuntime('idle');
  await page.waitForSelector('#wait-bar[hidden]');
  const phase = (mode, phase) => {
    Object.assign(task.goal, { mode, phase });
    task.revision++;
    host.emitState();
  };
  phase('off', 'paused');
  await page.waitForFunction(() => document.querySelector('.lsa-state').textContent === '已暂停');
  assert.doesNotMatch(await hint(), /发送将暂停自动执行/);
  phase('unattended', 'verifying');
  await page.waitForSelector('.lsa-progress[data-tone="active"]:not([hidden])');
  assert.equal(await hint(), baseline.hint);
  await tap('#back-btn');
  await enter(host.other);
  await page.waitForSelector('#messages [data-msg-id="other-answer"]');
  assert.doesNotMatch(await hint(), /发送将暂停自动执行/);
  await tap('#back-btn');
  await enter(host.sid);
  await page.waitForSelector('#messages [data-msg-id="report"]');

  // A real interruption or confirmed stop must take precedence over a managed turn.
  history.push(managed('cut'), { ...host.message('notice', 'system', '本轮执行已中断，未收到最终回复。'),
    chatgptNativeOutcome: 'interrupted', chatgptNativeUserMessageId: 'cut' });
  rows.push(step('cut', 'error'));
  host.emitState();
  host.emitMirror(rows);
  await page.waitForFunction(() => document.querySelector('#turn-live .turn-live-status')?.textContent === '已中断');
  const previous = '.turn-history[data-turn-user-key="prepare"]';
  await page.waitForSelector(previous + '[data-outcome="warning"]');
  assert.equal(await page.$eval(previous + ' .turn-live-status', el => el.textContent), '本轮结束 · 有步骤失败');
  history.push(managed('stop'));
  rows.push(step('stop', 'loading'));
  host.setRuntime('replying');
  host.emitMirror(rows);
  await tap('#turn-dock #stop-btn:not([hidden])');
  await tap('#turn-dock #stop-btn.confirm');
  await page.waitForFunction(() => document.querySelector('#turn-live .turn-live-label')?.textContent === '已停止');
  assert.deepEqual(host.errors, []);
  assert.equal(baseline.state, '正在核对基线');
  assert.match(baseline.note, /自动继续/);
  assert.equal(baseline.status, '本轮结束');
  assert.equal(baseline.outcome, 'warning');
  assert.match(baseline.hint, /发送将暂停自动执行/);
  console.log('PASS: baseline progress, managed turn, pause, waiting, session switch, interruption and confirmed stop');
})().catch(error => { console.error(error); process.exitCode = 1; }).finally(async () => {
  await browser?.close();
  for (const stream of host.streams) stream.end();
  host.server.closeAllConnections();
  await new Promise(resolve => host.server.close(resolve));
});
