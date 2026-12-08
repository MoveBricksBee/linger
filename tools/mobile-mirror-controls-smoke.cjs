// Real phone resources, isolated HTTP/SSE. Never stops a real session.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { pathToFileURL } = require('node:url');
const fixture = fs.readFileSync(path.join(__dirname, 'mobile-chat-scroll-smoke.cjs'), 'utf8');
const host = new Function('require', '__dirname', fixture.slice(0, fixture.indexOf('(async()=>')) + `
 const originalState = state;
 state = (...args) => {
   const value = originalState(...args);
   value.sessions[0].title = '检查项目与运行验证';
   value.waitSnapshot.sessionRuntimeStatuses[sid].since = Date.now() - 125000;
   return value;
 };
 return { server, streams, errors, sid, message, emitState, emitMirror,
   configure(map) { files = map; }, messages(value) { messages = value; },
   runtime(value) { runtime = value; }, releaseViews, releaseSends, releaseImages };
`)(require, __dirname);
const baseline = process.argv.includes('--capture-baseline');
const compact = process.argv.includes('--compact');
const motion = process.argv.includes('--motion');
const engine = process.argv.includes('--engine=webkit') ? 'webkit' : 'chromium';
const out = path.resolve(process.env.LINGER_MOBILE_MIRROR_CONTROLS_OUT || path.join(__dirname, '../output/mobile-mirror-controls-20261118'), baseline ? 'before' : engine + (compact ? '-compact' : motion ? '-motion' : ''));
const wait = ms => new Promise(resolve => setTimeout(resolve, ms));
let browser, motionVideo, pageCreatedAt;
const results = [], stopRequests = [], heldStops = [];
const contrast = node => {
  const ctx = document.createElement('canvas').getContext('2d');
  const luminance = color => {
    ctx.fillStyle = color; ctx.fillRect(0, 0, 1, 1);
    const rgb = Array.from(ctx.getImageData(0, 0, 1, 1).data).slice(0, 3).map(value => {
      const s = value / 255; return s <= .04045 ? s / 12.92 : ((s + .055) / 1.055) ** 2.4;
    });
    return rgb[0] * .2126 + rgb[1] * .7152 + rgb[2] * .0722;
  };
  const style = getComputedStyle(node), foreground = luminance(style.color), background = luminance(style.backgroundColor);
  return (Math.max(foreground, background) + .05) / (Math.min(foreground, background) + .05);
};

(async () => {
  fs.mkdirSync(out, { recursive: true });
  host.configure((await import(pathToFileURL(path.resolve(__dirname, '../relay/phone-shell.mjs')).href)).phoneSourceFiles());
  await new Promise(resolve => host.server.listen(0, '127.0.0.1', resolve));
  const playwright = require(process.env.LINGER_PLAYWRIGHT_MODULE || 'D:/Python/Lib/site-packages/playwright/driver/package');
  browser = await playwright[engine].launch({ headless: true,
    ...(engine === 'chromium' ? { executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe' } : {}) });
  const context = await browser.newContext({ viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true,
    ...(motion ? { recordVideo: { dir: path.resolve(__dirname, '../.tmp/mobile-loading-recordings-20261118', engine), size: { width: 390, height: 844 } } } : {}) });
  pageCreatedAt = Date.now();
  const page = await context.newPage();
  if (motion) motionVideo = page.video();
  page.setDefaultTimeout(10000);
  page.on('pageerror', error => host.errors.push(error.stack || error.message));
  await page.route(url => url.pathname === '/api/stop', route => {
    stopRequests.push(route.request().postDataJSON());
    heldStops.push(route);
  });
  await page.addInitScript(() => {
    const prefix = 'linger.partition.' + JSON.stringify([location.origin, 'fixture-user', 'chat-scroll-fixture']) + '.';
    localStorage.setItem(prefix + 'linger.mobile.clientEngine.v1', 'chatgpt');
    localStorage.setItem(prefix + 'linger.mobile.statusFilter.v1', 'all');
    localStorage.setItem(prefix + 'linger.mobile.mirrorEnabled.v1', 'off');
  });
  host.runtime('replying');
  host.messages([host.message('question', 'user', '检查项目并运行相关验证。')]);
  const rows = [
    { bubbleId: 'plan', kind: 'think', status: 'completed', detail: '先核对当前实现，再验证受影响的交互。' },
    { bubbleId: 'read', kind: 'tool', label: 'read_file_v2', status: 'completed', detail: 'src/mobile/app.js · 第 1–80 行\n已读取组件和状态处理。' },
    { bubbleId: 'command', kind: 'tool', label: 'run_terminal_command_v2', status: 'loading', expandable: true,
      detail: 'node tools/check.cjs', facet: { type: 'term', command: 'node tools/check.cjs', shell: 'powershell', output: 'PASS 运行状态\nPASS 停止确认\n正在检查镜像记录…' } },
  ];
  host.emitMirror(rows);
  await page.goto('http://127.0.0.1:' + host.server.address().port + '/#k=fixture', { waitUntil: 'domcontentloaded' });
  const tap = selector => page.locator(selector).evaluate(node => node.click());
  await page.locator('.session-item[data-session-id="' + host.sid + '"]').waitFor();
  await tap('.session-item[data-session-id="' + host.sid + '"]');
  await page.locator('#turn-dock #stop-btn:not([hidden])').waitFor();
  await page.waitForFunction(() => document.querySelector('#turn-live .turn-step'));
  const marker = page.locator('#turn-live .turn-step-activity');
  const revealActiveStep = async () => {
    await marker.evaluate(node => {
      const body = node.closest('.turn-live-steps');
      body.dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: -200 }));
      body.scrollTop += node.getBoundingClientRect().top - body.getBoundingClientRect().top - 8;
    });
    await page.locator('#turn-live[data-activity="step"]').waitFor();
  };
  await wait(250);
  if (compact) {
    await page.setViewportSize({ width: 390, height: 340 });
    await wait(250);
    const bounds = await page.locator('#turn-live').evaluate(node => {
      const panel = node.getBoundingClientRect(), stop = node.querySelector('#stop-btn').getBoundingClientRect();
      return { panelH: panel.height, stopH: stop.height, stopTop: stop.top - panel.top, stopBottom: panel.bottom - stop.bottom,
        overflow: document.documentElement.scrollWidth - innerWidth };
    });
    assert.ok(bounds.stopH >= 44 && bounds.stopTop >= 0 && bounds.stopBottom >= 0 && bounds.overflow <= 1, JSON.stringify(bounds));
    await page.screenshot({ path: path.join(out, '390-low-height-execution.png') });
    assert.equal(await page.locator('#mirror-sheet, #mirror-btn').count(), 0);
    const body = await page.locator('#turn-live .turn-live-steps').evaluate(node => ({height:node.clientHeight, scrollHeight:node.scrollHeight}));
    assert.ok(body.height > 0, JSON.stringify(body));
    results.push({ bounds, body });
    assert.deepEqual(host.errors, []);
    console.log(JSON.stringify({ ok: true, engine, compact, out }));
    return;
  }
  if (motion) {
    const startSeconds = (Date.now() - pageCreatedAt) / 1000;
    const crop = await page.locator('.turn-live-header').evaluate(node => {
      const rect = node.getBoundingClientRect(); return { x: 0, y: Math.floor(rect.top - 6), width: 390, height: Math.ceil(rect.height + 12) };
    });
    await revealActiveStep();
    const current = marker;
    const sample = () => current.evaluate(node => {
      const arc = getComputedStyle(node);
      return { transform: arc.transform, size: arc.width,
        width: document.querySelector('#stop-btn').getBoundingClientRect().width };
    });
    await current.evaluate(node => {
      window.__loadingAnimation = node.getAnimations({ subtree: true }).find(animation => animation.animationName === 'turn-status-spin');
    });
    const samples = [];
    for (let i = 0; i < (process.argv.includes('--motion-probe') ? 12 : 80); i++) { samples.push(await sample()); await wait(90); }
    fs.writeFileSync(path.join(out, 'motion-samples.json'), JSON.stringify(samples, null, 2));
    if (process.argv.includes('--motion-probe')) {
      await page.screenshot({ path: path.join(out, 'probe-1.png') }); await wait(600);
      await page.screenshot({ path: path.join(out, 'probe-2.png') });
      console.log(JSON.stringify({ first: samples[0], last: samples.at(-1), afterPaint: await sample() }));
      return;
    }
    assert.ok(new Set(samples.map(value => value.transform)).size >= 10);
    assert.ok(samples.every(value => value.width === 44 && value.size === '12px'), 'A 12px arc and a stable 44px touch target');
    host.emitState(); host.emitMirror(rows); await wait(160);
    assert.equal(await current.evaluate(node => {
      return node.getAnimations({ subtree: true }).includes(window.__loadingAnimation);
    }), true, 'Ordinary SSE frames never restart the loading timeline');
    await current.evaluate(() => window.__loadingAnimation.playbackRate = .1);
    await wait(220);
    await page.screenshot({ path: path.join(out, '390-motion-slow.png') });
    await current.evaluate(() => window.__loadingAnimation.playbackRate = 1);
    await page.locator('#stop-btn').click();
    await wait(220);
    assert.equal(await page.locator('.turn-live-elapsed').evaluate(node => getComputedStyle(node).visibility), 'visible');
    await page.screenshot({ path: path.join(out, '390-motion-confirm.png') });
    await wait(400); await page.locator('#stop-btn').click();
    await page.waitForFunction(() => document.getElementById('stop-btn').disabled);
    await wait(250); await page.screenshot({ path: path.join(out, '390-motion-pending.png') });
    assert.equal(stopRequests.length, 1);
    await page.emulateMedia({ reducedMotion: 'reduce' });
    assert.equal(await page.locator('.activity-pulse').evaluate(node => getComputedStyle(node, '::before').animationName), 'none');
    await page.emulateMedia({ reducedMotion: 'no-preference' }); await wait(300);
    results.push({ label: 'Active-step arc, stable 44px stop target, retained animation timeline, 10% speed review, confirmation/pending and reduced motion', samples });
    fs.writeFileSync(path.join(out, 'motion.json'), JSON.stringify({ startSeconds, crop }, null, 2));
    assert.deepEqual(host.errors, []);
    console.log(JSON.stringify({ ok: true, engine, motion, out }));
    return;
  }
  const widths = baseline ? [390] : [320, 390, 430];
  for (const theme of ['light', 'dark']) for (const width of widths) {
    await page.setViewportSize({ width, height: 844 });
    await page.evaluate(theme => lingerMobileApplyTheme(theme), theme);
    await wait(180);
    if (!baseline) await revealActiveStep();
    await page.screenshot({ path: path.join(out, width + '-' + theme + '-execution.png') });
    const bounds = await page.locator('.turn-live-header').evaluate(node => {
      const button = node.querySelector('#stop-btn').getBoundingClientRect();
      return { width: button.width, height: button.height,
        overlap: node.querySelector('.turn-live-head').getBoundingClientRect().right - button.left,
        overflow: document.documentElement.scrollWidth - innerWidth };
    });
    assert.ok(bounds.width >= 44 && bounds.height >= 44 && bounds.overlap <= 0 && bounds.overflow <= 1, JSON.stringify(bounds));
    if (!baseline) {
      bounds.contrast = await page.locator('#stop-btn .stop-action-icon').evaluate(contrast);
      assert.ok(bounds.contrast >= 4.5, theme + ' stop icon contrast: ' + bounds.contrast);
      assert.equal(await page.locator('#stop-btn .stop-action-icon').evaluate(node => node.getBoundingClientRect().width), 28);
      assert.equal(await marker.evaluate(node => getComputedStyle(node).animationName), 'turn-status-spin');
      assert.equal(await page.locator('#turn-live .activity-pulse').evaluate(node => getComputedStyle(node, '::before').animationName), 'none');
    }
    await page.locator('.chat-more-entry').click();
    assert.equal(await page.locator('#mirror-btn, #mirror-sheet').count(), 0, 'No duplicate execution page or menu entry');
    assert.equal(await page.locator('#chat-actions-menu > button:not([hidden])').count(), 2);
    if (width === 390) await page.screenshot({path:path.join(out, width + '-' + theme + '-menu.png')});
    await page.keyboard.press('Escape');
    assert.equal(await page.evaluate(() => document.activeElement.matches('.chat-more-entry')), true);
    results.push({ width, theme, bounds });
  }
  await page.setViewportSize({ width: 390, height: 844 });
  await page.evaluate(() => lingerMobileApplyTheme('light'));
  const stop = page.locator('#stop-btn');
  const disclosure = await page.locator('#turn-live .turn-live-head').getAttribute('aria-expanded');
  const defaultBounds = await stop.boundingBox();
  if (!baseline) await stop.evaluate(node => { window.__stopIcon = node.querySelector('.stop-action-icon'); });
  await stop.focus();
  await page.keyboard.press('Enter');
  assert.equal(await stop.textContent(), '确认停止？');
  const confirmBounds = await stop.boundingBox();
  await page.screenshot({ path: path.join(out, '390-confirm.png') });
  host.emitState();
  host.emitMirror([...rows.slice(0, 2), { ...rows[2], facet: { ...rows[2].facet, output: 'PASS 运行状态\nPASS 停止确认\nPASS 新一帧镜像更新' } }]);
  await wait(100);
  assert.equal(await stop.textContent(), '确认停止？');
  assert.equal(await stop.evaluate(node => node === document.activeElement), true);
  assert.equal(await page.locator('#turn-live .turn-live-head').getAttribute('aria-expanded'), disclosure);
  if (baseline) return;
  assert.equal(confirmBounds.x + confirmBounds.width, defaultBounds.x + defaultBounds.width, 'Confirmation keeps the same trailing edge');
  assert.equal(confirmBounds.height, defaultBounds.height, 'Confirmation keeps the same row height');
  await wait(160);
  assert.ok(await stop.locator('.stop-action-label').evaluate(contrast) >= 4.5, 'Confirmation text remains readable');
  assert.equal(await stop.evaluate(node => node.querySelector('.stop-action-icon') === window.__stopIcon), true, 'Status updates retain the icon');
  await stop.click();
  await page.waitForFunction(() => document.getElementById('stop-btn').disabled);
  assert.equal(await stop.getAttribute('aria-busy'), 'true');
  await page.screenshot({ path: path.join(out, '390-pending.png') });
  await tap('#stop-btn');
  const stopDeadline = Date.now() + 3000;
  while (!stopRequests.length && Date.now() < stopDeadline) await wait(10);
  assert.equal(stopRequests.length, 1, 'Pending stop never duplicates the request');
  assert.equal(stopRequests[0].sessionId, host.sid);
  await heldStops.shift().fulfill({ status: 502, contentType: 'application/json', body: JSON.stringify({ ok: false, error: 'fixture stop failure' }) });
  await page.waitForFunction(() => !document.getElementById('stop-btn').disabled);
  assert.equal(await stop.textContent(), '停止');
  assert.equal(await stop.getAttribute('aria-busy'), 'false');
  assert.equal(await stop.evaluate(node => node.querySelector('.stop-action-icon') === window.__stopIcon), true);
  await page.waitForFunction(() => document.querySelector('.turn-live-feedback')?.textContent === '停止失败，可重试');
  assert.equal(await page.locator('.turn-live-feedback').getAttribute('title'), 'fixture stop failure');
  results.push('Stable stop position, icon and focus; confirmation, pending, duplicate prevention and inline failure retry');
  await page.keyboard.press('Escape');
  await wait(180);
  const longRows = [...rows.slice(0, 2), { ...rows[2], facet: { ...rows[2].facet, output: '真实执行日志，用于检查上翻与回到最新。\n'.repeat(60) } }];
  host.emitMirror(longRows);
  await page.waitForFunction(() => {
    const body = document.querySelector('#turn-live .turn-live-steps');
    return body && body.scrollHeight > body.clientHeight + 100;
  });
  await page.locator('#turn-live .turn-live-steps').evaluate(node => {
    node.dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: -200 })); node.scrollTop = 0;
  });
  const latest = page.locator('#turn-latest:not([hidden])');
  await latest.waitFor();
  assert.equal(await latest.getAttribute('aria-label'), '回到最新');
  assert.equal(await latest.textContent(), '', 'Latest is an icon with an accessible name');
  const latestBounds = await latest.evaluate(node => { const r = node.getBoundingClientRect(); return { width: r.width, height: r.height }; });
  assert.ok(latestBounds.width >= 44 && latestBounds.height >= 44, JSON.stringify(latestBounds));
  await page.screenshot({ path: path.join(out, '390-latest-icon.png') });
  await latest.focus();
  await page.keyboard.press('Enter');
  await page.waitForFunction(() => {
    const body = document.querySelector('#turn-live .turn-live-steps');
    return document.getElementById('turn-latest').hidden && Math.abs(body.scrollHeight - body.clientHeight - body.scrollTop) < 2;
  });
  await page.locator('#turn-live[data-activity="header"]').waitFor();
  assert.equal(await marker.evaluate(node => getComputedStyle(node).animationName), 'none');
  assert.equal(await page.locator('#turn-live .activity-pulse').evaluate(node => getComputedStyle(node, '::before').animationName), 'turn-status-spin');
  await page.screenshot({ path: path.join(out, '390-running-marker-offscreen.png') });
  results.push('A single active step and an accessible 44px latest icon restore execution following');
  assert.equal(await page.locator('#mirror-btn, #mirror-sheet, #mirror-toggle').count(), 0);
  await page.locator('#turn-live .turn-step').first().waitFor({ state: 'attached' });
  await page.emulateMedia({ reducedMotion: 'reduce' });
  assert.equal(await page.locator('#turn-live .activity-pulse').evaluate(node => getComputedStyle(node, '::before').animationName), 'none');
  await stop.click();
  assert.equal(await stop.textContent(), '确认停止？');
  await page.waitForFunction(() => document.getElementById('stop-btn').textContent === '停止', { timeout: 6000 });
  assert.equal(await stop.evaluate(node => node.querySelector('.stop-action-icon') === window.__stopIcon), true);
  results.push('Automatic mirror despite a legacy off preference, reduced motion and confirmation expiry');
  await page.emulateMedia({ reducedMotion: 'no-preference' });
  const logs = page.locator('#turn-live .turn-live-steps');
  await page.waitForFunction(() => document.querySelector('#turn-live [data-step-id="command"] .linger-format-output')?.textContent.includes('真实执行日志'));
  const logOffset = node => node.querySelector('[data-step-id="command"] .linger-format-output').getBoundingClientRect().top - node.getBoundingClientRect().top;
  await logs.evaluate(node => {
    node.dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: -200 }));
    const output = node.querySelector('[data-step-id="command"] .linger-format-output');
    node.scrollTop += output.getBoundingClientRect().top - node.getBoundingClientRect().top + 60;
  });
  const topBeforeStop = await logs.evaluate(logOffset);
  await stop.click(); await stop.click();
  const successDeadline = Date.now() + 3000;
  while (!heldStops.length && Date.now() < successDeadline) await wait(10);
  assert.equal(heldStops.length, 1);
  await heldStops.shift().fulfill({ contentType: 'application/json', body: '{"ok":true}' });
  await page.locator('#turn-live[data-activity="stopped"]').waitFor();
  assert.equal(await page.locator('#chat-screen').evaluate(node => node.hidden), false);
  assert.equal(await stop.evaluate(node => node.hidden), true);
  const topAfterStop = await logs.evaluate(logOffset);
  assert.ok(Math.abs(topAfterStop - topBeforeStop) <= 1, 'Stopping preserves the log reading position: ' + topBeforeStop + ' → ' + topAfterStop);
  assert.match(await logs.textContent(), /真实执行日志/);
  await page.screenshot({ path: path.join(out, '390-stopped.png') });
  results.push('A confirmed stop stays in chat and preserves the open log and its reading position');
  const archive = await page.waitForResponse(response => new URL(response.url()).pathname === '/api/mirror/archive');
  await archive.finished();
  await tap('#back-btn');
  await page.locator('#list-screen:not([hidden])').waitFor();
  host.emitMirror([]);
  await page.evaluate(() => localStorage.clear());
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.locator('.session-item[data-session-id="' + host.sid + '"]').waitFor();
  await tap('.session-item[data-session-id="' + host.sid + '"]');
  await page.locator('#turn-live.status-only:not([hidden])').waitFor();
  assert.equal(await page.locator('#turn-live .turn-step').count(), 0);
  await page.screenshot({ path: path.join(out, '390-empty.png') });
  host.emitMirror(rows);
  await page.locator('#turn-live .turn-step').first().waitFor({ state: 'attached' });
  results.push('Execution stays in chat and replaces the empty runtime header when records arrive');
  assert.deepEqual(host.errors, []);
  console.log(JSON.stringify({ ok: true, engine, cases: results.length, out }));
})().catch(error => { console.error(error.stack); process.exitCode = 1; }).finally(async () => {
  for (const route of heldStops) await route.abort().catch(() => {});
  if (browser) await browser.close();
  if (motionVideo) fs.copyFileSync(await motionVideo.path(), path.join(out, 'loading-motion.webm'));
  host.releaseViews(); host.releaseSends(); host.releaseImages();
  for (const stream of host.streams) stream.end();
  host.server.closeAllConnections();
  await new Promise(resolve => host.server.close(resolve));
  fs.mkdirSync(out, { recursive: true });
  fs.writeFileSync(path.join(out, 'result.json'), JSON.stringify({ ok: !process.exitCode, engine, results, errors: host.errors }, null, 2));
});
