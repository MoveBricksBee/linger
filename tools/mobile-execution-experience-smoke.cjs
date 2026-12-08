// Real phone resources, isolated transport. Profiles rendering and reading continuity.
'use strict';
const assert = require('node:assert/strict'), fs = require('node:fs'), path = require('node:path');
const { pathToFileURL } = require('node:url');
const visual = process.argv.includes('--visual');
const fixture = fs.readFileSync(path.join(__dirname, 'mobile-chat-scroll-smoke.cjs'), 'utf8');
const host = new Function('require', '__dirname', fixture.slice(0, fixture.indexOf('(async()=>')) + `
 const originalState=state;state=(...args)=>{const value=originalState(...args);if(process.argv.includes('--visual')){
   value.sessions[0].title='聊天执行过程';value.waitSnapshot.sessionRuntimeStatuses[sid].since=Date.now()-125000;}return value;};
 return {server,streams,errors,sid,message,emitState,releaseViews,releaseSends,releaseImages,
 configure(map){files=map;},messages(value){messages=value;},runtime(value){runtime=value;},
 emit(rows){revision++;steps=rows.map((row,index)=>({...row,sequence:index}));for(const stream of streams)stream.write('event: mirror\\ndata: '+JSON.stringify(snapshot())+'\\n\\n');}};
`)(require, __dirname);
const engine = process.argv.includes('--engine=webkit') ? 'webkit' : 'chromium';
const baseline = process.argv.includes('--baseline');
const out = path.resolve(process.env.LINGER_MOBILE_EXECUTION_OUT || path.join(__dirname, '../output/mobile-execution-experience-20261118'), (visual ? 'visual-' : baseline ? 'before-' : 'after-') + engine);
const snapshotDir = path.resolve(__dirname, '../.tmp/mobile-execution-experience-20261118/source-before');
const wait = ms => new Promise(resolve => setTimeout(resolve, ms));
let browser, video, pageCreatedAt;
const results = [];
const badgeContrast = node => {
  const ctx = document.createElement('canvas').getContext('2d'), style = getComputedStyle(node);
  const luma = rgb => rgb.slice(0, 3).map(v => { const s = v / 255; return s <= .04045 ? s / 12.92 : ((s + .055) / 1.055) ** 2.4; }).reduce((sum, value, i) => sum + value * [.2126, .7152, .0722][i], 0);
  ctx.fillStyle = getComputedStyle(node.closest('.turn-live')).backgroundColor; ctx.fillRect(0, 0, 1, 1);
  ctx.fillStyle = style.backgroundColor; ctx.fillRect(0, 0, 1, 1);
  const background = luma(Array.from(ctx.getImageData(0, 0, 1, 1).data));
  ctx.clearRect(0, 0, 1, 1); ctx.fillStyle = style.color; ctx.fillRect(0, 0, 1, 1);
  const foreground = luma(Array.from(ctx.getImageData(0, 0, 1, 1).data));
  return (Math.max(foreground, background) + .05) / (Math.min(foreground, background) + .05);
};
const command = (id, output, status = 'completed', revision = 'stable', script = 'node tools/check.cjs') => ({
  bubbleId: id, kind: 'tool', label: 'run_terminal_command_v2', status, revision,
  detail: script, facet: { type: 'term', command: script, shell: 'powershell', output,
    ...(status === 'completed' ? { exitCode: 0 } : {}) },
});
(async () => {
  fs.mkdirSync(out, { recursive: true });
  const map = (await import(pathToFileURL(path.resolve(__dirname, '../relay/phone-shell.mjs')).href)).phoneSourceFiles();
  if (baseline) {
    fs.mkdirSync(snapshotDir, { recursive: true });
    for (const name of ['app.js', 'app.css', 'index.html']) {
      const target = path.join(snapshotDir, name);
      if (!fs.existsSync(target)) fs.copyFileSync(map.get('/' + name), target);
      map.set('/' + name, target);
    }
    const formatter = path.join(snapshotDir, 'linger-format.js');
    if (!fs.existsSync(formatter)) fs.copyFileSync(map.get('/format-assets/linger-format.js'), formatter);
    map.set('/format-assets/linger-format.js', formatter);
  }
  host.configure(map);
  await new Promise(resolve => host.server.listen(0, '127.0.0.1', resolve));
  const playwright = require(process.env.LINGER_PLAYWRIGHT_MODULE || 'D:/Python/Lib/site-packages/playwright/driver/package');
  browser = await playwright[engine].launch({ headless: true,
    ...(engine === 'chromium' ? { executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe' } : {}) });
  const context = await browser.newContext({ viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true,
    ...(visual ? { recordVideo: { dir: path.resolve(__dirname, '../.tmp/mobile-execution-recordings-20261118', engine), size: { width: 390, height: 844 } } } : {}) });
  await context.addInitScript(() => {
    const prefix = 'linger.partition.' + JSON.stringify([location.origin, 'fixture-user', 'chat-scroll-fixture']) + '.';
    localStorage.setItem(prefix + 'linger.mobile.clientEngine.v1', 'chatgpt');
    localStorage.setItem(prefix + 'linger.mobile.statusFilter.v1', 'all');
    localStorage.setItem('linger.mobile.theme.v1', 'light');
  });
  pageCreatedAt = Date.now();
  const page = await context.newPage(); page.setDefaultTimeout(12000); if (visual) video = page.video();
  page.on('pageerror', error => host.errors.push(error.message));
  let cdp;
  if (engine === 'chromium' && !visual) {
    cdp = await context.newCDPSession(page);
    await cdp.send('Performance.enable');
    await cdp.send('Emulation.setCPUThrottlingRate', { rate: 4 });
  }
  host.runtime('replying');
  const messages = visual ? [host.message('earlier-question', 'user', '先看一下当前执行记录。'),
    host.message('earlier-answer', 'assistant', '已核对流程，接下来检查界面更新、阅读位置和展开操作。'),
    host.message('question', 'user', '检查执行过程，并运行相关验证。')] : [host.message('question', 'user', '检查项目、运行验证并整理结果。')];
  host.messages(messages);
  const history = visual ? [
    { bubbleId: 'think', kind: 'think', status: 'completed', revision: 'stable', detail: '先梳理执行状态与工具记录，再检查展开、滚动和完成后的收起。' },
    { bubbleId: 'file', kind: 'tool', label: 'read_file_v2', status: 'completed', revision: 'stable', detail: 'src/mobile/app.js', facet: { type: 'file', path: 'src/mobile/app.js' } },
    { bubbleId: 'search', kind: 'tool', label: 'grep_search', status: 'completed', revision: 'stable', detail: 'renderMirror', facet: { type: 'search', pattern: 'renderMirror', scope: 'src/mobile', hits: 12 } },
    command('verified', '8 checks passed', 'completed', 'stable', 'node tools/mobile-turn-status-smoke.cjs'),
  ] : [
    { bubbleId: 'think', kind: 'think', status: 'completed', revision: 'stable', detail: '先检查当前实现，再运行相关验证，保留正在阅读的位置。' },
    { bubbleId: 'file', kind: 'tool', label: 'read_file_v2', status: 'completed', revision: 'stable',
      detail: 'src/mobile/app.js', facet: { type: 'file', path: 'src/mobile/app.js', fullPath: 'C:/project/src/mobile/app.js' } },
    ...Array.from({ length: 118 }, (_, i) => command('check-' + i, '检查 ' + i + '：通过。')),
  ];
  const script = visual ? 'node tools/mobile-execution-experience-smoke.cjs' : 'node tools/check.cjs';
  const live = command('live', visual ? 'PASS 停止确认\nPASS 展开收起\n正在检查滚动跟随…' : '正在运行相关验证…\n', 'loading', 'live-0', script);
  host.emit([...history, live]);
  await page.goto('http://127.0.0.1:' + host.server.address().port + '/#k=fixture', { waitUntil: 'domcontentloaded' });
  await page.locator('.session-item[data-session-id="' + host.sid + '"]').waitFor();
  await page.locator('.session-item[data-session-id="' + host.sid + '"]').click();
  await page.locator('#turn-live [data-step-id="live"]').waitFor({ state: 'attached' });
  await wait(300);
  if (!baseline) assert.equal(await page.locator('#mirror-sheet, #mirror-btn').count(), 0);
  if (visual) {
    await wait(500); await page.screenshot({ path: path.join(out, '390-dock-light.png') });
    const chatStartSeconds = (Date.now() - pageCreatedAt) / 1000;
    await page.locator('#turn-live .turn-live-steps').evaluate(node => { node.dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: -100 })); node.scrollTop = 0; });
    await wait(400); await page.screenshot({ path: path.join(out, '390-chat-light.png') });
    const completedRows = await page.locator('#turn-live .turn-step[data-state="completed"] details[data-command="true"]:not([open])').evaluateAll(nodes => nodes.map(node => ({
      rowHeight: node.closest('.turn-step').getBoundingClientRect().height, targetHeight: node.querySelector('summary').getBoundingClientRect().height,
      text: node.querySelector('summary').textContent,
    })));
    const summary = page.locator('#turn-live [data-step-id="live"] summary');
    await summary.click(); await wait(400); await page.screenshot({ path: path.join(out, '390-disclosure-closed.png') });
    await summary.click(); await wait(400);
    const output = Array.from({ length: 42 }, (_, i) => 'PASS 检查项 ' + (i + 1) + ' · 阅读与状态保持一致').join('\n');
    host.emit([...history, command('live', output, 'loading', 'live-1', script)]); await wait(300);
    await page.locator('#turn-live .turn-live-steps').evaluate(node => { node.dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: -200 })); node.scrollTop = 0; });
    await wait(300); await page.screenshot({ path: path.join(out, '390-reading-light.png') });
    await page.locator('#turn-latest:not([hidden])').click(); await wait(350);
    await page.screenshot({ path: path.join(out, '390-following-light.png') }); await wait(400);
    const chatEndSeconds = (Date.now() - pageCreatedAt) / 1000;
    messages.push(host.message('finished-answer', 'assistant', '检查完成：展开收起、停止确认与滚动跟随均已验证。'));
    host.emit([...history, command('live', output, 'completed', 'live-2', script)]); host.runtime('waitingUser'); host.emitState();
    await page.waitForFunction(() => document.getElementById('chat-screen').hidden || document.querySelector('#turn-live.settled'));
    if (await page.locator('#chat-screen').evaluate(node => node.hidden)) await page.locator('.session-item[data-session-id="' + host.sid + '"]').click();
    await wait(300); await page.screenshot({ path: path.join(out, '390-completed-light.png') });
    const contrast = { light: await page.locator('#turn-live .turn-live-status').evaluate(badgeContrast) };
    assert.ok(contrast.light >= 4.5, 'Completed status contrast: ' + contrast.light);
    await page.evaluate(() => lingerMobileApplyTheme('dark')); await wait(200);
    await page.locator('#turn-live .turn-live-head').click(); await wait(250);
    await page.screenshot({ path: path.join(out, '390-history-dark.png') });
    contrast.dark = await page.locator('#turn-live .turn-live-status').evaluate(badgeContrast);
    assert.ok(contrast.dark >= 4.5, 'Dark completed status contrast: ' + contrast.dark);
    await page.locator('#turn-live .turn-live-steps').evaluate(node => { node.dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: -100 })); node.scrollTop = 0; });
    await wait(300); await page.screenshot({ path: path.join(out, '390-chat-dark.png') });
    fs.writeFileSync(path.join(out, 'recording.json'), JSON.stringify({ chatStartSeconds, chatEndSeconds }, null, 2));
    results.push({ surface: 'visual', contrast, completedRows, stages: ['running', 'native disclosure', 'reading', 'return to latest', 'completion', 'history', 'dark theme'] });
    assert.deepEqual(host.errors, []); console.log(JSON.stringify({ ok: true, engine, visual, out })); return;
  }
  const metrics = async () => cdp ? Object.fromEntries((await cdp.send('Performance.getMetrics')).metrics.map(value => [value.name, value.value])) : {};
  for (const surface of ['dock']) {
    const selector = '#turn-live .turn-live-steps';
    const before = await metrics();
    await page.evaluate(selector => {
      const node = document.querySelector(selector);
      window.__experience = { frames: [], longTasks: [], nodesAdded: 0, last: 0, running: true };
      const probe = window.__experience;
      const tick = now => { if (!probe.running) return; if (probe.last) probe.frames.push(now - probe.last); probe.last = now; requestAnimationFrame(tick); }; requestAnimationFrame(tick);
      if (PerformanceObserver.supportedEntryTypes.includes('longtask')) {
        probe.observer = new PerformanceObserver(list => probe.longTasks.push(...list.getEntries().map(entry => entry.duration)));
        probe.observer.observe({ type: 'longtask' });
      }
      probe.mutations = new MutationObserver(records => { for (const record of records) probe.nodesAdded += record.addedNodes.length; });
      probe.mutations.observe(node, { childList: true, subtree: true });
      window.__experienceLive = node.querySelector('[data-step-id="live"]');
      window.__experienceDetails = window.__experienceLive?.querySelector('details');
    }, selector);
    for (let i = 1; i <= 60; i++) {
      host.emit([...history, command('live', '正在运行相关验证…\n' + Array.from({ length: i }, (_, n) => 'PASS 项目检查 ' + n).join('\n'), 'loading', 'live-' + i)]);
      await wait(50);
    }
    await wait(250);
    const measurement = await page.evaluate(selector => {
      const probe = window.__experience; probe.running = false; probe.observer?.disconnect(); probe.mutations.disconnect();
      const frames = probe.frames.slice().sort((a, b) => a - b), node = document.querySelector(selector);
      const live = node.querySelector('[data-step-id="live"]');
      return { frameP95: frames[Math.floor(frames.length * .95)], frameMax: Math.max(...frames), frames: frames.length,
        longTasks: probe.longTasks, nodesAdded: probe.nodesAdded, liveRetained: live === window.__experienceLive,
        detailsRetained: live?.querySelector('details') === window.__experienceDetails,
        nodeCount: node.querySelectorAll('*').length, headerHeight: document.querySelector('#turn-live .turn-live-header').offsetHeight,
        overflow: document.documentElement.scrollWidth - innerWidth,
        intrinsicDisclosure: CSS.supports('interpolate-size', 'allow-keywords') && CSS.supports('selector(details::details-content)') };
    }, selector);
    const after = await metrics();
    measurement.cpu = Object.fromEntries(['TaskDuration', 'LayoutDuration', 'RecalcStyleDuration', 'ScriptDuration'].map(name => [name, (after[name] || 0) - (before[name] || 0)]));
    assert.equal(measurement.liveRetained, true); assert.equal(measurement.detailsRetained, true); assert.ok(measurement.overflow <= 1);
    await page.screenshot({ path: path.join(out, surface + '-burst.png') });
    results.push({ surface, ...measurement });
  }
  await page.locator('#turn-live .turn-live-steps').evaluate(node => { node.dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: -300 })); node.scrollTop = 300; });
  await page.screenshot({ path: path.join(out, 'chat-reading.png') });
  if (!baseline) {
    const latest = page.locator('#turn-latest:not([hidden])'); await latest.waitFor(); await latest.click();
    await page.waitForFunction(() => { const node = document.querySelector('#turn-live .turn-live-steps'); return Math.abs(node.scrollHeight - node.clientHeight - node.scrollTop) < 2; });
    await page.locator('#turn-live .turn-live-steps').evaluate(node => { node.dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: -300 })); node.scrollTop = 0; });
    const closedId = await page.locator('#turn-live details.linger-format-step[data-command="true"]:not([open])').first().evaluate(node => node.closest('[data-step-id]').dataset.stepId);
    const closed = page.locator('#turn-live [data-step-id="' + closedId + '"] details.linger-format-step');
    assert.equal(await closed.evaluate(node => node.querySelector(':scope > div').childElementCount), 0, 'Never-opened tool bodies are deferred');
    await closed.locator(':scope > summary').click();
    await page.waitForFunction(() => { const node = document.querySelector('#turn-live details.linger-format-step[open]'); return node?.querySelector(':scope > div')?.childElementCount > 0; });
    assert.ok(await closed.locator('.linger-format-code').count() > 0, 'Opening materializes the real command');
    await closed.locator(':scope > summary').focus(); await page.keyboard.press('Space');
    assert.equal(await closed.evaluate(node => node.open), false, 'Native keyboard disclosure still closes');
    assert.ok(await closed.locator('.linger-format-code').count() > 0, 'Visited tool bodies are retained');
    await wait(250);
    const disclosure = await closed.evaluate(node => new Promise(resolve => {
      const samples = [], start = performance.now(); node.querySelector('summary').click();
      const sample = now => { samples.push(node.getBoundingClientRect().height); if (now - start < 250) requestAnimationFrame(sample); else resolve({ samples, open: node.open }); }; requestAnimationFrame(sample);
    }));
    assert.equal(disclosure.open, true);
    assert.ok(new Set(disclosure.samples.map(value => Math.round(value))).size >= 3, 'Disclosure expands through intermediate sizes in ' + engine + ': ' + JSON.stringify(disclosure.samples));
    await closed.locator(':scope > summary').click(); await wait(30); await closed.locator(':scope > summary').click();
    await wait(250); assert.equal(await closed.evaluate(node => node.open), true, 'An interrupted close reverses to open');
    results.push({ surface: 'disclosure', ...disclosure });
    await page.locator('#turn-live .turn-live-head').click(); await page.locator('#turn-live .turn-live-head').click();
    assert.equal(await page.locator('#turn-live .turn-live-head').getAttribute('aria-expanded'), 'true');
    await wait(250);
  }
  assert.deepEqual(host.errors, []); console.log(JSON.stringify({ ok: true, baseline, engine, results }));
})().catch(error => { console.error(error.stack); process.exitCode = 1; }).finally(async () => {
  if (browser) await browser.close(); host.releaseViews(); host.releaseSends(); host.releaseImages();
  if (video) fs.copyFileSync(await video.path(), path.join(out, 'experience.webm'));
  for (const stream of host.streams) stream.end(); host.server.closeAllConnections(); await new Promise(resolve => host.server.close(resolve));
  fs.mkdirSync(out, { recursive: true }); fs.writeFileSync(path.join(out, 'result.json'), JSON.stringify({ ok: !process.exitCode, engine, baseline, results, errors: host.errors }, null, 2));
});
