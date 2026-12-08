// The real workflow UI and model picker, with isolated IPC and glass theme tokens.
'use strict';
const fs = require('node:fs'), path = require('node:path'), assert = require('node:assert/strict');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const fixture = fs.readFileSync(path.join(__dirname, 'workflow-ui-smoke.cjs'), 'utf8');
const { server } = new Function('require', '__dirname', fixture.slice(0, fixture.indexOf('(async()=>{')) + '\nreturn {server};')(require, __dirname);
const root = path.resolve(__dirname, '..'), out = path.join(root, '.linger-recon/message-background');
const surfaceModule = fs.readFileSync(path.join(root, 'frontend/assets/linger-window-surfaces.js'), 'utf8');
const css = fs.readFileSync(path.join(root, 'frontend/assets/linger-window-background.css'), 'utf8');
const themes = JSON.parse(fs.readFileSync(path.join(__dirname, 'fixtures/naming-theme-baseline.json'), 'utf8')).themes;

(async () => {
  let browser;
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  try {
    browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless: true });
    const page = await browser.newPage(), errors = [], reports = [];
    page.on('pageerror', e => errors.push(e.message));
    await page.setViewport({ width: 1280, height: 900 });
    for (const id of ['aurora', 'daylight']) {
      await page.goto('http://127.0.0.1:' + server.address().port + '/desktop', { waitUntil: 'networkidle2' });
      const tokens = Object.fromEntries(Object.entries(themes.find(t => t.id === id).tokens).map(([k, v]) => [k.replace('--ui-', '--linger-ui-'), v]));
      await page.addStyleTag({ content: css });
      await page.evaluate(async (source, tokens, light) => {
        document.documentElement.dataset.theme = light ? 'light' : 'dark';
        for (const [key, value] of Object.entries(tokens)) document.documentElement.style.setProperty(key, value);
        const url = URL.createObjectURL(new Blob([source], { type: 'text/javascript' }));
        try { const m = await import(url); window.__surfaceCleanup = m.applyWindowSurfaceTokens(m.windowSurfaceTokens(tokens)); }
        finally { URL.revokeObjectURL(url); }
      }, surfaceModule, tokens, id === 'daylight');
      await page.click('#workflow-launch'); await page.waitForSelector('.wf-step');
      const read = () => page.evaluate(() => {
        const ctx = document.createElement('canvas').getContext('2d');
        const alpha = selector => { ctx.clearRect(0, 0, 1, 1); ctx.fillStyle = getComputedStyle(document.querySelector(selector)).backgroundColor; ctx.fillRect(0, 0, 1, 1); return ctx.getImageData(0, 0, 1, 1).data[3] / 255; };
        return { panel: alpha('.wf-panel'), toolbar: alpha('.wf-toolbar'), card: alpha('.wf-step'), nav: alpha('.wf-nav'),
          roles: [...document.querySelectorAll('.wf-step[data-role]')].map(el => getComputedStyle(el).getPropertyValue('--wf-role').trim()) };
      });
      const layers = await read();
      assert.ok(Math.abs(layers.panel - .96) < .01 && Math.abs(layers.card - .8) < .01 && Math.abs(layers.toolbar - .8) < .01 && Math.abs(layers.nav - .84) < .01, JSON.stringify(layers));
      assert.ok(new Set(layers.roles).size >= 3, 'Role colors remain distinct');
      await page.$$eval('.wf-step', cards => [...cards[0].querySelectorAll('button')].find(el => el.textContent.startsWith('模型：')).click());
      await page.waitForSelector('.wf-picker');
      const picker = await page.$eval('.wf-picker', el => { const ctx = document.createElement('canvas').getContext('2d'); ctx.fillStyle = getComputedStyle(el).backgroundColor; ctx.fillRect(0, 0, 1, 1); return ctx.getImageData(0, 0, 1, 1).data[3] / 255; });
      assert.ok(Math.abs(picker - .96) < .01); assert.equal(await page.$eval('.wf-panel', el => el.inert), true);
      await page.keyboard.press('Escape'); assert.equal(await page.$eval('.wf-panel', el => el.inert), false);
      await page.screenshot({ path: path.join(out, 'workflow-' + id + '.png') });
      await page.evaluate(() => __surfaceCleanup());
      assert.equal((await read()).panel, 1, 'Disabling glass restores the original workflow surface');
      reports.push({ theme: id, layers, picker });
    }
    assert.deepEqual(errors, []);
    fs.writeFileSync(path.join(out, 'overlays-report.json'), JSON.stringify({ ok: true, reports }, null, 2));
    console.log('PASS: workflow panel/cards/navigation, role colors, model picker, focus isolation, Escape and original-theme restoration in light/dark modes');
  } finally { await browser?.close(); await new Promise(resolve => server.close(resolve)); }
})().catch(e => { console.error(e); process.exitCode = 1; });
