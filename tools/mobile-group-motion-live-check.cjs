// Served phone resources + real session data in a separate touch browser.
// No prompts, no native viewport emulation, and no existing phone preferences.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path'), crypto = require('node:crypto');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const root = path.resolve(__dirname, '..');
const out = path.join(root, '.linger-recon/mobile-group-motion-20261102');
const hash = data => crypto.createHash('sha256').update(data).digest('hex');
(async () => {
  const settings = JSON.parse(fs.readFileSync(path.join(process.env.APPDATA, 'com.linger.app/settings.json'), 'utf8').replace(/^\uFEFF/, ''));
  const origin = 'http://127.0.0.1:' + settings.mobileSyncPort;
  const auth = '?k=' + encodeURIComponent(settings.mobileSyncToken);
  const files = { '/app.js': 'src-tauri/src/mobile/web/app.js', '/app.css': 'src-tauri/src/mobile/web/app.css',
    '/format-assets/linger-interactions.js': 'frontend/assets/linger-interactions.js' };
  const checks = {};
  for (const [route, file] of Object.entries(files)) {
    const response = await fetch(origin + route + auth, { signal: AbortSignal.timeout(10000) });
    assert.ok(response.ok);
    checks[route] = hash(Buffer.from(await response.arrayBuffer())) === hash(fs.readFileSync(path.join(root, file)));
  }
  assert.ok(Object.values(checks).every(Boolean), 'Desktop phone server serves current motion assets');
  const response = await fetch(origin + '/api/state' + auth, { signal: AbortSignal.timeout(10000) });
  const state = await response.json();
  const connection = await fetch(origin + '/api/connection' + auth);
  const metadata = connection.ok ? await connection.json() : null;
  const collapsed = [...new Set((state.sessions || []).map(row => String(row.workspace || '').replace(/\\/g, '/').toLowerCase().replace(/\/$/, '')).filter(Boolean)), '__ungrouped__'];
  const browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless: true,
    args: ['--no-first-run', '--disable-gpu'] });
  try {
    const page = await browser.newPage(), errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
    await page.evaluateOnNewDocument(({ keys, metadata }) => {
      const scope = metadata?.workspaceId && JSON.stringify([location.origin, metadata.userId || 'direct', metadata.workspaceId]);
      for (const prefix of ['', ...(scope ? ['linger.partition.' + scope + '.'] : [])]) {
        localStorage.setItem(prefix + 'linger.mobile.clientEngine.v1', 'chatgpt');
        localStorage.setItem(prefix + 'linger.mobile.groupCollapsed.v1', JSON.stringify(keys));
      }
    }, { keys: collapsed, metadata });
    await page.goto(origin + '/#k=' + encodeURIComponent(settings.mobileSyncToken), { waitUntil: 'domcontentloaded' });
    await page.waitForFunction(() => [...document.querySelectorAll('.group-head')].some(el => /(?:^|[\\/])hellome$/i.test(el.dataset.groupKey)), { timeout: 20000 });
    const result = await page.evaluate(async () => {
      const list = document.getElementById('session-list');
      const head = () => [...list.querySelectorAll('.group-head')].find(el => /(?:^|[\\/])hellome$/i.test(el.dataset.groupKey));
      const key = head().dataset.groupKey;
      const rows = () => [...list.querySelectorAll('.swipe-wrap')].filter(el => el.dataset.groupKey === key);
      const settle = async () => {
        for (let i = 0; i < 120; i++) {
          await new Promise(requestAnimationFrame);
          if (!list.getAnimations({ subtree: true }).some(a => a.id.startsWith('linger-group-'))) return;
        }
        throw Error('Phone group motion did not settle');
      };
      if (!head().classList.contains('collapsed')) { head().click(); await settle(); }
      const before = head().getBoundingClientRect();
      head().click();
      const delays = rows().map(el => el.getAnimations().find(a => a.id === 'linger-group-item')?.effect.getTiming().delay);
      await settle();
      const after = head().getBoundingClientRect();
      const box = list.getBoundingClientRect(), newest = rows()[0]?.getBoundingClientRect();
      const count = rows().length;
      const cleaned = rows().every(el => !el.inert && !el.style.length);
      head().click();
      const closingInert = rows().every(el => el.inert);
      await settle();
      return { count, delays, cleaned, closingInert, removed: rows().length === 0,
        headerWidthStable: before.width === after.width,
        newestVisible: !!newest && after.top >= box.top - 1 && newest.top >= after.bottom - 1 && newest.bottom <= box.bottom + 1,
        ghosts: document.querySelectorAll('.linger-group-ghost').length };
    });
    assert.ok(result.count > 0 && result.delays[0] === 150 && result.cleaned && result.closingInert && result.removed
      && result.headerWidthStable && result.newestVisible && result.ghosts === 0);
    assert.deepEqual(errors, []);
    fs.mkdirSync(out, { recursive: true });
    fs.writeFileSync(path.join(out, 'live-phone-result.json'), JSON.stringify({ checks, result, errors, promptsSent: 0 }, null, 2));
    console.log(JSON.stringify({ ok: true, checks, result, errors, promptsSent: 0, existingPhonePreferencesChanged: false }));
  } finally { await browser.close(); }
})().catch(error => { console.error(error.message); process.exitCode = 1; });
