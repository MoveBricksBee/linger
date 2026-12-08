// Real phone assets: no decorative wait after data/ACK, keyboard focus and
// interrupted panel motion inspected at 10% speed. All requests use a private mock.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const runtime = require('./decision-test-runtime.cjs');
const puppeteer = runtime.puppeteer();
const out = process.argv[2] && path.resolve(process.argv[2]);
if (out) fs.mkdirSync(out, { recursive: true });

(async () => {
  const mock = spawn(process.execPath, [path.join(__dirname, 'mobile-ui-mock.cjs')], {
    env: { ...process.env, LINGER_MOBILE_MOCK_PORT: '0' }, windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'],
  });
  let browser;
  try {
    const origin = await new Promise((resolve, reject) => {
      let log = ''; const timer = setTimeout(() => reject(Error('Mock startup: ' + log)), 10000);
      mock.once('error', reject); mock.stderr.on('data', b => { log += b; });
      mock.stdout.on('data', b => { log += b; const match = log.match(/http:\/\/127\.0\.0\.1:\d+/);
        if (match) { clearTimeout(timer); resolve(match[0]); } });
    });
    browser = await puppeteer.launch({ executablePath: runtime.browserPath(), windowsHide: true,
      headless: true, args: ['--no-first-run', '--disable-gpu'] });
    const page = await browser.newPage(), errors = [];
    page.setDefaultTimeout(8000); page.on('pageerror', e => errors.push(e.message));
    await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
    await page.evaluateOnNewDocument(() => {
      const Native = window.EventSource;
      window.EventSource = class extends Native {
        constructor(...args) { super(...args); this.addEventListener('state', () => {
          if (window.__firstStateAt == null) window.__firstStateAt = performance.now();
        }); }
      };
      const observer = new MutationObserver(() => {
        if (window.__firstStateAt != null && document.querySelector('#session-list .session-item')) {
          window.__rowsAfterStateMs = performance.now() - window.__firstStateAt; observer.disconnect();
        }
      });
      observer.observe(document, { subtree: true, childList: true });
    });
    await page.goto(origin + '/#k=mock', { waitUntil: 'networkidle2' });
    await page.waitForSelector('.session-item[data-session-id="s1"]');
    const paintMs = await page.evaluate(() => __rowsAfterStateMs);
    assert.ok(paintMs >= 0 && paintMs < 500, 'Received list data paints immediately, without a 900ms loader: ' + paintMs);
    const theme = value => page.evaluate(value => lingerMobileApplyTheme(value), value);
    const selectPalette = value => page.evaluate(value => lingerMobileAppearance.selectPalette(value), value);
    const palettes = ['classic', 'celadon', 'amber', 'mulberry'];
    const appearances = ['light', 'dark'];
    const controlRadius = '6px';
    for (const palette of palettes) {
      await selectPalette(palette);
      for (const appearance of appearances) {
        await theme(appearance);
        const indicator = await page.$eval('#status-filter .linger-filter-indicator', el =>
          getComputedStyle(el, '::after').borderRadius);
        const label = await page.$eval('#status-filter .status-chip.on .status-chip-content', el =>
          getComputedStyle(el).borderRadius);
        assert.equal(indicator, controlRadius, 'Moving status indicator in ' + palette + ' ' + appearance);
        assert.equal(label, controlRadius, 'Status label in ' + palette + ' ' + appearance);
        if (palette === 'classic') {
          const listBackground = await page.$eval('#list-screen', el => getComputedStyle(el).backgroundColor);
          const groupBackgrounds = await page.$$eval('#session-list :is(.group-head, .group-head-content)',
            elements => elements.map(el => getComputedStyle(el).backgroundColor));
          assert.ok(groupBackgrounds.length && groupBackgrounds.every(color => color === listBackground),
            'Classic ' + appearance + ' group headers blend into the session list');
        }
        if (out) await page.screenshot({ path: path.join(out, palette + '-' + appearance + '-list.png') });
      }
    }
    const tap = async selector => {
      const point = await page.waitForFunction(selector => {
        const el = document.querySelector(selector); if (!el || el.disabled) return false;
        const r = el.getBoundingClientRect(), x = r.x + r.width / 2, y = r.y + r.height / 2;
        const hit = document.elementFromPoint(x, y);
        return r.width && r.height && (hit === el || el.contains(hit)) ? { x, y } : false;
      }, {}, selector);
      const p = await point.jsonValue(); await point.dispose(); await page.touchscreen.tap(p.x, p.y);
    };
    const draft = value => page.$eval('#input', (el, value) => { el.value = value; el.dispatchEvent(new Event('input', { bubbles: true })); }, value);
    await tap('.session-item[data-session-id="s1"]');
    await page.waitForFunction(() => !document.getElementById('chat-screen').hidden && document.getElementById('flight-overlay').hidden);
    let held, requestSeen;
    const seen = new Promise(resolve => { requestSeen = resolve; });
    await page.setRequestInterception(true);
    page.on('request', req => {
      if (new URL(req.url()).pathname === '/api/reply' && req.method() === 'POST' && !held) {
        held = req; requestSeen(); return;
      }
      req.continue();
    });
    await draft('本机交互验收');
    const draftSurvivesTheme = await page.$eval('#input', input => {
      lingerMobileAppearance.selectPalette('amber');
      lingerMobileApplyTheme('light');
      return input === document.getElementById('input') && input.value === '本机交互验收'
        && document.documentElement.dataset.palette === 'amber';
    });
    assert.equal(draftSurvivesTheme, true, 'Switching appearance keeps the live composer and draft');
    const checkControlCorners = async selector => {
      const controls = await page.$$eval(selector,
        elements => elements.map(el => ({ label: el.id || el.className, radius: getComputedStyle(el).borderRadius })));
      assert.ok(controls.length && controls.every(control => control.radius === controlRadius),
        'Expected shared control corners: ' + JSON.stringify(controls));
    };
    for (const palette of palettes) {
      await selectPalette(palette);
      for (const appearance of appearances) {
        await theme(appearance);
        await checkControlCorners('.composer-bar :is(.attach-btn, .mode-peek, .send-btn), #compose-send, .followup-edit, .theme-options .status-chip');
        const [attach, mode] = await page.evaluate(() => ['attach-btn', 'mode-peek']
          .map(id => getComputedStyle(document.getElementById(id)).backgroundColor));
        assert.equal(attach, mode, 'Attachment and mode buttons share the same surface');
        assert.notEqual(attach, 'rgba(0, 0, 0, 0)', 'The attachment button has the shared tinted background');
        if (out) await page.screenshot({ path: path.join(out, palette + '-' + appearance + '-chat.png') });
      }
    }
    await selectPalette('classic');
    await tap('#send-btn'); await seen;
    assert.equal(await page.$eval('#send-btn', el => el.disabled && el.getAttribute('aria-busy') === 'true'), true);
    for (const palette of palettes) {
      await selectPalette(palette);
      for (const appearance of appearances) {
        await theme(appearance);
        await checkControlCorners('#send-btn[data-send-progress="sending"]');
      }
    }
    await selectPalette('classic');
    const pendingStyle = await page.$eval('#send-btn', el => ({
      radius: getComputedStyle(el).borderRadius,
      ink: getComputedStyle(el.querySelector('.spinner')).color,
    }));
    assert.deepEqual(pendingStyle, { radius: controlRadius, ink: 'rgb(20, 20, 20)' },
      'Classic dark uses the shared pending radius and keeps a dark progress ring on its pale fill');
    assert.equal(await page.$eval('#flight-overlay', el => el.hidden), true, 'Sending keeps the conversation visible; progress stays on the send control');
    const released = Date.now(); await held.continue();
    await page.waitForFunction(() => document.getElementById('input').value === '');
    await draft('下一条草稿');
    await page.waitForFunction(() => !document.getElementById('send-btn').disabled);
    const readyAfterAckMs = Date.now() - released;
    assert.ok(readyAfterAckMs < 500, 'Acknowledged sends release the composer without a cosmetic hold: ' + readyAfterAckMs);
    await tap('#back-btn');

    await tap('#mobile-account-entry');
    await page.waitForSelector('#mobile-account-panel[open]');
    await page.$eval('#mobile-account-panel', el => Promise.allSettled(el.getAnimations().map(animation => animation.finished)));
    await tap('#theme-btn');
    await page.waitForFunction(() => !document.getElementById('theme-sheet').hidden);
    assert.equal(await page.evaluate(() => document.activeElement.id), 'account-menu-back');
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => document.getElementById('theme-sheet').hidden);
    assert.equal(await page.evaluate(() => document.activeElement.id), 'theme-btn');
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => document.activeElement.id === 'mobile-account-entry');

    await tap('.group-add');
    await page.$eval('#compose-sheet', el => el.getAnimations({ subtree: true }).forEach(a => { a.playbackRate = .1; }));
    const slow = await page.$eval('#compose-sheet', el => ({ state: el.dataset.panelState, opacity: getComputedStyle(el).opacity,
      animations: el.getAnimations({ subtree: true }).map(a => ({ playbackRate: a.playbackRate, duration: a.effect.getTiming().duration })) }));
    assert.equal(slow.state, 'opening'); assert.ok(slow.animations.length && slow.animations.every(a => a.playbackRate === .1));
    slow.samples = [];
    for (const index of [1, 2, 3]) {
      await new Promise(resolve => setTimeout(resolve, 180));
      slow.samples.push(await page.$eval('#compose-sheet', el => ({ opacity: Number(getComputedStyle(el.querySelector('.sheet-head')).opacity),
        rootOpacity: Number(getComputedStyle(el).opacity),
        y: new DOMMatrix(getComputedStyle(el.querySelector('.sheet-head')).transform).m42, hidden: el.hidden })));
      if (out) await page.screenshot({ path: path.join(out, 'panel-10-percent-speed-' + index + '.png') });
    }
    assert.ok(slow.samples.every((sample, i) => !sample.hidden && sample.rootOpacity === 1 && sample.y >= 0 && sample.y <= 18.1
      && (!i || sample.opacity >= slow.samples[i - 1].opacity)), '10% replay remains bounded and progresses without a reset');
    await page.keyboard.press('Escape');
    await tap('.group-add');
    await page.waitForFunction(() => document.getElementById('compose-sheet').dataset.panelState === 'open');
    assert.equal(await page.$eval('#compose-sheet', el => el.hidden || el.inert), false, 'A rapid close/reopen is owned by the latest action');
    await page.keyboard.press('Escape'); await page.waitForFunction(() => document.getElementById('compose-sheet').hidden);
    await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
    await tap('.group-add');
    assert.equal(await page.$eval('#compose-sheet', el => el.dataset.panelState === 'open' && !el.getAnimations().length), true);
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => document.getElementById('compose-sheet').hidden);
    assert.equal(await page.$eval('#compose-sheet', el => el.hidden && !el.getAnimations().length), true);
    assert.deepEqual(errors, []);
    const result = { passed: true, paintMs, readyAfterAckMs, slowMotion: slow, errors };
    if (out) fs.writeFileSync(path.join(out, 'results.json'), JSON.stringify(result, null, 2));
    console.log(JSON.stringify(result));
  } finally { if (browser) await browser.close(); mock.kill(); }
})().catch(error => { console.error(error); process.exitCode = 1; });
