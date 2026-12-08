// Real phone assets, isolated backend, physical touch clicks and scrolls.
// node tools/mobile-interaction-layout-smoke.cjs [screenshot-directory]
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const out = process.argv[2] && path.resolve(process.argv[2]);
if (out) fs.mkdirSync(out, { recursive: true });
const pause = ms => new Promise(resolve => setTimeout(resolve, ms));

(async () => {
  const mock = spawn(process.execPath, [path.join(__dirname, 'mobile-ui-mock.cjs')], {
    env: { ...process.env, LINGER_MOBILE_MOCK_PORT: '0' }, windowsHide: true,
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  let browser;
  const errors = [], results = [];
  try {
    const origin = await new Promise((resolve, reject) => {
      let log = '';
      const timer = setTimeout(() => reject(Error('Mock did not start: ' + log)), 10000);
      mock.once('error', reject);
      mock.once('exit', code => reject(Error('Mock exited: ' + code + ' ' + log)));
      mock.stderr.on('data', b => { log += b; });
      mock.stdout.on('data', b => {
        log += b;
        const match = log.match(/http:\/\/127\.0\.0\.1:\d+/);
        if (match) { clearTimeout(timer); resolve(match[0]); }
      });
    });
    const post = (route, body) => fetch(origin + route, {
      method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body),
    }).then(r => r.json());
    const commands = () => fetch(origin + '/mock/quick').then(r => r.json());
    await post('/mock/quick', { pending: false, mode: 'ok', updatedAt: 10,
      commands: [{ id: 'c_1', text: '审查这段代码' }, { id: 'c_2', text: '运行回归测试' }] });
    browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
      headless: true, args: ['--no-first-run', '--disable-gpu'] });
    const page = await browser.newPage();
    page.setDefaultTimeout(8000);
    page.on('pageerror', e => errors.push(e.message));
    const size = async (width, height) => {
      await page.setViewport({ width, height, isMobile: true, hasTouch: true });
      await page.waitForFunction(h => document.getElementById('app')?.clientHeight <= h, {}, height);
      await page.evaluate(() => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r))));
    };
    const bounds = selector => page.$eval(selector, el => {
      const r = el.getBoundingClientRect(), vv = visualViewport;
      const hit = document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2);
      return { x: r.x + r.width / 2, y: r.y + r.height / 2, top: r.top, bottom: r.bottom,
        reachable: !el.closest('[hidden]') && r.width > 0 && r.height > 0 && r.top >= vv.offsetTop
          && r.bottom <= vv.offsetTop + vv.height + 1 && !!hit && (hit === el || el.contains(hit)) };
    });
    const tap = async selector => {
      const r = await bounds(selector);
      assert.ok(r.reachable, selector + ' is visibly clickable: ' + JSON.stringify(r));
      await page.touchscreen.tap(r.x, r.y);
    };
    const text = async (selector, value) => page.$eval(selector, (el, value) => {
      el.value = value; el.dispatchEvent(new Event('input', { bubbles: true }));
    }, value);
    const shot = async label => { if (out) await page.screenshot({ path: path.join(out, label + '.png') }); };
    const checkPop = async (selector, close) => {
      const r = await bounds(selector);
      assert.ok(r.top >= 0, selector + ' stays below the viewport top');
      assert.ok((await bounds(close)).reachable, close + ' remains reachable');
    };
    const keyboard = async (height, top = 0) => {
      await page.evaluate(({ height, top }) => {
        Object.defineProperty(visualViewport, 'height', { configurable: true, get: () => height });
        Object.defineProperty(visualViewport, 'offsetTop', { configurable: true, get: () => top });
        lingerFitViewport(); visualViewport.dispatchEvent(new Event('resize'));
      }, { height, top });
      await page.evaluate(() => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r))));
    };
    const restoreKeyboard = async () => {
      await page.evaluate(() => {
        delete visualViewport.height; delete visualViewport.offsetTop;
        lingerFitViewport(); visualViewport.dispatchEvent(new Event('resize'));
      });
    };
    await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
    await page.goto(origin + '/#k=mock', { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('.session-item[data-session-id="s1"]');
    await tap('.session-item[data-session-id="s1"]');
    await page.waitForFunction(() => document.querySelectorAll('#messages .msg-assistant').length > 0);
    await tap('#cmd-btn'); await page.waitForSelector('.cmd-row');
    await tap('.cmd-row[data-id="c_1"] [data-act="edit"]');
    await page.waitForFunction(() => !document.getElementById('cmd-sheet').hidden && !document.getElementById('cmd-editor').hidden);
    assert.equal(await page.$eval('#cmd-text', e => e.value), '审查这段代码');
    await text('#cmd-text', '   ');
    assert.equal(await page.$eval('#cmd-save', e => e.disabled), true, 'A blank command cannot be saved');
    await page.$eval('#cmd-save', e => e.click());
    assert.equal(await page.$('.linger-notice'), null);
    await text('#cmd-text', '已编辑的原指令'); await tap('#cmd-save');
    await page.waitForFunction(() => document.querySelector('.cmd-row[data-id="c_1"] .cmd-send')?.textContent === '已编辑的原指令');
    assert.equal((await commands()).commands.length, 2, 'Edit updates the original instead of inserting a duplicate');
    assert.ok((await bounds('#cmd-close')).reachable, 'Save does not close the sheet');
    await tap('.cmd-row[data-id="c_1"] [data-act="del"]');
    assert.ok((await bounds('[data-act="confirm-del"]')).reachable, 'Delete confirmation survives synchronous redraw');
    await tap('[data-act="cancel-del"]');
    assert.ok((await bounds('.cmd-row[data-id="c_1"] [data-act="edit"]')).reachable, 'Cancel confirmation stays open');
    await tap('.cmd-row[data-id="c_1"] [data-act="del"]'); await tap('[data-act="confirm-del"]');
    await page.waitForFunction(() => !document.querySelector('.cmd-row[data-id="c_1"]'));
    assert.deepEqual((await commands()).commands.map(c => c.id), ['c_2']);
    await shot('command-edited-and-deleted');
    await tap('#cmd-close');

    for (const [width, height] of [[320, 568], [390, 420], [844, 390]]) {
      await size(width, height);
      await page.evaluate(w => { document.documentElement.dataset.theme = w === 320 ? 'light' : 'dark'; }, width);
      await tap('#cmd-btn'); await page.waitForFunction(() => !document.getElementById('cmd-add').hidden);
      await tap('#cmd-add'); await text('#cmd-text', '窄屏新增指令 ' + width);
      await checkPop('#cmd-sheet', '#cmd-close');
      assert.ok((await bounds('#cmd-save')).reachable && (await bounds('#cmd-cancel')).reachable, 'Editor actions fit ' + width);
      await shot('command-editor-' + width + 'x' + height);
      if (width === 390) {
        await tap('#cmd-save');
        await page.waitForFunction(() => document.getElementById('cmd-editor').hidden);
        assert.ok((await commands()).commands.some(c => c.text === '窄屏新增指令 390'));
      } else {
        await tap('#cmd-cancel');
      }
      await tap('#cmd-close');
      results.push({ editor: [width, height], actionsReachable: true });
    }

    await size(390, 844);
    for (const [height, top] of [[420, 0], [320, 0], [320, 36]]) {
      await tap('#cmd-btn'); await page.waitForFunction(() => !document.getElementById('cmd-add').hidden);
      await tap('#cmd-add'); await keyboard(height, top);
      await checkPop('#cmd-sheet', '#cmd-close');
      assert.ok((await bounds('#cmd-save')).reachable && (await bounds('#cmd-cancel')).reachable, 'Keyboard editor actions fit');
      await shot('command-keyboard-' + height + '-' + top);
      await tap('#cmd-cancel'); await tap('#cmd-close'); await restoreKeyboard();
      await page.waitForFunction(() => !document.getElementById('model-peek').hidden);
      await tap('#model-peek'); await page.waitForSelector('#session-model-sheet:not([hidden])');
      await keyboard(height, top);
      await checkPop('#session-model-sheet', '#session-model-close');
      // Composer resizing must remeasure an already-open model popover.
      await text('#input', '多行草稿\n'.repeat(15)); await pause(80);
      await checkPop('#session-model-sheet', '#session-model-close');
      await shot('model-keyboard-' + height + '-' + top);
      await tap('#session-model-close'); await restoreKeyboard(); await text('#input', '');
      results.push({ visualViewport: [height, top], layoutHeight: 844, popoversReachable: true });
    }

    await tap('#back-btn'); await page.waitForSelector('#list-screen:not([hidden])');
    await page.$eval('#status-filter [data-status="all"]', el => el.click());
    await page.$$eval('#session-list .group-head.collapsed .group-toggle', toggles => toggles.forEach(el => el.click()));
    await page.waitForSelector('.session-item[data-session-id="s3"]');
    await page.evaluate(() => Promise.allSettled(document.getElementById('session-list').getAnimations({ subtree: true })
      .filter(animation => animation.effect.getTiming().iterations !== Infinity).map(animation => animation.finished)));
    await tap('.session-item[data-session-id="s3"]'); await page.waitForSelector('#turn-live:not([hidden])');
    await tap('#mode-peek');
    assert.equal(await page.$eval('#mode-chips [data-mode="plan"]', el => el.disabled), true);
    await page.$eval('#mode-chips [data-mode="plan"]', el => el.click());
    assert.equal(await page.$('.linger-notice'), null, 'Generation already disables mode changes');
    await tap('#mode-collapse');
    let queued = 0;
    for (const count of [1, 3, 6, 12, 20]) {
      for (; queued < count; queued++) await post('/api/reply', { sessionId: 's3', text: '排队消息 ' + (queued + 1), queue: true });
      await page.waitForFunction(n => document.querySelectorAll('.outbox-item').length === n, {}, count);
      if (count === 1) {
        await tap('.outbox-item .outbox-remove');
        await text('.outbox-edit textarea', ' ');
        assert.equal(await page.$eval('.outbox-edit .outbox-save', el => el.disabled), true);
        await page.$eval('.outbox-edit .outbox-save', el => el.click());
        assert.equal(await page.$('.linger-notice'), null, 'An empty queue edit needs no warning');
        await text('.outbox-edit textarea', '更新排队消息');
        assert.equal(await page.$eval('.outbox-edit .outbox-save', el => el.disabled), false);
        await tap('.outbox-edit .outbox-remove');
      }
      for (const height of [844, 420, 320]) {
        await size(390, height);
        assert.ok((await bounds('#input')).reachable && (await bounds('#send-btn')).reachable, 'Composer reachable with ' + count + ' queued at ' + height);
        results.push({ queued: count, height, composerReachable: true });
      }
    }
    await size(390, 844);
    const queueScrollable = await page.$eval('#outbox', e => e.scrollHeight > e.clientHeight);
    assert.ok(queueScrollable, 'Full queue scrolls independently');
    for (let attempt = 0; attempt < 8; attempt++) {
      if (await page.$eval('#outbox', e => e.scrollTop + e.clientHeight >= e.scrollHeight - 2)) break;
      const r = await page.$eval('#outbox', e => { const r = e.getBoundingClientRect(); return { x: r.right - 7, y: r.bottom - 15, distance: Math.min(170, r.height - 30) }; });
      await page.touchscreen.touchStart(r.x, r.y);
      for (let step = 1; step <= 10; step++) { await page.touchscreen.touchMove(r.x, r.y - r.distance * step / 10); await pause(15); }
      await page.touchscreen.touchEnd();
    }
    assert.ok((await bounds('#outbox .outbox-item:last-child .outbox-remove:last-child')).reachable, 'Last queued message can be withdrawn after touch scrolling');
    await shot('queue-20-scrolled');
    await tap('#outbox .outbox-item:last-child .outbox-remove:last-child');
    await page.waitForFunction(() => document.querySelectorAll('.outbox-item').length === 19);
    await keyboard(320); await text('#input', '多行排队草稿\n'.repeat(15));
    await shot('queue-keyboard-long-draft');
    const longComposer = { input: await bounds('#input'), send: await bounds('#send-btn'),
      regions: await page.$$eval('#chat-screen > *', nodes => nodes.filter(n => !n.hidden).map(n => ({
        id: n.id || n.className, rect: n.getBoundingClientRect().toJSON(), flex: getComputedStyle(n).flex,
      }))) };
    assert.ok(longComposer.input.reachable && longComposer.send.reachable,
      'Long composer remains reachable with keyboard and 19 queued: ' + JSON.stringify(longComposer));
    await tap('#mode-peek');
    await tap('#cmd-btn'); await page.waitForFunction(() => !document.getElementById('cmd-add').hidden);
    await tap('#cmd-add');
    await checkPop('#cmd-sheet', '#cmd-close');
    assert.ok((await bounds('#cmd-save')).reachable, 'Editor can float above an expanded multi-line composer');
    await shot('command-keyboard-expanded-composer');
    await tap('#cmd-cancel'); await tap('#cmd-close');
    await restoreKeyboard();
    assert.deepEqual(errors, [], 'No page errors');
    if (out) fs.writeFileSync(path.join(out, 'results.json'), JSON.stringify({ results, errors }, null, 2));
    console.log('Mobile interaction/layout passed: edit/delete without dismissal, original ID preserved, short editors, keyboard offsets, model resize, 1/3/6/12/20 queued, touch-scroll withdrawal, long draft.');
  } finally {
    if (browser) await browser.close();
    mock.kill();
  }
})().catch(e => { console.error(e); process.exitCode = 1; });
