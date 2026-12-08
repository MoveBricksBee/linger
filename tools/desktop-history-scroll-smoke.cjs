// Shipped desktop Vue assets, real wheel input and isolated IPC. No native
// WebView resizing, real messages, or external clients are involved.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path');
const cp = require('node:child_process'), spawn = cp.spawn;
cp.spawn = (command, args, options) => spawn(command, args, { ...options, windowsHide: true });
require('node:module').syncBuiltinESMExports();
const runtime = require('./decision-test-runtime.cjs');
const puppeteer = runtime.puppeteer();
const fixture = fs.readFileSync(path.join(__dirname, 'desktop-input-smoke.cjs'), 'utf8');
const { server } = new Function('require', '__dirname', fixture.slice(0, fixture.indexOf('(async()=>{')) + '\nreturn {server};')(require, __dirname);
const output = path.resolve(__dirname, '../.linger-recon/desktop-history-scroll');
fs.mkdirSync(output, { recursive: true });
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
const jumpTop = '.linger-chat-jump[data-chat-edge="top"]';
const jumpBottom = '.linger-chat-jump[data-chat-edge="bottom"]';
const waitForJump = (page, edge) => page.waitForFunction(expected => {
  const controls = document.querySelector('.linger-chat-jumps');
  const buttons = controls?.querySelectorAll('button');
  return buttons?.length === 1 && (controls.inert ? null : buttons[0].dataset.chatEdge) === expected;
}, {}, edge);

(async () => {
  let browser;
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  try {
    browser = await puppeteer.launch({ executablePath: runtime.browserPath(), headless: true,
      args: ['--no-first-run', '--disable-gpu'] });
    const page = await browser.newPage(), errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.setViewport({ width: 1280, height: 820 });
    await page.setRequestInterception(true);
    page.on('request', request => {
      if (!request.url().includes('/assets/linger-chat-history.js')) return request.continue();
      // Fault/latency injection lives only in this browser-served fixture.
      const sourceRoot = process.env.LINGER_FRONTEND_ROOT || path.join(__dirname, '../frontend');
      let body = fs.readFileSync(path.join(sourceRoot, 'assets/linger-chat-history.js'), 'utf8')
        .replace('if (ticket !== generation || sessionId !== getSessionId()) return false;',
          'if(window.__historyDelay) await new Promise(r=>setTimeout(r,window.__historyDelay)); if (ticket !== generation || sessionId !== getSessionId()) return false;')
        .replace('await extend(all);', 'if(window.__historyFault) throw new Error("fixture page failure"); window.__pageLoads=(window.__pageLoads||0)+1; await extend(all);')
        .replace(/restore\(\);\r?\n        observe\(\);/, `restore();
          const row=anchor&&box.querySelector('[data-linger-message-id="'+CSS.escape(anchor.id)+'"]');
          (window.__anchorChecks||=[]).push(row?Math.abs(row.getBoundingClientRect().top-box.getBoundingClientRect().top-anchor.offset):null);
          observe();`);
      request.respond({ status: 200, contentType: 'text/javascript', body });
    });
    const count = () => page.$$eval('.linger-ui-msgs [data-linger-message-id]', rows => rows.length);
    const waitIdle = () => page.waitForFunction(() => document.querySelector('.linger-chat-history')?.getAttribute('aria-busy') === 'false');
    const wheelTop = async () => {
      const box = await page.$eval('.linger-ui-msgs', el => el.getBoundingClientRect().toJSON());
      await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
      await page.mouse.wheel({ deltaY: -100000 });
    };
    const snapshot = () => page.$eval('.linger-ui-msgs', box => {
      const top = box.getBoundingClientRect().top;
      const row = [...box.querySelectorAll('[data-linger-message-id]')].find(row => row.getBoundingClientRect().bottom > top);
      return { top: box.scrollTop, max: box.scrollHeight-box.clientHeight, id: row?.dataset.lingerMessageId, y: row?.getBoundingClientRect().top-top };
    });
    await page.goto('http://127.0.0.1:' + server.address().port, { waitUntil: 'networkidle2' });
    await page.waitForSelector('[data-linger-message-id="history-79"]');
    await waitForJump(page, null);
    assert.equal(await page.$eval('.linger-chat-history__status', el => getComputedStyle(el).position), 'absolute', 'Idle history status is available to assistive technology without a standing hint');
    assert.ok(!await page.$eval('.linger-chat-history', el => el.textContent.includes('向上滚动')));
    assert.equal(await page.$eval('.linger-chat-history__options', el => el.open), false);
    assert.equal(await page.$eval('.linger-chat-history__all', el => el.checkVisibility()), false, 'Load-all lives inside the closed disclosure');
    await page.evaluate(() => { __responses.get_state.settings.colorTheme = 'indigoCyan'; __responses.get_local_settings.colorTheme = 'indigoCyan'; __emitState(); });
    await sleep(1000);
    assert.equal(await count(), 5, 'Opening a session renders only its initial page');
    assert.equal(await page.evaluate(() => window.__pageLoads || 0), 0, 'Opening does not silently drain history');

    await page.evaluate(() => { window.__historyDelay = 250; });
    await wheelTop();
    await page.waitForSelector('.linger-chat-history[aria-busy="true"]');
    await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
    assert.equal(await page.$eval('.linger-chat-history__more', el => getComputedStyle(el, '::before').animationName), 'none', 'Loading respects reduced motion');
    await page.emulateMediaFeatures([]);
    await page.screenshot({ path: path.join(output, 'loading-dark.png') });
    await page.mouse.wheel({ deltaY: -400 });
    await page.mouse.wheel({ deltaY: -400 });
    await page.waitForFunction(() => document.querySelectorAll('.linger-ui-msgs [data-linger-message-id]').length === 25);
    await waitIdle();
    await waitForJump(page, 'top');
    await sleep(300);
    assert.equal(await page.evaluate(() => window.__pageLoads), 1, 'Burst input loads exactly one 20-message page');
    assert.ok((await page.evaluate(() => window.__anchorChecks)).every(delta => delta !== null && delta <= 1), 'Visible message remains within one pixel after prepend');
    await page.evaluate(() => { window.__historyDelay = 0; });
    const held = await snapshot();

    // A late image above the anchor grows by 190px. Keep the visible row fixed.
    await page.$eval('.linger-ui-msgs [data-linger-message-id]', row => {
      const image = new Image(); image.style.cssText = 'display:block;width:200px;height:190px';
      image.src = 'data:image/svg+xml,' + encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" width="200" height="190"><rect width="200" height="190" fill="#536dca"/></svg>');
      row.append(image);
    });
    await sleep(200);
    const resized = await snapshot();
    assert.equal(resized.id, held.id);
    assert.ok(Math.abs(resized.y-held.y) <= 1, 'Late media growth preserves the reading anchor');

    // Appending and streaming must not evict the page's leading message.
    await page.evaluate(() => {
      __responses.get_state.sessions[0].messages.push({ id: 'live-next', role: 'assistant', ts: Date.now(), body: 'New reply below the reader.\n'.repeat(20) });
      __emitState();
    });
    await page.waitForSelector('[data-linger-message-id="live-next"]');
    assert.equal(await count(), 26);
    assert.ok(await page.$('[data-linger-message-id="history-55"]'), 'Appending retains the loaded leading message');
    for (let i = 0; i < 4; i++) {
      await page.evaluate(() => { __responses.get_state.sessions[0].messages.at(-1).body += '\nStreaming content.'; __emitState(); });
      await sleep(35);
    }
    const streamed = await snapshot();
    assert.equal(streamed.id, held.id);
    assert.ok(Math.abs(streamed.y-held.y) <= 1, 'Live output leaves history reading in place');

    await page.evaluate(() => { window.__historyFault = true; });
    await wheelTop();
    await page.waitForFunction(() => document.querySelector('.linger-chat-history__label')?.textContent === '加载失败，重试');
    assert.equal(await count(), 26, 'Failed page leaves all verified messages intact');
    await page.screenshot({ path: path.join(output, 'retry-dark.png') });
    await page.evaluate(() => { window.__historyFault = false; });
    await page.click('.linger-chat-history__more');
    await page.waitForFunction(() => document.querySelectorAll('.linger-ui-msgs [data-linger-message-id]').length === 46);
    await waitIdle();

    // Cancel a pending old-session page before its deferred commit.
    await page.evaluate(() => { window.__historyDelay = 300; });
    await wheelTop();
    await page.waitForSelector('.linger-chat-history[aria-busy="true"]');
    await page.$eval('.linger-ui-sidebar__item[data-session-id="input-b"]', el => el.click());
    await sleep(400);
    assert.equal(await count(), 0, 'Old page cannot leak into the newly selected empty chat');
    await page.$eval('.linger-ui-sidebar__item[data-session-id="input-a"]', el => el.click());
    await page.waitForSelector('[data-linger-message-id="live-next"]');
    await sleep(1000);
    assert.equal(await count(), 5, 'Reopening resets the page and opens at the latest messages');
    await page.evaluate(() => { window.__historyDelay = 0; });

    // Exhaust history through wheel pagination, including the final short page.
    for (const target of [25, 45, 65, 81]) {
      await wheelTop();
      await page.waitForFunction(n => document.querySelectorAll('.linger-ui-msgs [data-linger-message-id]').length === n, {}, target);
      await waitIdle();
    }
    await wheelTop();
    await sleep(150);
    assert.match(await page.$eval('.linger-chat-history__status', el => el.textContent), /已到对话开头/);
    assert.equal(await page.$('.linger-chat-history__more'), null, 'End state removes paging controls');
    await page.screenshot({ path: path.join(output, 'beginning-dark.png') });
    await page.evaluate(() => { __responses.get_state.settings.colorTheme = 'daylight'; __responses.get_local_settings.colorTheme = 'daylight'; __emitState(); });
    await sleep(150);
    await page.screenshot({ path: path.join(output, 'beginning-light.png') });
    await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
    assert.equal(await page.$eval('.linger-chat-history__status', el => getComputedStyle(el, '::before').animationName), 'none');

    // Jumping back to latest resumes following future replies.
    await waitForJump(page, null);
    await page.mouse.wheel({ deltaY: 160 });
    await waitForJump(page, 'bottom');
    await page.focus(jumpBottom);
    await page.keyboard.press('Enter');
    await waitForJump(page, null);
    assert.equal(await page.evaluate(() => document.activeElement.id), 'linger-chat-messages');
    await page.evaluate(() => { __responses.get_state.sessions[0].messages.at(-1).body += '\nLatest follow check.\n'.repeat(20); __emitState(); });
    await page.waitForFunction(() => { const el = document.querySelector('.linger-ui-msgs'); return el.scrollHeight-el.clientHeight-el.scrollTop <= 2; });

    // A non-overflowing first page produces no scroll event. Wheel input must
    // still load the next page, then stop without draining all short messages.
    await page.evaluate(() => {
      const session = __responses.get_state.sessions[1];
      session.messages = Array.from({ length: 100 }, (_, i) => ({ id: 'short-' + i, role: 'assistant', ts: Date.now(), body: '短消息 ' + i }));
      __emitState();
    });
    await page.$eval('.linger-ui-sidebar__item[data-session-id="input-b"]', el => el.click());
    await page.waitForSelector('[data-linger-message-id="short-99"]');
    await sleep(1000);
    await page.$eval('.linger-ui-msgs [data-linger-message-id]', row => {
      const nested = document.createElement('div'); nested.id = 'nested-history-test';
      nested.style.cssText = 'overflow-y:auto;height:70px';
      nested.innerHTML = '<div style="height:400px">Nested code output</div>';
      row.append(nested); nested.scrollTop = 200;
    });
    const beforeNested = await page.evaluate(() => window.__pageLoads);
    const nestedBox = await page.$eval('#nested-history-test', el => el.getBoundingClientRect().toJSON());
    await page.mouse.move(nestedBox.x + nestedBox.width / 2, nestedBox.y + 30);
    await page.mouse.wheel({ deltaY: -40 });
    await sleep(150);
    assert.equal(await page.evaluate(() => window.__pageLoads), beforeNested, 'Nested code scrolling cannot trigger the outer pager');
    await page.$eval('#nested-history-test', el => el.remove());
    await wheelTop();
    await page.waitForFunction(() => document.querySelectorAll('.linger-ui-msgs [data-linger-message-id]').length === 25);
    await waitIdle();
    await sleep(250);
    assert.equal(await count(), 25, 'Short rows load just one page without a request cascade');
    await page.$eval('.linger-ui-msgs', el => { el.dispatchEvent(new Event('pointerdown')); el.scrollTop = 0; });
    await waitIdle();
    await page.focus('.linger-chat-history__more');
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => document.querySelectorAll('.linger-ui-msgs [data-linger-message-id]').length >= 45);
    for (const width of [980, 1280, 1920]) {
      await page.setViewport({ width, height: 820 });
      assert.ok(await page.$eval('.linger-chat-history', el => el.scrollWidth <= el.clientWidth + 1), 'History controls fit at ' + width + 'px');
    }
    await page.focus('.linger-chat-history__options > summary');
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => document.querySelector('.linger-chat-history__options').open);
    await page.keyboard.press('Escape');
    assert.equal(await page.evaluate(() => document.activeElement.matches('.linger-chat-history__options > summary')), true);
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => document.querySelector('.linger-chat-history__options')?.open && !document.querySelector('.linger-chat-history__all').disabled);
    await page.keyboard.press('Tab');
    assert.equal(await page.evaluate(() => document.activeElement.matches('.linger-chat-history__all')), true);
    // Tab can scroll the disclosure into view and queue a history page.
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    await waitIdle();
    await page.$eval('.linger-chat-history__all', button => button.focus({ preventScroll: true }));
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => document.querySelectorAll('.linger-ui-msgs [data-linger-message-id]').length === 100);
    await waitIdle();
    assert.equal(await page.$('.linger-chat-history__options'), null, 'Load-all completes through the secondary action');
    assert.notEqual(await page.$eval('.linger-chat-history__status', el => getComputedStyle(el).position), 'absolute', 'End-of-history boundary becomes visible');

    // Real wallpaper mode, with a controlled bright background for legibility.
    const preview = await browser.newPage();
    preview.on('pageerror',error=>errors.push(error.message));
    await preview.setViewport({width:1280,height:820});
    await preview.goto('http://127.0.0.1:'+server.address().port,{waitUntil:'domcontentloaded'});
    await preview.waitForSelector('.linger-chat-history__actions');
    await preview.evaluate(()=>{
      const canvas=document.createElement('canvas');canvas.width=canvas.height=64;
      const ctx=canvas.getContext('2d'), gradient=ctx.createLinearGradient(0,0,64,64);
      gradient.addColorStop(0,'#b8d5ee');gradient.addColorStop(1,'#6c8ba5');ctx.fillStyle=gradient;ctx.fillRect(0,0,64,64);
      for(const settings of [__responses.get_state.settings,__responses.get_local_settings]) {
        Object.assign(settings,{colorTheme:'indigoCyan',messageBackgroundPreset:'custom',messageBackgroundCustom:canvas.toDataURL(),messageBackgroundOpacity:100});
      }
      __emitState();
    });
    await preview.waitForSelector('.linger-has-background');
    await preview.$eval('.linger-ui-msgs',el=>{el.scrollTop=0;});
    await preview.mouse.move(0,0);
    const backgrounds=await preview.evaluate(()=>({
      group:getComputedStyle(document.querySelector('.linger-chat-history__actions')).backgroundColor,
      button:getComputedStyle(document.querySelector('.linger-chat-history__more')).backgroundColor,
      toggle:getComputedStyle(document.querySelector('.linger-chat-history__options > summary')).backgroundColor
    }));
    assert.notEqual(backgrounds.group,'rgba(0, 0, 0, 0)');
    assert.equal(backgrounds.button,'rgba(0, 0, 0, 0)');
    assert.equal(backgrounds.toggle,'rgba(0, 0, 0, 0)','The two actions share one reading surface');
    await preview.screenshot({path:path.join(output,'ready-background.png')});
    await preview.click('.linger-chat-history__options > summary');
    await preview.screenshot({path:path.join(output,'options-background.png')});
    await preview.keyboard.press('Escape');
    for(const theme of ['daylight','blackGold']) {
      await preview.evaluate(theme=>{__responses.get_state.settings.colorTheme=theme;__responses.get_local_settings.colorTheme=theme;__emitState();},theme);
      await preview.screenshot({path:path.join(output,'ready-background-'+theme+'.png')});
    }

    assert.ok(await preview.$('.linger-chat-history__more'), 'Earlier pages are still available');
    await waitForJump(preview, null);
    await preview.focus('.linger-ui-msgs');
    await preview.$eval('.linger-ui-msgs', box => {
      box.addEventListener('scrollend', () => { window.__pageDownSettled = true; }, { once: true });
    });
    await preview.keyboard.press('PageDown');
    await waitForJump(preview, 'bottom');
    await preview.waitForFunction(() => window.__pageDownSettled);
    const initialX = await preview.$eval(jumpBottom, button => button.getBoundingClientRect().x);
    const viewport = await preview.$eval('.linger-ui-msgs', box => box.getBoundingClientRect().toJSON());
    await preview.mouse.move(viewport.x + viewport.width / 2, viewport.y + viewport.height / 2);
    await preview.mouse.wheel({ deltaY: -100 });
    await waitForJump(preview, 'top');
    assert.equal(await preview.$eval(jumpTop, button => button.getBoundingClientRect().x), initialX,
      'Reversing direction keeps the one button in the same position');
    await preview.waitForFunction(() => getComputedStyle(document.querySelector('.linger-chat-jumps')).opacity === '1');
    await preview.screenshot({ path: path.join(output, 'jump-controls.png') });
    await preview.$eval(jumpTop, button => button.addEventListener('click', () => {
      const box = document.getElementById(button.getAttribute('aria-controls'));
      // Deliver another upward wheel event while the older page is loading.
      box.dispatchEvent(new WheelEvent('wheel', { deltaY: -40, bubbles: true }));
    }, { once: true }));
    await preview.click(jumpTop);
    await preview.waitForFunction(() => {
      const box = document.querySelector('.linger-ui-msgs');
      return box.scrollTop <= 1 && box.querySelector('[data-linger-message-id]')?.dataset.lingerMessageId === 'history-0';
    });
    await waitForJump(preview, null);

    const nearLatest = async () => {
      await preview.waitForFunction(() => !document.querySelector('.linger-chat-jump').hasAttribute('aria-busy'));
      await preview.$eval('.linger-ui-msgs', box => new Promise(resolve => {
        box.addEventListener('scrollend', () => resolve(), { once: true });
        box.scrollTop = box.scrollHeight - box.clientHeight - 300;
      }));
      await preview.mouse.move(viewport.x + viewport.width / 2, viewport.y + viewport.height / 2);
      await preview.mouse.wheel({ deltaY: 80 });
      await waitForJump(preview, 'bottom');
      return preview.$eval('.linger-ui-msgs', box => ({ start: box.scrollTop, end: box.scrollHeight - box.clientHeight }));
    };
    const { start, end } = await nearLatest();
    await preview.evaluate(() => {
      const box = document.querySelector('.linger-ui-msgs');
      window.__jumpSamples = [];
      box.addEventListener('scroll', () => window.__jumpSamples.push(box.scrollTop), { passive: true });
    });
    await preview.click(jumpBottom);
    await waitForJump(preview, null);
    assert.ok((await preview.evaluate(() => window.__jumpSamples)).some(top => top > start + 4 && top < end - 4),
      'A nearby jump travels through intermediate scroll positions');

    await nearLatest();
    await preview.$eval(jumpBottom, button => button.click());
    // A trackpad can keep delivering wheel events to the transcript after the click.
    await preview.mouse.wheel({ deltaY: 20 });
    await preview.mouse.wheel({ deltaY: 12 });
    await preview.waitForFunction(() => {
      const box = document.querySelector('.linger-ui-msgs');
      return box.scrollHeight - box.clientHeight - box.scrollTop <= 2;
    }, { timeout: 1500 });
    await waitForJump(preview, null);

    await nearLatest();
    const interruptedAt = await preview.evaluate(() => new Promise(resolve => {
      const box = document.querySelector('.linger-ui-msgs');
      document.querySelector('[data-chat-edge="bottom"]').click();
      requestAnimationFrame(() => {
        box.dispatchEvent(new WheelEvent('wheel', { deltaY: -40 }));
        resolve(box.scrollTop);
      });
    }));
    await sleep(260);
    assert.ok(Math.abs(await preview.$eval('.linger-ui-msgs', box => box.scrollTop) - interruptedAt) <= 1,
      'A wheel gesture interrupts a jump without pulling the reader to the edge');
    assert.deepEqual(errors, []);
    fs.writeFileSync(path.join(output, 'results.json'), JSON.stringify({ ok: true, anchorErrors: await page.evaluate(() => window.__anchorChecks), pages: await page.evaluate(() => window.__pageLoads) }, null, 2));
    console.log('PASS: jump controls during momentum, nearby glide and interruption, first/latest messages, paging, anchors, session cancellation, themes and keyboard.');
  } catch (error) {
    const page = browser && (await browser.pages()).at(-1);
    if (page) {
      await page.screenshot({ path: path.join(output, 'failure.png') }).catch(() => {});
      console.error(await page.evaluate(() => ({ count: document.querySelectorAll('.linger-ui-msgs [data-linger-message-id]').length, pager: document.querySelector('.linger-chat-history')?.outerHTML, anchorChecks: window.__anchorChecks, loads: window.__pageLoads })));
    }
    throw error;
  } finally {
    const child = browser?.process();
    try { await browser?.close(); }
    finally {
      for (const stream of child?.stdio ?? []) stream?.destroy();
      server.closeAllConnections();
      await new Promise(resolve => server.close(resolve));
    }
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
