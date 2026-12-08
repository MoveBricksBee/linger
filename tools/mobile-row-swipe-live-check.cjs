// Read-only deployment check: embedded phone asset hashes and first-project spacing.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const root = path.resolve(__dirname, '..');
const hash = value => crypto.createHash('sha256').update(value).digest('hex');

(async () => {
  const settings = JSON.parse(fs.readFileSync(path.join(process.env.APPDATA, 'com.linger.app/settings.json'), 'utf8').replace(/^\uFEFF/, ''));
  const origin = 'http://127.0.0.1:' + settings.mobileSyncPort;
  const assets = {};
  for (const name of ['app.js', 'app.css', 'index.html']) {
    const response = await fetch(origin + '/' + name, { cache: 'no-store', signal: AbortSignal.timeout(8000) });
    assert.ok(response.ok, name + ' responds');
    const bytes = Buffer.from(await response.arrayBuffer());
    assets[name] = hash(bytes);
    assert.equal(assets[name], hash(fs.readFileSync(path.join(root, 'src-tauri/src/mobile/web', name))), name + ' matches current source');
  }
  let browser;
  try {
    browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless: true,
      args: ['--no-first-run', '--disable-features=OverscrollHistoryNavigation'] });
    const page = await browser.newPage(), errors = [], layouts = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.evaluateOnNewDocument(() => {
      if (window === window.top && location.protocol === 'http:') localStorage.setItem('linger.mobile.clientEngine.v1', 'cursor');
    });
    await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
    await page.goto(origin + '/#k=' + encodeURIComponent(settings.mobileSyncToken), { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('#session-list > .group-head', { timeout: 20000 });
    for (const [width, height] of [[390, 844], [320, 568], [844, 390]]) {
      await page.setViewport({ width, height, isMobile: true, hasTouch: true });
      const layout = await page.evaluate(() => {
        const list = document.getElementById('session-list'); list.scrollTop = 0;
        const head = list.querySelector('.group-head'), status = document.getElementById('status-filter');
        return { width: innerWidth, gap: head.getBoundingClientRect().top - status.getBoundingClientRect().bottom,
          padding: parseFloat(getComputedStyle(status).paddingBottom), rows: list.querySelectorAll('.swipe-wrap').length };
      });
      assert.equal(layout.gap, 0); assert.equal(layout.padding, 0); layouts.push(layout);
    }
    assert.deepEqual(errors, []);
    const result = { ok: true, assets, layouts, promptsSent: 0, sessionsChanged: false };
    const out = path.join(root, '.linger-recon/mobile-row-swipe-20261025');
    fs.mkdirSync(out, { recursive: true });
    fs.writeFileSync(path.join(out, 'deployment-check.json'), JSON.stringify(result, null, 2));
    console.log(JSON.stringify(result));
  } finally { if (browser) await browser.close(); }
})().catch(error => { console.error(error.message); process.exitCode = 1; });
