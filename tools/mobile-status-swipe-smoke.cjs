// Isolated real-touch coverage for status paging and its existing row actions.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const puppeteer = require(path.join(require('node:os').tmpdir(), 'linger-mobile-probe/node_modules/puppeteer-core'));
const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
const out = path.resolve(process.argv[2] || 'output/status-list-swipe');
fs.mkdirSync(out, { recursive: true });

(async () => {
  const mock = spawn(process.execPath, [path.join(__dirname, 'mobile-ui-mock.cjs')], {
    windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'],
    env: { ...process.env, LINGER_MOBILE_MOCK_PORT: '0', LINGER_MOBILE_NAVIGATION_FIXTURE: '1' },
  });
  let browser;
  try {
    const origin = await new Promise((resolve, reject) => {
      let log = '';
      const timer = setTimeout(() => reject(Error(log || 'Mock startup timed out')), 10000);
      mock.once('error', error => { clearTimeout(timer); reject(error); });
      mock.stderr.on('data', chunk => { log += chunk; });
      mock.stdout.on('data', chunk => {
        log += chunk;
        const match = log.match(/http:\/\/127\.0\.0\.1:\d+/);
        if (match) { clearTimeout(timer); resolve(match[0]); }
      });
    });
    browser = await puppeteer.launch({
      executablePath: process.env.CHROME_PATH || 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
      windowsHide: true, headless: true,
      args: ['--no-first-run', '--disable-features=OverscrollHistoryNavigation'],
    });
    const page = await browser.newPage(), errors = [], requests = [], checks = [];
    page.setDefaultTimeout(8000);
    page.on('pageerror', error => errors.push(error.message));
    page.on('request', request => {
      if (/\/api\/(reply|send|create|delete|stop)(?:\?|$)/.test(request.url())) requests.push(request.url());
    });
    await page.evaluateOnNewDocument(() => {
      if (window !== window.top || location.protocol !== 'http:') return;
      if (!sessionStorage.getItem('statusSwipeSeeded')) {
        localStorage.setItem('linger.mobile.clientEngine.v1', 'cursor');
        localStorage.setItem('linger.mobile.statusFilter.v1', 'all');
        sessionStorage.setItem('statusSwipeSeeded', '1');
      }
      window.__frames = 0;
      // HTTP freshness probes and SSE must describe the same fixture state.
      const fixtureFrame = frame => {
        const mode = sessionStorage.getItem('zeroStatusFixture');
        if (!mode || !Array.isArray(frame?.sessions)) return frame;
        frame.sessions = frame.sessions.filter(session => {
          if (mode === 'all-empty') return false;
          const engine = session.platform || session.extra?.platform || (session.id.startsWith('grokbot') ? 'grok-bot' : 'cursor');
          return engine !== 'cursor' || mode === 'replying-only' && session.id === 'cursor-replying'
            || mode === 'single-unread' && session.id === 'cursor-waitingUser';
        });
        return frame;
      };
      const nativeFetch = window.fetch.bind(window);
      window.fetch = async (...args) => {
        const response = await nativeFetch(...args);
        const json = response.json.bind(response);
        response.json = async () => {
          const data = fixtureFrame(await json());
          if (data?.frame) fixtureFrame(data.frame);
          return data;
        };
        return response;
      };
      const ES = window.EventSource;
      window.EventSource = class extends ES {
        constructor(...args) {
          super(...args);
          // Opt-in empty-count frames retain busy sessions on other clients so
          // tests catch both status fallback and unexpected client switching.
          this.addEventListener('state', event => {
            const mode = sessionStorage.getItem('zeroStatusFixture');
            if (!mode || event.zeroStatusFixture) return;
            event.stopImmediatePropagation();
            const frame = fixtureFrame(JSON.parse(event.data));
            const next = new MessageEvent('state', { data: JSON.stringify(frame) });
            next.zeroStatusFixture = true;
            this.dispatchEvent(next);
          });
          this.addEventListener('state', () => window.__frames++);
        }
      };
    });
    await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
    await page.goto(origin + '/#k=mock', { waitUntil: 'networkidle2' });
    await page.waitForSelector('#session-list .swipe-wrap');
    const cdp = await page.createCDPSession();
    const filter = () => page.$eval('#status-filter .on', el => el.dataset.status);
    const pref = key => page.evaluate(key => {
      const name = Object.keys(localStorage).find(name => name.endsWith('.' + key)) || key;
      return localStorage.getItem(name);
    }, key);
    const setPref = (key, value) => page.evaluate(({ key, value }) => {
      const name = Object.keys(localStorage).find(name => name.endsWith('.' + key)) || key;
      localStorage.setItem(name, value);
    }, { key, value });
    const choose = async value => {
      if (await filter() !== value) await page.$eval('#status-filter [data-status="' + value + '"]', el => el.click());
      await page.waitForFunction(value => document.querySelector('#status-filter .on')?.dataset.status === value, {}, value);
      await settle();
    };
    const settle = () => page.waitForFunction(() => !document.querySelector('.status-list-ghost, .status-list-preview-viewport')
      && !document.querySelector('#status-filter .linger-filter-indicator')?.getAnimations().length
      && !['session-list', 'list-empty'].some(id => document.getElementById(id).getAnimations().length
        || document.getElementById(id).style.transform));
    const shot = name => page.screenshot({ path: path.join(out, name + '.png') });
    const begin = async (empty = false, right = false, interior = false) => {
      const p = await page.evaluate(({ empty, right, interior }) => {
        const list = document.getElementById(empty ? 'list-empty' : 'session-list');
        let element = list;
        if (!empty) {
          const box = list.getBoundingClientRect();
          element = [...list.querySelectorAll('.swipe-wrap')].find(el => {
            const r = el.getBoundingClientRect(); return r.top >= box.top + 45 && r.bottom <= box.bottom - 10;
          });
          if (!element) throw Error('No visible row');
        }
        window.__statusRow = element;
        const r = element.getBoundingClientRect();
        return { x: r.left + r.width * (right ? .15 : interior ? .68 : .92), y: r.top + r.height / 2 };
      }, { empty, right, interior });
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [p] });
      return p;
    };
    const move = async (p, dx, dy = 0, steps = 6) => {
      for (let i = 1; i <= steps; i++) {
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{
          x: p.x + dx * i / steps, y: p.y + dy * i / steps,
        }] });
        await pause(24);
      }
    };
    const end = (cancel = false) => cdp.send('Input.dispatchTouchEvent', {
      type: cancel ? 'touchCancel' : 'touchEnd', touchPoints: [],
    });
    const sync = async () => {
      const n = await page.evaluate(() => window.__frames);
      await fetch(origin + '/mock/connection', { method: 'POST', headers: { 'content-type': 'application/json' }, body: '{}' });
      await page.waitForFunction(n => window.__frames > n, {}, n);
    };

    const options = await page.$$eval('#status-filter [data-status]:not(:disabled)', els => els.map(el => el.dataset.status));
    const beginStrip = async (right = false) => {
      const point = await page.$eval('#status-filter', (el, right) => {
        const r = el.getBoundingClientRect();
        return { x: r.left + r.width * (right ? .22 : .78), y: r.top + r.height / 2 };
      }, right);
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [point] });
      return point;
    };
    const indicatorX = () => page.$eval('#status-filter .linger-filter-indicator',
      el => new DOMMatrix(getComputedStyle(el).transform).m41);
    const measureSelectedMarker = () => page.$eval('#status-filter .on .status-chip-content', content => {
      const strip = content.closest('#status-filter');
      const anchor = content.getBoundingClientRect();
      const label = content.firstElementChild.getBoundingClientRect();
      const labelStyle = getComputedStyle(content.firstElementChild);
      const count = content.lastElementChild.getBoundingClientRect();
      const marker = strip.querySelector('.linger-filter-indicator');
      const bounds = marker.getBoundingClientRect();
      const shape = getComputedStyle(marker, '::after');
      const button = getComputedStyle(content.parentElement);
      const sample = document.createElement('canvas').getContext('2d', { willReadFrequently: true });
      const rgba = (...colors) => {
        sample.clearRect(0, 0, 1, 1);
        for (const color of colors) {
          sample.fillStyle = color;
          sample.fillRect(0, 0, 1, 1);
        }
        return [...sample.getImageData(0, 0, 1, 1).data];
      };
      const luminance = color => {
        const [r, g, b] = color.map(value => {
          value /= 255;
          return value <= .04045 ? value / 12.92 : ((value + .055) / 1.055) ** 2.4;
        });
        return .2126 * r + .7152 * g + .0722 * b;
      };
      const contrast = (a, b) => (Math.max(a, b) + .05) / (Math.min(a, b) + .05);
      const background = getComputedStyle(strip.closest('#list-screen')).backgroundColor;
      const canvas = luminance(rgba(background));
      const inactive = luminance(rgba(getComputedStyle(strip.querySelector('.status-chip:not(.on)')).color));
      const selected = luminance(rgba(button.color));
      const offsets = [anchor.left - bounds.left, anchor.width - bounds.width];
      return {
        aligned: offsets.every(offset => Math.abs(offset) <= 1)
          && bounds.bottom - parseFloat(shape.bottom) - parseFloat(shape.height) >= anchor.bottom,
        compact: label.right < count.left && parseFloat(labelStyle.fontSize) > 0
          && button.borderWidth === '0px' && button.backgroundColor === 'rgba(0, 0, 0, 0)',
        height: parseFloat(shape.height), offsets,
        contrast: Math.min(contrast(canvas, selected), contrast(canvas, inactive)),
      };
    });
    const previewLayout = () => page.$eval('.status-list-preview', preview => {
      const viewport = preview.parentElement;
      const list = document.getElementById('list-empty').hidden
        ? document.getElementById('session-list') : document.getElementById('list-empty');
      const current = list.getBoundingClientRect(), neighbor = preview.getBoundingClientRect();
      const clip = viewport.getBoundingClientRect();
      const seam = neighbor.left > current.left ? neighbor.left - current.right : current.left - neighbor.right;
      const strip = document.getElementById('status-filter');
      const marker = strip.querySelector('.linger-filter-indicator');
      const active = strip.querySelector('.on .status-chip-content');
      const target = strip.querySelector('[data-status="' + preview.dataset.statusPreview + '"] .status-chip-content');
      const center = el => { const rect = el.getBoundingClientRect(); return rect.left + rect.width / 2; };
      const markerWidth = marker.getBoundingClientRect().width;
      return {
        filter: preview.dataset.statusPreview, seam, inert: viewport.inert, hidden: viewport.getAttribute('aria-hidden'),
        visibleWidth: Math.min(clip.right, neighbor.right) - Math.max(clip.left, neighbor.left),
        pageProgress: Math.abs(current.left - clip.left) / clip.width,
        markerProgress: (center(marker) - center(active)) / (center(target) - center(active)),
        markerWidth, activeWidth: active.offsetWidth, targetWidth: target.offsetWidth,
        rows: [...preview.querySelectorAll('.session-item')].map(row => row.dataset.sessionId),
      };
    });
    for (const status of options) {
      await choose(status);
      const marker = await measureSelectedMarker();
      assert.ok(marker.aligned && marker.compact && marker.height === 2 && marker.contrast >= 4.5,
        `The underline aligns below the label and count for ${status}: ${JSON.stringify(marker)}`);
    }
    await choose('waitingUser');
    await shot('selected-status-underline-dark');
    await choose('all');
    const initialChip = await indicatorX();
    const preview = await beginStrip();
    await move(preview, -32);
    assert.equal(await filter(), 'all', 'Preview leaves the real selection intact');
    const nextPage = await previewLayout();
    assert.ok(nextPage.filter === options[1] && nextPage.rows.length > 0 && nextPage.visibleWidth > 25
      && Math.abs(nextPage.seam) <= 1 && nextPage.inert && nextPage.hidden === 'true', JSON.stringify(nextPage));
    assert.ok(Math.abs(nextPage.markerProgress - nextPage.pageProgress) < .02, JSON.stringify(nextPage));
    await move(preview, -135);
    const farther = await previewLayout();
    assert.ok(farther.markerProgress > nextPage.markerProgress && farther.markerProgress < .5
      && Math.abs(farther.markerProgress - farther.pageProgress) < .02, 'The underline continues tracking past the commit threshold');
    const expectedWidth = farther.activeWidth + (farther.targetWidth - farther.activeWidth) * farther.pageProgress;
    assert.ok(Math.abs(farther.markerWidth - expectedWidth) < 1, 'The marker anchor interpolates between both content widths');
    await shot('drag-selection-preview');
    await end(true);
    assert.ok(await page.$eval('.status-list-preview', el => el.getAnimations().length > 0),
      'On cancel the neighboring page retreats with the current list');
    await settle();
    assert.equal(await indicatorX(), initialChip, 'Cancel settles the marker on the current status');
    checks.push('status underline aligns and keeps contrast while tracking real page progress');
    await choose('offline');
    const backward = await beginStrip(true);
    await move(backward, 145);
    assert.equal(await filter(), 'offline', 'The rightward drag does not commit early');
    const priorPage = await previewLayout();
    assert.ok(priorPage.filter === 'replying' && priorPage.rows.includes('cursor-replying')
      && !priorPage.rows.includes('cursor-offline') && priorPage.visibleWidth >= 140
      && Math.abs(priorPage.seam) <= 1, JSON.stringify(priorPage));
    await shot('drag-from-offline-preview-replying');
    await end();
    await page.waitForFunction(() => document.querySelector('#status-filter .on')?.dataset.status === 'replying');
    assert.equal(await page.$('.status-list-preview'), null, 'Release hands off the preview to the real list');
    assert.deepEqual(await page.$$eval('#session-list .session-item', rows => rows.map(row => row.dataset.sessionId)), priorPage.rows);
    await settle();
    assert.ok((await measureSelectedMarker()).aligned, 'The underline follows the selected item after swiping');
    await choose('all');
    checks.push('rightward drag from offline shows the real replying rows and commits those same results');
    // The entire viewport is filled with rows. An ordinary 100px edge swipe must
    // page immediately, without ever exposing a row's stop/delete tray.
    for (const width of [320, 390]) {
      await page.setViewport({ width, height: 844, isMobile: true, hasTouch: true });
      await choose('all');
      await page.waitForFunction(() => {
        const content = document.querySelector('#status-filter .on .status-chip-content')?.getBoundingClientRect();
        const marker = document.querySelector('#status-filter .linger-filter-indicator')?.getBoundingClientRect();
        return content && marker && Math.abs(content.left - marker.left) <= 1
          && Math.abs(content.width - marker.width) <= 1;
      });
      assert.ok((await measureSelectedMarker()).aligned, 'The underline stays aligned after resizing');
      assert.ok(await page.$eval('#session-list', el => el.scrollHeight > el.clientHeight), 'Fixture fills the list');
      let point = await begin(); await move(point, -100, 2);
      assert.ok(await page.$eval('#session-list', el => new DOMMatrix(getComputedStyle(el).transform).m41 < -80), 'Edge follows finger before old 184px threshold');
      assert.equal(await page.$('#session-list .swipe-wrap.dragging, #session-list .swipe-wrap.open'), null, 'Edge never reveals row actions');
      await shot('edge-paging-' + width); await end(); await settle();
      assert.equal(await filter(), options[1]);
      point = await begin(false, true); await move(point, 100); await end(); await settle();
      assert.equal(await filter(), 'all');
    }
    // The strip works over actual chip buttons, including with an action row open.
    let point = await begin(false, false, true); await move(point, -120); await end(); await pause(300);
    assert.ok(await page.$('.swipe-wrap.open'));
    point = await beginStrip(); await move(point, -100); await end(); await settle();
    assert.equal(await filter(), options[1], 'Strip selects adjacent status rather than chip under release');
    assert.equal(await page.$('.swipe-wrap.open'), null, 'Strip closes exposed row actions');
    point = await beginStrip(true); await move(point, 100); await end(); await settle();
    assert.equal(await filter(), 'all');
    checks.push('filled 320/390px lists: 100px edge paging without action flash; status strip swipes across chips and open row');

    let p = await begin();
    await move(p, -275, 3);
    assert.ok(await page.$eval('#session-list', el => new DOMMatrix(getComputedStyle(el).transform).m41 < -50), 'List follows long row swipe');
    await sync();
    assert.equal(await page.evaluate(() => window.__statusRow.isConnected), true, 'SSE preserves gesture target');
    await shot('drag');
    await end();
    assert.equal(await filter(), options[1], 'Left swipe selects next visible status');
    await page.evaluate(() => {
      for (const el of [document.querySelector('.status-list-ghost'), document.getElementById('session-list')]) {
        for (const animation of el?.getAnimations() || []) { animation.pause(); animation.currentTime = 100; }
      }
    });
    await shot('transition-slowed');
    assert.equal(await page.$$eval('[id]', els => els.length === new Set(els.map(el => el.id)).size), true, 'Outgoing snapshot introduces no duplicate IDs');
    // New drag interrupts a paused transition immediately.
    p = await begin(false, true); await move(p, 145, 2); await end(); await settle();
    assert.equal(await filter(), 'all');
    assert.equal(await page.$('.swipe-wrap.open'), null, 'Paging does not expose destructive actions');
    assert.equal(await page.$eval('#chat-screen', el => el.hidden), true, 'Paging never opens a conversation');
    checks.push('left/right navigation, follow finger, SSE during drag, interrupt transition, no accidental open');

    // Keep the entire existing row action range available, even at high velocity.
    p = await begin(false, false, true); await move(p, -135, 2, 3); await end(); await pause(300);
    assert.equal(await filter(), 'all');
    assert.ok(await page.$('.swipe-wrap.open'), 'Short swipe still exposes stop/delete');
    p = await page.$eval('.swipe-wrap.open', el => { const r = el.getBoundingClientRect(); return { x: r.left + 65, y: r.top + r.height / 2 }; });
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [p] });
    await move(p, 230, 2); await end(); await pause(300);
    assert.equal(await page.$('.swipe-wrap.open'), null);
    assert.equal(await filter(), 'all', 'Closing open row never changes status');
    checks.push('short row swipe and right swipe to close preserved');

    p = await begin(false, false, true);
    await move(p, -36, 0, 2);
    await page.$eval('#status-filter [data-status="replying"]', el => el.click());
    assert.equal(await filter(), 'all', 'A row gesture defers repainting the selection and its result');
    assert.equal(await page.$('.status-list-ghost'), null, 'The list waits for its destination before sliding');
    await end(true);
    await page.waitForFunction(() => {
      const list = document.getElementById('session-list');
      const ghost = document.querySelector('.status-list-ghost');
      return document.querySelector('#status-filter .on')?.dataset.status === 'replying'
        && list.querySelector('[data-session-id="cursor-replying"]')
        && !list.querySelector('[data-session-id="cursor-waitingUser"]')
        && ghost?.querySelector('[data-session-id="cursor-waitingUser"]')
        && list.getAnimations().length > 0;
    });
    await choose('all');
    checks.push('tap during a row gesture animates the correct rows after the deferred render');

    p = await begin(); await move(p, -275, 0); await end(true); await settle();
    assert.equal(await filter(), 'all', 'Cancel restores original state');
    p = await begin(false, false, true); await move(p, -230, 0); await move({ x: p.x - 230, y: p.y }, 190, 0); await end(); await settle();
    assert.equal(await filter(), 'all', 'Reversing before release cancels navigation');
    p = await begin(false, true); await move(p, 130, 0); await end(); await settle();
    assert.equal(await filter(), 'all', 'First status has elastic boundary without wrapping');
    checks.push('cancel, reverse and first boundary');

    // Empty search results are still a swipe surface and retain their query.
    await page.type('#search', 'no-status-swipe-match-xyz');
    await page.waitForSelector('#list-empty:not([hidden])');
    await choose('replying');
    p = await begin(true); await move(p, -120, 1);
    assert.match(await page.$eval('.status-list-preview.empty', el => el.textContent), /没有匹配的会话/);
    assert.equal(await page.$('.status-list-preview [id]'), null, 'The empty-state preview has no duplicate IDs');
    await end(); await settle();
    assert.equal(await filter(), 'offline');
    assert.equal(await page.$eval('#search', el => el.value), 'no-status-swipe-match-xyz');
    p = await begin(true); await move(p, -120, 1); await end(); await settle();
    assert.equal(await filter(), 'offline', 'Last status does not wrap');
    p = await begin(true, true); await move(p, 140, 0); await end(); await settle();
    assert.equal(await filter(), 'replying');
    p = await begin(true); await move(p, -24, 2, 4); await pause(130); await end(); await settle();
    assert.equal(await filter(), 'replying', 'Short drag snaps back');
    p = await begin(true); await move(p, -12, -90); await end(); await settle();
    assert.equal(await filter(), 'replying', 'Vertical drag does not change status');
    checks.push('empty states, preserved search, last boundary, short snap-back, vertical direction lock');

    p = await begin(true); await move(p, -65);
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [
      { x: p.x - 65, y: p.y }, { x: p.x - 100, y: p.y + 35 },
    ] });
    await end(); await settle();
    assert.equal(await filter(), 'replying', 'Second finger cancels paging');
    checks.push('multi-touch cancellation');

    const pointer = await page.$eval('#list-empty', el => {
      const r = el.getBoundingClientRect(); return { x: r.left + 55, y: r.top + r.height / 2 };
    });
    await page.mouse.move(pointer.x, pointer.y); await page.mouse.down();
    await page.mouse.move(pointer.x + 145, pointer.y + 2, { steps: 10 }); await page.mouse.up(); await settle();
    assert.equal(await filter(), 'waitingUser', 'Mouse drag uses the same status navigation');
    await page.focus('#status-filter .on'); await page.keyboard.press('End'); await settle();
    assert.equal(await filter(), 'offline', 'Existing keyboard navigation is preserved');
    assert.ok(await page.$eval('#status-filter .on', el => el.matches(':focus-visible')),
      'Keyboard selection keeps a visible focus indicator');
    checks.push('mouse drag and keyboard status navigation');

    // Disabled unread controls are skipped; the other zero-count chips stay enabled.
    await choose('waitingUser');
    await page.$eval('#status-filter [data-status="unread"]', el => { el.disabled = true; });
    p = await begin(true, true); await move(p, 140); await end(); await settle();
    assert.equal(await filter(), 'all', 'Explicitly disabled unread is skipped');
    checks.push('disabled unread skipped');

    for (const [width, height, theme] of [[320, 568, 'light'], [844, 390, 'dark']]) {
      await page.setViewport({ width, height, isMobile: true, hasTouch: true });
      await page.evaluate(theme => { document.documentElement.dataset.theme = theme; }, theme);
      const replyingChip = '#status-filter [data-status="replying"]';
      assert.equal(await page.$eval(replyingChip + ' .status-chip-label',
        el => getComputedStyle(el).webkitTapHighlightColor), 'rgba(0, 0, 0, 0)',
      `Status taps suppress the native highlight in ${theme} mode`);
      await page.tap(replyingChip);
      await page.waitForSelector(replyingChip + '.on');
      await settle();
      const marker = await measureSelectedMarker();
      assert.ok(marker.aligned && marker.compact && marker.contrast >= 4.5,
        `Underline alignment and contrast in ${theme}: ${JSON.stringify(marker)}`);
      p = await begin(true); await move(p, -Math.min(150, width * .4)); await shot('drag-' + width + '-' + theme);
      await end(); await settle();
      assert.equal(await filter(), 'offline');
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true, 'No horizontal page overflow');
    }
    await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
    p = await begin(true, true); await move(p, 145);
    assert.equal(await page.$('.status-list-preview'), null, 'Reduced motion suppresses the sliding preview');
    await end();
    assert.equal(await filter(), 'replying');
    assert.equal(await page.$('.status-list-ghost'), null, 'Reduced motion omits moving snapshots');
    assert.equal(await page.$eval('#list-empty', el => el.getAnimations().length), 0);
    checks.push('320/390/844px, native tap highlight suppressed in light/dark, reduced motion');

    await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
    await page.$eval('#search', el => { el.value = ''; el.dispatchEvent(new Event('input', { bubbles: true })); });
    await choose('all');
    await page.$$eval('#session-list .group-head.collapsed', heads => heads.forEach(head => head.click()));
    await page.$eval('#session-list', el => { el.scrollTop = 0; });
    await page.$eval('#select-btn', el => el.click());
    p = await begin(); await move(p, -275); await end();
    assert.equal(await filter(), 'all', 'Selection mode retains gesture ownership');
    assert.equal(await page.$$('.session-item.selected').then(rows => rows.length), 0, 'Drag does not select a row');
    await page.click('#select-cancel');
    await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'no-preference' }]);
    await choose('replying');
    const reversed = await page.evaluate(() => {
      const tap = status => document.querySelector('#status-filter [data-status="' + status + '"]').click();
      const list = document.getElementById('session-list');
      const layers = () => [list, document.querySelector('.status-list-ghost')];
      const position = el => new DOMMatrix(getComputedStyle(el).transform).m41;
      const seek = (nodes, ms) => {
        for (const node of nodes) {
          const animation = node.getAnimations().find(animation => animation.effect.getKeyframes()[0].transform);
          animation.pause();
          animation.currentTime = ms;
        }
      };
      tap('offline');
      const forward = layers();
      seek(forward, 45);
      const before = forward.map(position);
      tap('replying');
      const back = layers();
      seek(back, 0);
      const after = back.map(position);
      back.forEach(el => el.getAnimations().forEach(animation => animation.play()));
      return { before, after };
    });
    assert.ok(reversed.before[0] > 1 && reversed.before[1] < -1, JSON.stringify(reversed));
    assert.ok(Math.abs(reversed.before[0] - reversed.after[1]) <= 1
      && Math.abs(reversed.before[1] - reversed.after[0]) <= 1, 'Both lists keep their positions on reversal: ' + JSON.stringify(reversed));
    await settle();
    checks.push('reversing a status tap continues from the two visible positions');
    const tapMotion = await page.evaluate(() => {
      for (const status of ['offline', 'waitingUser', 'offline']) {
        document.querySelector(`#status-filter [data-status="${status}"]`).click();
      }
      const body = document.getElementById('session-list');
      const ghosts = document.querySelectorAll('.status-list-ghost');
      const ghost = ghosts[0];
      const marker = document.querySelector('#status-filter .linger-filter-indicator');
      const markerStyle = getComputedStyle(marker);
      const animation = body.getAnimations().find(animation => animation.effect.getKeyframes()[0].transform);
      if (!ghost || !animation) return null;
      const duration = animation.effect.getTiming().duration;
      for (const transition of [animation, ...ghost.getAnimations()]) {
        transition.pause();
        transition.currentTime = duration / 10;
      }
      return {
        duration, ghostCount: ghosts.length, inert: ghost.inert,
        markerDuration: parseFloat(markerStyle.transitionDuration) * 1000,
        pageEasing: animation.effect.getTiming().easing,
        markerEasing: markerStyle.transitionTimingFunction,
        seam: body.getBoundingClientRect().left - ghost.getBoundingClientRect().right,
        opacity: [getComputedStyle(body).opacity, getComputedStyle(ghost).opacity],
        hidden: ghost.getAttribute('aria-hidden'), pointerEvents: getComputedStyle(ghost).pointerEvents,
        x: new DOMMatrix(getComputedStyle(body).transform).m41,
      };
    });
    assert.equal(await filter(), 'offline', 'Rapid taps immediately select the last destination');
    assert.ok(tapMotion?.x > 0, JSON.stringify(tapMotion));
    assert.equal(tapMotion.duration, 300, 'Status pages settle in 300 ms');
    assert.equal(tapMotion.markerDuration, tapMotion.duration, 'Marker and list settle together');
    assert.equal(tapMotion.markerEasing, tapMotion.pageEasing);
    assert.ok(Math.abs(tapMotion.seam) <= 1, 'The two sliding pages stay joined');
    assert.deepEqual(tapMotion.opacity, ['1', '1'], 'Both pages remain solid during the slide');
    assert.equal(tapMotion.ghostCount, 1, 'Retargeting discards the earlier snapshot');
    assert.equal(tapMotion.inert, true);
    assert.equal(tapMotion.hidden, 'true');
    assert.equal(tapMotion.pointerEvents, 'none');
    await shot('tap-transition-10-percent');
    // Opening a conversation during a paused transition cleans up both layers.
    const openedId = await page.$eval('#session-list .session-item', el => { el.click(); return el.dataset.sessionId; });
    await page.waitForSelector('#chat-screen:not([hidden])');
    assert.equal(await page.$('.status-list-ghost'), null, 'Opening chat cleans up transitions');
    const chatEdge = await page.$eval('#messages', el => {
      const bounds = el.getBoundingClientRect();
      return { x: 8, y: bounds.top + bounds.height / 2 };
    });
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [chatEdge] });
    await move(chatEdge, 36);
    await end();
    assert.ok(await page.$('#chat-screen.swipe-settle'), 'Short edge swipe begins returning to chat');
    await page.$eval('#back-btn', el => el.click());
    await pause(280);
    assert.equal(await page.$eval('#list-screen', el => el.hidden), false, 'A stale edge settlement cannot hide the list');
    assert.equal(await page.evaluate(() => document.activeElement?.dataset.sessionId), openedId, 'Focus returns to the originating session');
    await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
    await page.$eval('#session-list .session-item', el => el.click());
    await page.waitForSelector('#chat-screen:not([hidden])');
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [chatEdge] });
    await move(chatEdge, 160);
    await end();
    assert.equal(await page.$('#chat-screen.swipe-settle'), null, 'Reduced motion skips the edge release animation');
    assert.equal(await page.$eval('#list-screen', el => el.hidden), false);
    await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'no-preference' }]);
    await page.reload({ waitUntil: 'networkidle2' });
    assert.equal(await filter(), 'offline', 'Chosen status survives reload');
    checks.push('short tap transition, rapid retarget, interrupted chat return, reduced-motion return, restored focus and filter persistence');

    await page.evaluate(() => sessionStorage.setItem('zeroStatusFixture', 'replying-only'));
    await sync();
    await choose('waitingUser');
    assert.equal(await page.$eval('#status-filter .on .status-chip-count', el => el.textContent), '0');
    assert.equal(await page.$eval('#engine-filter [data-engine]', el => el.dataset.engine), 'cursor');
    await sync();
    assert.equal(await filter(), 'waitingUser', 'Zero waiting remains selected while replying has sessions');
    assert.equal(await page.$eval('#list-empty', el => el.hidden), false);
    const waitUnreadHidden = () => page.waitForFunction(() => {
      const el = document.querySelector('#status-filter [data-status="unread"]');
      return el.disabled && el.getAttribute('aria-hidden') === 'true' && el.tabIndex === -1
        && getComputedStyle(el).visibility === 'hidden' && el.getBoundingClientRect().width < 1;
    });
    await waitUnreadHidden();
    await page.reload({ waitUntil: 'networkidle2' });
    assert.equal(await filter(), 'waitingUser', 'Other zero selections persist after reload');
    await choose('all');
    point = await beginStrip(); await move(point, -100); await end(); await settle();
    assert.equal(await filter(), 'waitingUser', 'Swipe skips hidden unread and enters zero waiting');
    p = await begin(true, true); await move(p, 100); await end(); await settle();
    assert.equal(await filter(), 'all', 'Swipe leaves zero waiting for all');
    await page.focus('#status-filter .on'); await page.keyboard.press('ArrowRight'); await settle();
    assert.equal(await filter(), 'waitingUser', 'Keyboard skips hidden unread and enters zero waiting');
    checks.push('zero unread hidden and disabled; other zero states retain click, swipe, keyboard and reload behavior');

    await page.evaluate(() => sessionStorage.setItem('zeroStatusFixture', 'single-unread'));
    await sync();
    await choose('unread');
    assert.equal(await page.$eval('#status-filter .on .status-chip-count', el => el.textContent), '1');
    await page.$eval('#session-list .session-item[data-session-id="cursor-waitingUser"]', el => el.click());
    await page.waitForSelector('#chat-screen:not([hidden])');
    await page.waitForFunction(() => document.querySelector('#status-filter .on')?.dataset.status === 'waitingUser');
    await waitUnreadHidden();
    assert.equal(await pref('linger.mobile.statusFilter.v1'), 'waitingUser', 'Reading the final unread keeps its real waiting status');
    await page.click('#back-btn');
    await page.waitForSelector('#list-screen:not([hidden])');
    assert.ok(await page.$('#session-list .session-item[data-session-id="cursor-waitingUser"]'), 'The read waiting session remains in its status list');
    checks.push('reading the last unread collapses the chip and retains the real waiting destination');

    // A live frame can exhaust the selected unread list while other clients still
    // have unread sessions. Collapse only the current client's temporary entry.
    await page.evaluate(() => sessionStorage.removeItem('zeroStatusFixture'));
    await sync();
    await choose('unread');
    assert.ok(await page.$eval('#status-filter .on', el => !el.disabled
      && Number(el.querySelector('.status-chip-count').textContent) > 0 && el.getBoundingClientRect().width > 20));
    await page.focus('#status-filter .on');
    await shot('unread-active');
    await page.evaluate(() => sessionStorage.setItem('zeroStatusFixture', 'replying-only'));
    await sync();
    assert.equal(await filter(), 'all', 'Exhausting unread returns to all');
    assert.equal(await page.evaluate(() => document.activeElement?.dataset.status), 'all', 'Focus transfers from collapsing unread');
    assert.equal(await pref('linger.mobile.statusFilter.v1'), 'all', 'Unread fallback persists');
    await waitUnreadHidden();
    assert.equal(await page.$('.status-list-ghost'), null, 'Unread fallback cleans up status transitions');
    await shot('unread-collapsed');
    // Stale selections from the old always-visible version must recover on load.
    await setPref('linger.mobile.statusFilter.v1', 'unread');
    await page.reload({ waitUntil: 'networkidle2' });
    assert.equal(await filter(), 'all', 'Saved zero unread recovers to all after reload');
    await waitUnreadHidden();
    checks.push('live unread exhaustion collapses, transfers focus and persists all; stale unread selection recovers on reload');

    await page.evaluate(() => sessionStorage.setItem('zeroStatusFixture', 'empty'));
    await sync();
    for (const value of ['all', 'waitingUser', 'replying', 'offline']) {
      await choose(value); await sync();
      assert.equal(await filter(), value);
      assert.equal(await page.$eval('#status-filter .on .status-chip-count', el => el.textContent), '0', value + ' count stays scoped to the empty client');
      assert.equal(await page.$eval('#engine-filter [data-engine]', el => el.dataset.engine), 'cursor', 'Empty client remains selected');
    }
    await waitUnreadHidden();
    await shot('all-counts-zero');
    await page.evaluate(() => sessionStorage.setItem('zeroStatusFixture', 'all-empty'));
    await setPref('linger.mobile.statusFilter.v1', 'unread');
    await page.reload({ waitUntil: 'networkidle2' });
    assert.equal(await filter(), 'all', 'An entirely empty backend also recovers a saved unread selection');
    await waitUnreadHidden();
    await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
    assert.equal(await page.$eval('#status-filter [data-status="unread"]', el => getComputedStyle(el).transitionProperty), 'none');
    checks.push('other four zero-count statuses selectable without client switching; empty backend and reduced motion collapse unread');
    assert.deepEqual(requests, [], 'Navigation performs no sends, deletes or stops');
    assert.deepEqual(errors, [], 'No browser errors');
    checks.push('selection, conversation entry, no destructive requests or page errors');
    fs.writeFileSync(path.join(out, 'results.json'), JSON.stringify({ checks, errors, requests }, null, 2));
    console.log('Mobile status swipe passed: ' + checks.join('; ') + '.');
  } finally {
    if (browser) await browser.close();
    mock.kill();
    await new Promise(resolve => { if (mock.exitCode !== null || mock.signalCode) resolve(); else mock.once('exit', resolve); });
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
