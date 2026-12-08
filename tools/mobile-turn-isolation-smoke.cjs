// Real phone assets; isolated HTTP/SSE, no desktop state or model calls.
'use strict';
const assert = require('node:assert/strict'), fs = require('node:fs'), path = require('node:path'), vm = require('node:vm');
const { pathToFileURL } = require('node:url');
const app = fs.readFileSync(path.join(__dirname, '../src-tauri/src/mobile/web/app.js'), 'utf8');
const unit = vm.createContext({ lingerMobileNormalizeBody: text => String(text || '').trim() });
vm.runInContext(app.slice(app.indexOf('function lingerMobileNameIsWait'), app.indexOf('/** 明确终态优先')), unit);
const split = unit.lingerMobileExecutionTurns;
const base = 1794870000000;
const message = (id, role, body, offset) => ({ id, role, body, ts: base + offset });
const messages = [message('q1', 'user', '检查项目结构', 0), message('a1', 'assistant', '项目结构已确认。', 5000),
  message('q2', 'user', '修复登录流程', 10000), message('a2', 'assistant', '登录流程已修复。', 15000),
  message('q3', 'user', '验证移动端布局', 20000), message('a3', 'assistant', '移动端检查完成。', 25000)];
const tool = (id, offset, source = 'shared-native-turn') => ({ bubbleId: 'codex-item-' + id, kind: 'tool', label: id,
  status: 'completed', createdAt: new Date(base + offset).toISOString(), detail: '本轮检查日志：' + id,
  facet: { type: 'chatgpt', sourceTurnId: source, activity: 'command', command: 'echo ' + id } });
const rows = [tool('inspect', 1000), tool('read', 2000), tool('auth', 11000), tool('layout', 21000), tool('responsive', 22000)];
const keys = turns => Array.from(turns, turn => Array.from(turn.steps, row => row.bubbleId));
assert.deepEqual(keys(split(rows, messages)), [['codex-item-inspect', 'codex-item-read'], ['codex-item-auth'], ['codex-item-layout', 'codex-item-responsive']], 'One native turn still splits into three Linger question rounds');
const owners = new Map();
split([{ bubbleId: 'old', kind: 'tool' }], messages.slice(0, 2), {}, owners);
assert.deepEqual(keys(split([{ bubbleId: 'old', kind: 'tool' }, { bubbleId: 'fresh', kind: 'tool' }], messages.slice(0, 4), {}, owners)), [['old'], ['fresh']], 'Undated feeds retain their already confirmed ownership');
assert.deepEqual(keys(split([tool('late-result', 2000)], messages, {}, new Map([['codex-item-late-result', 'q3']]))), [['codex-item-late-result'], [], []], 'A reliable original timestamp corrects a delayed echo and cannot join the current question');
const legacy = [{ bubbleId: 'u1', kind: 'user', detail: '检查项目结构' }, { bubbleId: 'first', kind: 'tool' },
  { bubbleId: 'u2', kind: 'user', detail: '修复登录流程' }, { bubbleId: 'second', kind: 'tool' }];
assert.deepEqual(keys(split(legacy, messages)), [['first'], ['second'], []], 'Explicit user markers take priority over undated fallback');
const identity='auto-id，requirementRevision=1，generation=2';
const managed={...message('managed','user','自动执行 · 准备验收\n检查',12000),autonomyControl:true,autonomyIdentity:identity};
const protocol='[Linger 主机托管初始化 protocol v1]\n需求：检查\n逻辑goalId='+identity+'。';
const managedSteps=[{bubbleId:'source',kind:'user',detail:protocol},{bubbleId:'baseline',kind:'tool'}];
assert.deepEqual(keys(split(managedSteps,[messages[0],managed])),[[],['baseline']],'Compacting the host prompt preserves execution ownership');
const boundary = [{ bubbleId: 'old', kind: 'tool', sequence: 1, facet: { sourceTurnId: 'old' } },
  { bubbleId: 'new', kind: 'tool', sequence: 4, facet: { sourceTurnId: 'new' } }];
assert.deepEqual(keys(split(boundary, messages, { turnId: 'new', turnStart: 3 })), [[], [], ['new']], 'Undated old archive rows are never combined with the latest round');
const repeated = [message('repeat-1', 'user', '检查', 0), message('repeat-2', 'user', '检查', 1000)];
const markerOwners = new Map(), markerSteps = new Map();
split([{ bubbleId: 'marker-1', kind: 'user', detail: '检查' }, { bubbleId: 'old-step', kind: 'tool' }], repeated.slice(0, 1), {}, markerSteps, markerOwners);
const early = [{ bubbleId: 'marker-2', kind: 'user', detail: '检查' }, { bubbleId: 'early-step', kind: 'tool' }];
assert.deepEqual(keys(split(early, repeated.slice(0, 1), {}, markerSteps, markerOwners)), [[]], 'An equal-text marker overtaking its user echo waits for a distinct question');
assert.deepEqual(keys(split(early, repeated, {}, markerSteps, markerOwners)), [[], ['early-step']], 'The delayed echo claims only its pending marker');
assert.deepEqual(keys(split([tool('dated-native', 1500)], repeated, {}, markerSteps, markerOwners)), [[], ['codex-item-dated-native']], 'A timestamped native archive retains the question boundary when live markers are cropped');
console.log('PASS: question timestamps, same native turn, explicit markers, undated frontiers and archive boundary');

const fixture = fs.readFileSync(path.join(__dirname, 'mobile-chat-scroll-smoke.cjs'), 'utf8');
const host = new Function('require', '__dirname', fixture.slice(0, fixture.indexOf('(async()=>')) + `
 const originalState=state;state=(...args)=>{const value=originalState(...args);value.waitSnapshot.sessionRuntimeStatuses[sid].since=Date.now()-85000;return value;};
 return {server,streams,errors,sid,other,emitState,emitMirror,releaseViews,releaseSends,releaseImages,
 configure(map){files=map;},setMessages(rows){messages=rows;},runtime(value){runtime=value;},get messages(){return messages;}};
`)(require, __dirname);
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const engine = process.argv.find(arg => arg.startsWith('--engine='))?.slice(9) || 'chromium';
const out = path.resolve(process.env.LINGER_MOBILE_TURN_ISOLATION_OUT || path.resolve(__dirname, '../output/mobile-turn-isolation-20261117'), engine);
const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
const results = []; let browser, page;
(async () => {
  fs.mkdirSync(out, { recursive: true });
  host.configure((await import(pathToFileURL(path.resolve(__dirname, '../relay/phone-shell.mjs')).href)).phoneSourceFiles());
  await new Promise(resolve => host.server.listen(0, '127.0.0.1', resolve));
  browser = engine === 'webkit'
    ? await require(process.env.LINGER_PLAYWRIGHT_MODULE || 'D:/Python/Lib/site-packages/playwright/driver/package').webkit.launch({ headless: true })
    : await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless: true });
  for (const width of process.argv.includes('--one') ? [390] : [320, 390, 430]) {
    host.runtime('waitingUser'); host.setMessages(structuredClone(messages)); host.emitMirror(rows);
    page = await browser.newPage(); page.setDefaultTimeout(12000); page.on('pageerror', error => host.errors.push(error.message));
    const pending = new Set();
    page.on('request', request => { const route = new URL(request.url()).pathname; if (route.startsWith('/api/') && route !== '/api/events') pending.add(request); });
    page.on('requestfinished', request => pending.delete(request)); page.on('requestfailed', request => pending.delete(request));
    const settleRequests = async () => {
      const deadline = Date.now() + 5000; let quietSince = 0;
      while (Date.now() < deadline) {
        if (pending.size) quietSince = 0; else if (!quietSince) quietSince = Date.now();
        if (quietSince && Date.now() - quietSince >= 120) return;
        await pause(20);
      }
      assert.equal(pending.size, 0, 'Fixture requests finish before navigation teardown');
    };
    if (engine === 'webkit') {
      page.setViewport = options => page.setViewportSize({ width: options.width, height: options.height });
      page.evaluateOnNewDocument = (fn, arg) => page.addInitScript(fn, arg);
      const waitForFunction = page.waitForFunction.bind(page);
      page.waitForFunction = (fn, options, arg) => waitForFunction(fn, arg, options);
    }
    await page.setViewport({ width, height: 844, isMobile: true, hasTouch: true });
    await page.evaluateOnNewDocument(() => {
      localStorage.setItem('linger.partition.' + JSON.stringify([location.origin, 'fixture-user', 'chat-scroll-fixture']) + '.linger.mobile.clientEngine.v1', 'chatgpt');
      localStorage.setItem('linger.mobile.theme.v1', 'light');
    });
    const tap = selector => page.$eval(selector, node => node.click());
    const enter = async () => { await page.waitForSelector('.session-item[data-session-id="' + host.sid + '"]'); await tap('.session-item[data-session-id="' + host.sid + '"]'); };
    await page.goto('http://127.0.0.1:' + host.server.address().port + '/#k=fixture', { waitUntil: 'domcontentloaded' });
    await enter();
    await page.waitForFunction(() => document.querySelectorAll('#messages > .turn-live').length === 3);
    const summaries = await page.$$eval('#messages > .turn-live', nodes => nodes.map(node => ({ user: node.dataset.turnUserKey,
      before: node.previousElementSibling?.dataset.msgId, after: node.nextElementSibling?.dataset.msgId,
      count: node.querySelector('.turn-live-count').textContent, collapsed: node.classList.contains('collapsed') })));
    assert.deepEqual(summaries.map(row => [row.user, row.before, row.after, row.count, row.collapsed]),
      [['q1', 'q1', 'a1', '2 步', true], ['q2', 'q2', 'a2', '1 步', true], ['q3', 'q3', 'a3', '2 步', true]]);
    assert.equal(await page.$$eval('.turn-history .turn-step', nodes => nodes.length), 0, 'Closed history stays lazy');
    const first = '.turn-history[data-turn-user-key="q1"]';
    await tap(first + ' .turn-live-head');
    assert.deepEqual(await page.$$eval(first + ' .turn-step', nodes => nodes.map(node => node.dataset.stepId)), ['codex-item-inspect', 'codex-item-read']);
    await page.focus(first + ' .turn-live-head'); await page.keyboard.press('Enter'); await page.keyboard.press('Enter');
    await tap('.turn-history[data-turn-user-key="q2"] .turn-live-head');
    assert.equal(await page.$eval(first + ' .turn-live-head', node => node.getAttribute('aria-expanded')), 'true', 'Each round opens independently');
    assert.ok(await page.$eval(first, node => node.getBoundingClientRect().height < 300), 'Short history fits its content instead of filling an empty fixed-height panel');
    // Inspect the actual disclosure slowly and reverse it before it finishes.
    await tap(first + ' .turn-live-head');
    await page.evaluate(selector => document.querySelector(selector).getAnimations().forEach(animation => animation.updatePlaybackRate(.1)), first);
    await pause(60);
    await tap(first + ' .turn-live-head');
    await pause(280);
    assert.equal(await page.$eval(first + ' .turn-live-head', node => node.getAttribute('aria-expanded')), 'true', 'A disclosure reverses immediately instead of locking for the old animation');
    await page.evaluate(() => document.activeElement.blur());
    await page.$eval('#messages', box => { box.scrollTop = 0; }); await pause(260);
    await page.screenshot({ path: path.join(out, width + '-light-rounds.png') });
    const oldHeader = await page.$(first + ' .turn-live-head');
    await page.evaluate(() => { window.__historyHead = document.querySelector('.turn-history[data-turn-user-key="q1"] .turn-live-head'); });
    host.emitState(); host.emitMirror(rows); await pause(180);
    assert.equal(await page.evaluate(() => __historyHead === document.querySelector('.turn-history[data-turn-user-key="q1"] .turn-live-head')), true, 'Ordinary SSE updates preserve the disclosure node');
    await oldHeader.dispose();
    // Same native source id, new Linger reply: the old records stay with q1/q2/q3.
    host.messages.push(message('q4', 'user', '补充无障碍检查', 30000)); host.runtime('replying'); host.emitState();
    await page.waitForFunction(() => document.querySelectorAll('#messages > .turn-history').length === 3);
    await page.waitForSelector('#turn-dock #turn-live.status-only');
    assert.equal(await page.$eval('#turn-live', node => node.querySelectorAll('.turn-step').length), 0, 'The new round does not reuse old rows while waiting');
    const fresh = tool('accessibility', 31000); fresh.status = 'loading';
    host.emitMirror([...rows, fresh]);
    await page.waitForSelector('#turn-dock [data-step-id="codex-item-accessibility"]');
    assert.deepEqual(await page.$$eval('#turn-live .turn-step', nodes => nodes.map(node => node.dataset.stepId)), ['codex-item-accessibility']);
    assert.equal(await page.$eval(first + ' .turn-live-head', node => node.getAttribute('aria-expanded')), 'true');
    // A result updates its original row after the next round has started.
    host.emitMirror([{ ...rows[0], status: 'error', detail: '迟到结果仍属于第一轮', facet:{...rows[0].facet,exitCode:1} }, ...rows.slice(1), fresh]); await pause(180);
    await page.waitForFunction(selector=>document.querySelector(selector)?.dataset.outcome==='warning',{},first);
    assert.equal(await page.$eval(first+' .turn-live-status',node=>node.textContent),'已结束 · 有步骤失败');
    assert.equal(await page.$eval(first + ' .turn-step', node => node.dataset.stepId), 'codex-item-inspect');
    assert.equal(await page.$('#turn-live [data-step-id="codex-item-inspect"]'), null);
    await page.evaluate(() => lingerMobileApplyTheme('dark'));
    await page.screenshot({ path: path.join(out, width + '-dark-running.png') });
    host.messages.push(message('a4', 'assistant', '无障碍检查已完成。', 35000)); host.runtime('waitingUser');
    host.emitMirror([...rows, { ...fresh, status: 'completed' }]); host.emitState();
    await page.waitForFunction(() => document.querySelectorAll('#messages > .turn-live').length === 4);
    assert.equal(await page.$eval('#turn-dock', node => node.hidden), true);
    await settleRequests();
    await tap('#back-btn'); await tap('.session-item[data-session-id="' + host.other + '"]');
    await page.waitForSelector('#messages [data-msg-id="other-answer"]');
    assert.equal(await page.$$eval('#messages .turn-live:not([hidden])', nodes => nodes.length), 0, 'Another session cannot inherit process cards');
    await settleRequests();
    await tap('#back-btn'); await enter();
    await page.waitForFunction(() => document.querySelectorAll('#messages > .turn-live').length === 4);
    assert.equal(await page.$eval(first + ' .turn-live-head', node => node.getAttribute('aria-expanded')), 'true', 'Returning preserves that round\'s open state');
    await settleRequests();
    await page.reload({ waitUntil: 'domcontentloaded' }); await enter();
    await page.waitForFunction(() => document.querySelectorAll('#messages > .turn-live').length === 4);
    assert.deepEqual(await page.$$eval('#messages > .turn-live', nodes => nodes.map(node => node.querySelector('.turn-live-count').textContent)), ['2 步', '1 步', '2 步', '1 步'], 'Full reload reconstructs each question from the archive');
    if (engine === 'webkit') await page.emulateMedia({ reducedMotion: 'reduce' });
    else await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
    await tap(first + ' .turn-live-head');
    const reduced = await page.$eval(first, node => getComputedStyle(node).transitionDuration);
    assert.equal(reduced, '0s');
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth + 1), false);
    const bounds = await page.$$eval('.turn-live-head', nodes => nodes.filter(node => node.getBoundingClientRect().height).map(node => ({ width: node.clientWidth, height: node.clientHeight })));
    assert.ok(bounds.every(rect => rect.width >= 44 && rect.height >= 44));
    await settleRequests();
    await page.screenshot({ path: path.join(out, width + '-reloaded-history.png') });
    results.push({ width, summaries, reload: true, sessionIsolation: true, independentDisclosure: true, lateResults: true });
    console.log('PASS: ' + engine + ' ' + width + 'px multiple rounds, independent disclosure, live transition, late results, session isolation and reload');
    await settleRequests(); await page.close(); page = null;
  }
  assert.deepEqual(host.errors, []);
})().catch(async error => {
  console.error(error.stack); process.exitCode = 1;
  if (page && !page.isClosed()) await page.screenshot({ path: path.join(out, 'failure.png') }).catch(() => {});
}).finally(async () => {
  host.releaseViews(); host.releaseSends(); host.releaseImages(); if (browser) await browser.close();
  for (const stream of host.streams) stream.end(); host.server.closeAllConnections(); await new Promise(resolve => host.server.close(resolve));
  fs.mkdirSync(out, { recursive: true }); fs.writeFileSync(path.join(out, 'result.json'), JSON.stringify({ ok: !process.exitCode, results, errors: host.errors, promptsSent: 0 }, null, 2));
});
