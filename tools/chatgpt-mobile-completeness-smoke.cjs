// Real phone bundle + bounded HTTP/SSE fixtures. No signed-in client or model prompts.
'use strict';
const assert = require('node:assert/strict'), fs = require('node:fs'), path = require('node:path');
const http = require('node:http'), { pathToFileURL } = require('node:url');
const cp = require('node:child_process'), originalSpawn = cp.spawn;
cp.spawn = (command, args, options) => originalSpawn(command, args, { ...options, windowsHide: true });
require('node:module').syncBuiltinESMExports();
const puppeteer = require(process.env.LINGER_PUPPETEER_MODULE || path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const engine = process.argv.includes('--engine=webkit') ? 'webkit' : 'chromium';
const screenshotDir = process.argv.slice(2).find(arg => !arg.startsWith('--'));
const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
async function until(check, timeout = 15000) { const end=Date.now()+timeout; while(!check()){if(Date.now()>end)throw Error('Fixture condition timed out');await pause(15);} }
const a = 'mcp-701-1', b = 'chatgpt-switch';
// Include real question anchors: the phone only assigns execution rows to known turns.
const sessions = [a, b].map(id => ({ id, platform: 'chatgpt', title: id, workspace: 'C:/fixture',
  messages: [
    { id: 'history-question', role: 'user', body: 'earlier question', ts: Date.parse('2026-11-04T00:00:00Z') },
    { id: 'user-current', role: 'user', body: 'current question', ts: Date.parse('2026-11-04T00:00:30Z') },
  ], messageCount: 2, lastTs: Date.now() }));
const streams = new Set(), calls = [], errors = [], failedResources = [], gates = new Set();
let clock = 0, generation = 'source-1', offline = false, reviseDuringRead = true, heldId = '', releaseBody = null, waitingBodies = 0, abortedBodies = 0;
let sourceReady = false, pendingPolls = 0, liveOffline = false, failedSubscriptions = 0, subscriptions = 0;
let failedArchivePolls = 0, lastArchiveFailure = 0;
function responseGate() {
  let release;
  const promise = new Promise(resolve => {
    release = () => { gates.delete(release); resolve(); };
    gates.add(release);
  });
  return { promise, release };
}
let subscriptionGate = responseGate(), archiveGate = null;
const rows = new Map();
const initialLong = 'HISTORY_START ' + '甲🦅'.repeat(25000) + ' ORIGINAL_END';
const revisedLong = 'HISTORY_START ' + '乙🦅'.repeat(25000) + ' REVISED_END';
const currentLong = 'CURRENT_START ' + '正文🦅'.repeat(17000) + ' CURRENT_END';
const output = '终端输出🦅\n'.repeat(20000) + ' OUTPUT_END';
let terminalOutput = output;
function put(id, sequence, text, tool = false) {
  rows.set(id, { changed: ++clock, text, step: { bubbleId: id, sequence, kind: tool ? 'tool' : 'text', label: tool ? 'exec_command' : '回复',
    status: 'completed', live: !tool && sequence === 599, detail: Array.from(text).slice(0,600).join(''),
    createdAt: sequence >= 599 ? '2026-11-04T00:01:00Z' : '2026-11-04T00:00:00Z',
    revision: generation + ':' + clock, facet: tool ? { type: 'chatgpt', activity: 'command', command: 'echo fixture', shell: 'powershell' }
      : { type: 'chatgpt', activity: 'text', totalChars: Array.from(text).length } } });
}
for (let n = 0; n < 601; n++) put('codex-item-row-' + n, n, n === 0 ? initialLong : n === 599 ? currentLong : 'paragraph-' + n, n === 600);
const bRows = [0,1].map(n => ({ bubbleId: 'codex-item-b-' + n, sequence: n, kind: 'text', label: '回复', detail: 'B_ONLY_' + n,
  createdAt: '2026-11-04T00:00:00Z', revision: 'b-1', facet: { type: 'chatgpt', activity: 'text' } }));
function snapshot(id) {
  const live = id === a ? [...rows.values()].map(row => row.step).slice(-2) : bRows;
  const user = { bubbleId: 'user-current', kind: 'user', detail: 'current question' };
  const steps = [user, ...live];
  return { composerId: id, order: steps.map(row => row.bubbleId), steps, totalSteps: id === a ? rows.size : bRows.length, sourceGeneration: id === a ? generation : 'b' };
}
function frame(view) {
  const active = sessions.find(session => session.id === view);
  const detail = active ? { ...active } : null; if (detail) delete detail.platform;
  const sessionRuntimeStatuses = sourceReady ? {} : { [a]: { status: 'replying', composerId: a, since: Date.now() } };
  return { sessions, activeSession: detail, viewSessionId: view || null,
    waitSnapshot: { pendingWaits: [], queueLength: 0, sessionRuntimeStatuses, sessionQueueCounts: {}, sessionFronts: {} },
    composerLive: {}, busyAuto: { sessions: {}, sent: {}, pending: [], draftSessionIds: [] }, outbox: [], outboxCounts: {}, bridgeConnected: true, ts: Date.now() };
}
function emitMirror() { for (const stream of streams) stream.write('event: mirror\ndata: ' + JSON.stringify(snapshot(a)) + '\n\n'); }
function gateBody() {
  heldId = 'codex-item-row-0';
  let release; const promise = new Promise(resolve => { release = resolve; });
  releaseBody = () => { heldId = ''; gates.delete(release); release(); };
  gates.add(release); return promise;
}
let bodyGate = gateBody(), files, browser;
const server = http.createServer(async (req, res) => {
  try {
    const url = new URL(req.url, 'http://fixture'), route = url.pathname;
    let raw = ''; for await (const chunk of req) raw += chunk;
    const body = raw ? JSON.parse(raw) : {};
    if (route.startsWith('/api/')) calls.push({ route, body });
    const json = (value, status = 200) => { if (!res.destroyed) { res.writeHead(status, { 'Content-Type': 'application/json' }); res.end(JSON.stringify(value)); } };
    if (route === '/api/connection') return json({ ok: true, workspaceId: 'complete-fixture', userId: 'fixture-user', generation: 1, capabilities: ['workspace-guard-v1'] });
    if (route === '/api/events') {
      res.writeHead(200, { 'Content-Type': 'text/event-stream' }); streams.add(res);
      res.write('event: state\ndata: ' + JSON.stringify(frame()) + '\n\n'); res.on('close', () => streams.delete(res)); return;
    }
    if (route === '/api/state') return json(frame(url.searchParams.get('view')));
    if (route === '/api/view') return json({ ok: true, frame: frame(body.sessionId) });
    if (route === '/api/mirror/subscribe') {
      if (subscriptionGate) await subscriptionGate.promise;
      if (liveOffline) {
        failedSubscriptions++;
        return json({ error: 'fixture live transport unavailable' }, 502);
      }
      subscriptions++;
      return json(snapshot(body.composerId));
    }
    if (route === '/api/mirror/get') return json(snapshot(url.searchParams.get('composerId')));
    if (route === '/api/mirror/archive') {
      if (body.kind === 'native') {
        if (archiveGate) await archiveGate.promise;
        if (offline) {
          failedArchivePolls++;
          lastArchiveFailure = Date.now();
          return json({ error: 'fixture archive disconnected ' + 'internal detail '.repeat(20) }, 502);
        }
        if (body.composerId === b) return json({ steps: bRows, cursor: 1, totalSteps: 2, sourceGeneration: 'b', reset: true });
        if (!sourceReady) {
          if (++pendingPolls === 1) return json({ error: '尚未找到此会话的执行记录' }, 400);
          return json({ sourcePending: true });
        }
        const reset = body.sourceGeneration && body.sourceGeneration !== generation || body.since > clock;
        const since = reset ? 0 : body.since || 0;
        const changed = [...rows.values()].filter(row => row.changed > since).sort((x,y) => x.changed-y.changed).slice(0,100);
        return json({ steps: changed.map(row => row.step), cursor: changed.at(-1)?.changed || clock, totalSteps: rows.size, sourceGeneration: generation, reset, removed: [] });
      }
      if (body.kind === 'body') {
        if (body.sourceGeneration && body.sourceGeneration !== (body.composerId === a ? generation : 'b')) return json({ error: '执行记录来源已更新' }, 400);
        res.on('close', () => { if (!res.writableEnded) abortedBodies++; });
        if (body.bubbleId === heldId) { waitingBodies++; await bodyGate; }
        if (body.composerId === b) {
          const row = bRows.find(row => row.bubbleId === body.bubbleId);
          if (!row) return json({ error: 'wrong B body' }, 400);
          return json({ text: row.detail, totalChars: row.detail.length, nextOffset: row.detail.length, revision: row.revision, done: true });
        }
        let row = rows.get(body.bubbleId);
        if (!row) return json({ error: 'missing body' }, 400);
        if (reviseDuringRead && body.bubbleId === 'codex-item-row-0' && body.offset === 16000) {
          reviseDuringRead = false; put(body.bubbleId, 0, revisedLong); return json({ error: '正文版本已更新' }, 400);
        }
        row = rows.get(body.bubbleId);
        if (body.revision && body.revision !== row.step.revision) return json({ error: '正文版本已更新' }, 400);
        const tool = row.step.kind === 'tool', command = row.step.facet.command;
        const text = tool ? command + '\n\n' + terminalOutput : row.text;
        const chars = Array.from(text), offset = body.offset || 0, next = Math.min(chars.length, offset + 16000);
        return json({ text: chars.slice(offset,next).join(''), nextOffset: next, totalChars: chars.length, revision: row.step.revision, done: next === chars.length,
          ...(tool ? { terminal: { commandStart: 0, commandChars: command.length, outputStart: command.length+2, outputChars: Array.from(terminalOutput).length, shell: 'powershell', exitCode: 0 } } : {}) });
      }
    }
    if (route === '/api/session-model') return json({ ok: true, engine: 'chatgpt', model: 'fixture', modelLabel: 'fixture', models: [], params: [], applied: true });
    if (route.startsWith('/api/')) return json({ ok: true, commands: [], clients: [], steps: [] });
    const file = files.get(route === '/' ? '/index.html' : route);
    if (!file) { res.writeHead(404); return res.end(); }
    res.writeHead(200, { 'Content-Type': route.endsWith('.js') ? 'text/javascript' : route.endsWith('.css') ? 'text/css' : route.endsWith('.png') ? 'image/png' : 'text/html' });
    res.end(fs.readFileSync(file));
  } catch (error) { if (!res.destroyed) { res.writeHead(500); res.end(JSON.stringify({ error: error.message })); } }
});
(async () => {
  const { phoneSourceFiles } = await import(pathToFileURL(path.resolve(__dirname, '../relay/phone-shell.mjs')).href); files = phoneSourceFiles();
  await new Promise(resolve => server.listen(0,'127.0.0.1',resolve));
  browser = engine === 'webkit'
    ? await require(process.env.LINGER_PLAYWRIGHT_MODULE || 'D:/Python/Lib/site-packages/playwright/driver/package').webkit.launch({ headless: true })
    : await puppeteer.launch({ executablePath: process.env.LINGER_BROWSER_EXECUTABLE || 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless: true });
  const page = engine === 'webkit' ? await browser.newPage({ hasTouch: true, isMobile: true }) : await browser.newPage();
  if (engine === 'webkit') {
    page.setViewport = ({ width, height }) => page.setViewportSize({ width, height });
    page.evaluateOnNewDocument = (fn, arg) => page.addInitScript(fn, arg);
    const waitForFunction = page.waitForFunction.bind(page);
    page.waitForFunction = (fn, options, arg) => waitForFunction(fn, arg, options);
  }
  page.setDefaultTimeout(30000);
  page.on('pageerror', error => errors.push(error.message));
  page.on('response', response => { const route = new URL(response.url()).pathname; if (response.status() >= 400 && !route.startsWith('/api/')) failedResources.push(route); });
  await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
  await page.evaluateOnNewDocument(() => {
    const scope = JSON.stringify([location.origin, 'fixture-user', 'complete-fixture']);
    localStorage.setItem('linger.partition.' + scope + '.linger.mobile.clientEngine.v1', 'chatgpt');
  });
  await page.goto('http://127.0.0.1:' + server.address().port + '/#k=fixture', { waitUntil: 'domcontentloaded' });
  if (screenshotDir) fs.mkdirSync(screenshotDir, { recursive: true });
  const capture = async name => { if (screenshotDir) await page.screenshot({ path: path.join(screenshotDir, name + '.png') }); };
  const tap = selector => page.$eval(selector, node => node.click());
  const open = async id => { await page.waitForSelector('.session-item[data-session-id="' + id + '"]'); await tap('.session-item[data-session-id="' + id + '"]'); await page.waitForSelector('#chat-screen:not([hidden])'); };
  const synced = async count => {
    try { await page.waitForFunction(n => {
      for (const head of document.querySelectorAll('.turn-live:not([hidden]) .turn-live-head[aria-expanded="false"]:not(:disabled)')) head.click();
      for (const more of document.querySelectorAll('.turn-live .turn-done-more')) more.click();
      return document.querySelectorAll('#chat-screen .turn-step').length === n;
    }, {}, count); }
    catch (error) {
      console.error('sync diagnostic', await page.evaluate(() => ({
        rows: document.querySelectorAll('#chat-screen .turn-step').length,
        panels: [...document.querySelectorAll('.turn-live')].map(n => ({id:n.id,hidden:n.hidden,text:n.querySelector('.turn-live-head')?.textContent,expanded:n.querySelector('.turn-live-head')?.getAttribute('aria-expanded'),rows:n.querySelectorAll('.turn-step').length})),
        sync: document.getElementById('execution-sync')?.textContent,
      })), 'body calls', calls.filter(call=>call.body.kind==='body').length, 'page errors', errors);
      throw error;
    }
  };
  await page.waitForSelector('.session-item[data-session-id="' + a + '"]');
  await page.$eval('#execution-sync', notice => {
    window.fixtureSyncErrors = 0;
    new MutationObserver(changes => {
      window.fixtureSyncErrors += changes.filter(change => change.oldValue !== null).length;
    }).observe(notice, { attributes: true, attributeFilter: ['hidden'], attributeOldValue: true });
  });
  await open(a);
  await until(() => calls.some(call => call.route === '/api/mirror/subscribe' && call.body.composerId === a));
  await page.waitForFunction(() => document.querySelector('#turn-dock .turn-live-label')?.textContent === '正在处理');
  await until(() => pendingPolls >= 3);
  assert.equal(await page.evaluate(() => window.fixtureSyncErrors), 0, 'Delayed rollout creation never shows a sync error, including with an older desktop host');
  sourceReady = true;
  for (const stream of streams) stream.write('event: state\ndata: ' + JSON.stringify(frame(a)) + '\n\n');
  await until(() => waitingBodies > 0);
  assert.ok(calls.some(call => call.route === '/api/mirror/archive' && call.body.kind === 'native' && call.body.composerId === a), 'The archive hydrates an MCP session even while its live subscription is pending');
  subscriptionGate.release(); subscriptionGate = null;
  releaseBody(); await synced(601);
  console.log('phone: 601 rows hydrated');
  for(const width of [320,390,430]){
    await page.setViewport({width,height:844,isMobile:true,hasTouch:true});
    assert.ok(await page.$eval('#chat-screen',node=>node.scrollWidth<=node.clientWidth+1),'Full history fits '+width+'px');
    await capture('full-history-mobile-' + width);
  }
  await page.setViewport({width:390,height:844,isMobile:true,hasTouch:true});
  await page.waitForFunction(expected => document.querySelector('[data-step-id="codex-item-row-0"] .turn-step-detail')?.textContent.trim() === expected, {}, revisedLong);
  await page.waitForFunction(expected => document.querySelector('[data-step-id="codex-item-row-599"] .turn-step-detail')?.textContent.trim() === expected, {}, currentLong);
  assert.equal(await page.$$eval('#chat-screen .turn-step', nodes => new Set(nodes.map(node => node.dataset.stepId)).size),601);
  if (!await page.$eval('[data-step-id="codex-item-row-600"] details', node => node.open)) await tap('[data-step-id="codex-item-row-600"] summary');
  await page.waitForFunction(() => document.querySelector('[data-step-id="codex-item-row-600"] .linger-format-output')?.textContent.includes('OUTPUT_END'));
  assert.equal(await page.$eval('[data-step-id="codex-item-row-600"] .linger-format-output', node => node.textContent),output);
  console.log('phone: complete 100K+ command output');
  // Completed turns expose a compact summary until the reader expands them.
  await page.waitForSelector('#turn-live .turn-live-head');
  if (await page.$eval('#turn-live .turn-live-head', node => node.getAttribute('aria-expanded') !== 'true')) await tap('#turn-live .turn-live-head');
  await page.waitForFunction(() => document.getElementById('turn-live').textContent.includes('CURRENT_END'));
  assert.ok(!await page.$eval('#turn-live', node => node.textContent.includes('HISTORY_START')), 'Archive history cannot leak into the current-turn card');
  // A live window update must not evict the canonical 601-row history.
  emitMirror(); await pause(350);
  assert.equal(await page.$$eval('#chat-screen .turn-step', nodes => nodes.length),601);
  const anchorBefore=await page.evaluate(()=>{
    const row=document.querySelector('[data-step-id="codex-item-row-300"]'),sheet=row.closest('.turn-live-steps');
    sheet.dispatchEvent(new WheelEvent('wheel',{bubbles:true,deltaY:-100}));
    sheet.scrollTop+=row.getBoundingClientRect().top-sheet.getBoundingClientRect().top-0;
    return row.getBoundingClientRect().top;
  });
  put('codex-item-row-0',0,'OLD_ROW_CORRECTED🦅'); emitMirror();
  await page.waitForFunction(() => document.querySelector('[data-step-id="codex-item-row-0"] .turn-step-detail').textContent.includes('OLD_ROW_CORRECTED'));
  const anchorAfter=await page.$eval('[data-step-id="codex-item-row-300"]',node=>node.getBoundingClientRect().top);
  assert.ok(Math.abs(anchorAfter-anchorBefore)<3,'Updating an old full body preserves the visible step anchor: '+anchorBefore+' -> '+anchorAfter);
  offline = true; emitMirror();
  await until(() => failedArchivePolls === 1);
  await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  assert.ok(await page.$eval('#execution-sync', node => node.hidden), 'One transient failure stays quiet');
  await page.waitForSelector('#execution-sync:not([hidden])');
  assert.equal(await page.$$eval('#chat-screen .turn-step', nodes => nodes.length),601,'A failed archive poll preserves verified history');
  assert.equal(await page.$eval('#execution-sync-label', node => node.textContent), '部分执行记录暂未同步', 'The notice uses concise UI copy and omits raw transport details');
  assert.equal(await page.$('#execution-sync button, #execution-sync a'), null, 'The sync status requires no manual action');
  for (const theme of ['light', 'dark']) {
    await page.evaluate(pref => lingerMobileApplyTheme(pref), theme);
    for (const [width, height] of [[320, 844], [390, 340], [430, 844]]) {
      await page.setViewport({ width, height, isMobile: true, hasTouch: true });
      const metrics = await page.evaluate(async () => {
        await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
        const label = document.getElementById('execution-sync-label'), notice = document.getElementById('execution-sync');
        const composer = document.querySelector('.chat-composer');
        const bounds = notice.getBoundingClientRect();
        const canvas = document.createElement('canvas').getContext('2d');
        function luminance(color) {
          canvas.fillStyle = color;
          canvas.fillRect(0, 0, 1, 1);
          return Array.from(canvas.getImageData(0, 0, 1, 1).data).slice(0, 3)
            .map(value => value / 255)
            .map(value => value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4)
            .reduce((sum, value, index) => sum + value * [0.2126, 0.7152, 0.0722][index], 0);
        }
        function contrast(first, second) {
          const a = luminance(first), b = luminance(second);
          return (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05);
        }
        return {
          fits: bounds.left >= 0 && bounds.right <= innerWidth && bounds.bottom <= innerHeight
            && bounds.bottom <= composer.getBoundingClientRect().top,
          height: bounds.height,
          label: contrast(getComputedStyle(label).color, getComputedStyle(document.getElementById('app')).backgroundColor),
        };
      });
      assert.ok(metrics.fits && metrics.height < 36 && metrics.label >= 4.5,
        'Compact, readable sync status at ' + width + '×' + height + ' ' + theme + ': ' + JSON.stringify(metrics));
      if (width === 320) await capture('execution-sync-failed-' + theme);
    }
  }
  await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
  liveOffline = true;
  const liveBefore = subscriptions;
  for (const stream of streams) stream.end();
  await until(() => failedSubscriptions >= 4);
  liveOffline = false;
  await until(() => subscriptions > liveBefore);
  assert.equal(failedSubscriptions, 4, 'The fifth subscription attempt succeeds on the same connection after four failures');
  assert.equal(await page.evaluate(() => window.fixtureSyncErrors), 1, 'Automatic retries keep the passive notice stable');
  if (Date.now() - lastArchiveFailure > 2000) {
    const failures = failedArchivePolls;
    await until(() => failedArchivePolls > failures, 18000);
  }
  archiveGate = responseGate();
  offline = false;
  const oldBodyReads=calls.filter(call=>call.body.kind==='body'&&call.body.bubbleId==='codex-item-row-599').length;
  for(let n=601;n<1202;n++)put('codex-item-row-'+n,n,'BURST_'+n);
  const retryStart = calls.length;
  await page.evaluate(() => window.dispatchEvent(new Event('online')));
  await until(() => calls.slice(retryStart).some(call => call.body.kind === 'native' && call.body.since > 0), 2000);
  assert.equal(await page.$eval('#execution-sync', node => node.hidden), false, 'The notice remains while automatic recovery is pending');
  archiveGate.release(); archiveGate = null;
  await synced(1202);
  await page.waitForFunction(() => document.getElementById('execution-sync').hidden);
  console.log('phone: reconnect and 601-row burst hydrated');
  assert.equal(calls.filter(call=>call.body.kind==='body'&&call.body.bubbleId==='codex-item-row-599').length,oldBodyReads,'Automatic recovery reuses matching verified text bodies');
  assert.equal(await page.$$eval('#chat-screen .turn-step', nodes => new Set(nodes.map(node => node.dataset.stepId)).size),1202);
  assert.ok(await page.$eval('[data-step-id="codex-item-row-1201"]', node => node.textContent.includes('BURST_1201')));
  const previousToolRevision=rows.get('codex-item-row-600').step.revision;
  generation = 'source-2'; clock = 0; rows.clear(); put('codex-item-row-0',0,'REPLACEMENT_0'); put('codex-item-row-1',1,'REPLACEMENT_1');
  put('codex-item-row-600',2,'paragraph-600',true);rows.get('codex-item-row-600').step.revision=previousToolRevision;terminalOutput='REPLACEMENT_OUTPUT_END🦅';
  emitMirror(); await synced(3);
  assert.equal(await page.$$eval('#chat-screen .turn-step', nodes => nodes.map(node => node.dataset.stepId).join(',')), 'codex-item-row-0,codex-item-row-1,codex-item-row-600');
  if (!await page.$eval('[data-step-id="codex-item-row-600"] details', node => node.open)) await tap('[data-step-id="codex-item-row-600"] summary');
  await page.waitForFunction(()=>document.querySelector('[data-step-id="codex-item-row-600"] .linger-format-output')?.textContent==='REPLACEMENT_OUTPUT_END🦅');
  // Leaving the viewed session aborts its owned body request and pagination.
  bodyGate = gateBody(); put('codex-item-row-0',0,'SHOULD_BE_CANCELLED'); const waitingBefore=waitingBodies,abortsBefore=abortedBodies; emitMirror();
  await until(()=>waitingBodies!==waitingBefore);

  await tap('#back-btn'); await until(()=>abortedBodies>abortsBefore); releaseBody(); await pause(200);
  const stoppedCalls=calls.filter(call=>call.route==='/api/mirror/archive').length;
  await pause(1800);
  assert.equal(calls.filter(call=>call.route==='/api/mirror/archive').length,stoppedCalls,'Leaving the session stops its archive polling');
  assert.ok(await page.$eval('#chat-screen',node=>node.hidden));
  assert.equal(await page.$('#mirror-sheet'),null);
  assert.ok(abortedBodies>0,'Leaving the session aborts the owned HTTP request');
  await open(a); await synced(3);
  // A delayed A body cannot be fetched or painted using B's composer identity.
  bodyGate = gateBody(); put('codex-item-row-0',0,'LATE_A_ONLY'); const oldWaiting=waitingBodies; emitMirror();
  await until(()=>waitingBodies!==oldWaiting);
  await tap('#back-btn'); await open(b); releaseBody(); await synced(2);
  assert.ok(await page.$eval('#chat-screen',node=>node.textContent.includes('B_ONLY_1')&&!node.textContent.includes('LATE_A_ONLY')));
  assert.ok(!calls.some(call=>call.route==='/api/mirror/archive'&&call.body.composerId===b&&call.body.bubbleId==='codex-item-row-0'),'Stale body transport stays bound to A');
  assert.deepEqual(errors,[]); assert.deepEqual(failedResources,[]);
  await capture('complete-mobile');
  console.log('PASS: ' + engine + ' phone bundle, independent archive, quiet transient failure, unattended recovery after four failed subscriptions, immediate online catch-up, 320–430px light/dark, and session isolation.');
})().catch(error=>{console.error(error.stack);process.exitCode=1;}).finally(async()=>{
  for(const release of gates)release();
  if(browser)await browser.close();
  for(const stream of streams)stream.end();
  server.closeAllConnections();await new Promise(resolve=>server.close(resolve));
});
