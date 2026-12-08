// Native HelloMe group check. Restores group/scroll preferences; sends no prompts.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path'), crypto = require('node:crypto');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const root = path.resolve(__dirname, '..');
const output = path.join(root, '.linger-recon/hellome-group-motion-20261102');
const hash = data => crypto.createHash('sha256').update(data).digest('hex');
(async () => {
  const browser = await puppeteer.connect({ browserURL: 'http://127.0.0.1:' + (process.argv[2] || '9336'), defaultViewport: null });
  try {
    const page = (await browser.pages()).find(page => /^http:\/\/tauri\.localhost\/(?:index.html)?(?:[?#]|$)/.test(page.url()));
    assert.ok(page, 'Native main WebView exists');
    await page.waitForSelector('.linger-ui-sidebar');
    const assets = ['assets/AppShell-BD2qs8dX.js', 'assets/linger-interactions.js', 'assets/linger-sidebar.css', 'index.html'];
    const served = await page.evaluate(async files => Object.fromEntries(await Promise.all(files.map(async file =>
      [file, await (await fetch('/' + file, { cache: 'no-store' })).text()]))), assets);
    const assetChecks = Object.fromEntries(assets.map(file => [file, hash(served[file]) === hash(fs.readFileSync(path.join(root, 'frontend', file)))]));
    assert.ok(Object.values(assetChecks).every(Boolean), 'Running app embeds the exact corrected assets');
    const result = await page.evaluate(async () => {
      const list = document.querySelector('.linger-ui-sidebar__list');
      const head = list && [...list.querySelectorAll('.linger-ui-sidebar__group-head')]
        .find(el => /(?:^|[\\/])hellome$/i.test(el.dataset.groupKey));
      if (!head) return { tested: false, reason: 'HelloMe is absent from the current sidebar view' };
      if (!(Number(head.querySelector('.linger-ui-sidebar__group-count')?.textContent) > 0))
        return { tested: false, reason: 'HelloMe has no sessions in the current client view' };
      const collapsed = () => head.classList.contains('linger-ui-sidebar__group-head--collapsed');
      const rows = () => {
        const result = [];
        for (let el = head.nextElementSibling; el && !el.classList.contains('linger-ui-sidebar__group-head'); el = el.nextElementSibling)
          if (el.classList.contains('linger-ui-sidebar__item')) result.push(el);
        return result;
      };
      const settle = async () => {
        for (let i = 0; i < 120; i++) {
          await new Promise(requestAnimationFrame);
          if (!rows().some(el => el.getAnimations().some(a => a.id.startsWith('linger-group-')))) return;
        }
        throw Error('Native project animations did not settle');
      };
      const storageKey = 'linger.sidebar.groupCollapsed.v1';
      const original = { collapsed: collapsed(), scrollTop: list.scrollTop, stored: localStorage.getItem(storageKey) };
      const toggle = () => head.querySelector('.linger-ui-sidebar__group-toggle').click();
      try {
        if (!collapsed()) { toggle(); await settle(); }
        const before = head.getBoundingClientRect();
        toggle();
        await new Promise(requestAnimationFrame);
        const entrances = rows().map(el => el.getAnimations().find(a => a.id === 'linger-group-item'))
          .filter(Boolean).map(a => a.effect.getTiming().delay);
        const reduced = window.lingerInteractions.reduced();
        await settle();
        const after = head.getBoundingClientRect();
        const count = rows().length;
        return { tested: true, count, entrances, reduced,
          headerStable: Math.abs(before.top - after.top) < 1 && Math.abs(before.width - after.width) < 1,
          ghosts: document.querySelectorAll('.linger-group-ghost').length,
          cleaned: rows().every(el => !el.inert && !el.getAnimations().some(a => a.id.startsWith('linger-group-'))),
          viewport: { width: innerWidth, height: innerHeight, dpr: devicePixelRatio } };
      } finally {
        if (collapsed() !== original.collapsed) { toggle(); await settle(); }
        list.scrollTop = original.scrollTop;
        if (original.stored === null) localStorage.removeItem(storageKey); else localStorage.setItem(storageKey, original.stored);
      }
    });
    if (result.tested) {
      assert.ok(result.count > 0 && result.headerStable && result.cleaned && result.ghosts === 0);
      if (!result.reduced) assert.ok(result.entrances.length > 0 && result.entrances[0] === 150);
    }
    fs.mkdirSync(output, { recursive: true });
    fs.writeFileSync(path.join(output, 'native-result.json'), JSON.stringify({ assetChecks, result, promptsSent: 0 }, null, 2));
    await (await page.$('.linger-ui-sidebar')).screenshot({ path: path.join(output, 'native-sidebar.png') });
    console.log(JSON.stringify({ ok: true, assetChecks, result, promptsSent: 0, preferencesRestored: true }));
  } finally { browser.disconnect(); }
})().catch(error => { console.error(error.stack); process.exitCode = 1; });
