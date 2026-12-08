// Real settings upload/save/reload with a valid <2MB image whose data URL
// exceeds Chromium's CSS variable limit. Uses an isolated browser and IPC.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const fixture = fs.readFileSync(path.join(__dirname, 'settings-smoke.cjs'), 'utf8');
let setup = fixture.slice(0, fixture.indexOf('(async () => {'));
const sidebarSessions = Array.from({ length: 36 }, (_, index) => ({ id: 'bg-sidebar-' + index, platform: 'cursor',
  title: 'Background sidebar ' + index, workspace: index < 18 ? 'C:/alpha' : 'C:/beta',
  workspace_source: 'authoritative', messages: [] }));
sidebarSessions[0].messages = [
  { id: 'bg-user', role: 'user', ts: 1, body: 'Show the background through this user message.' },
  { id: 'bg-assistant', role: 'assistant', ts: 2, body: ['**Layered surfaces** keep text readable.', '',
    '```javascript', 'const background = "visible";', 'console.log(background);', '```', '',
    '| Surface | Purpose |', '| --- | --- |', '| Code | Readable |', '| Card | Translucent |'].join('\n') }
];
setup = setup.replace('const stubJs =', `responses.get_state.sessions = ${JSON.stringify(sidebarSessions)};
responses.get_state.activeSessionId = 'bg-sidebar-0';
const stubJs =`);
setup = setup.replace('var counter = 1;', `var saved = JSON.parse(localStorage.getItem('background-fixture-settings') || 'null');
  if (saved) { responses.get_state.settings = saved; responses.get_local_settings = saved; }
  var counter = 1;`);
setup = setup.replace("window.__calls.push([cmd, payload]);", `window.__calls.push([cmd, payload]);
      if (cmd === 'update_settings') {
        responses.get_state.settings = payload.settings;
        responses.get_local_settings = payload.settings;
        localStorage.setItem('background-fixture-settings', JSON.stringify(payload.settings));
      }`);
const out = path.resolve(__dirname, '../.linger-recon/message-background');
const { server } = new Function('require', '__dirname', 'process', setup + '\nreturn {server};')(
  require, __dirname, { ...process, argv: [process.argv[0], process.argv[1], out] });

(async () => {
  let browser;
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  try {
    browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
      headless: true, args: ['--no-first-run', '--disable-gpu'] });
    const page = await browser.newPage(), errors = [];
    page.on('pageerror', e => errors.push(e.message));
    await page.setViewport({ width: 1280, height: 820 });
    const url = 'http://127.0.0.1:' + server.address().port;
    await page.goto(url, { waitUntil: 'networkidle2' });
    const baselineSurface = await page.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue('--linger-ui-surface-2').trim());
    const baselineSidebarMargin = await page.$eval('.linger-ui-sidebar', el => getComputedStyle(el).marginLeft);
    const dataUrl = await page.evaluate(() => {
      const c = document.createElement('canvas'); c.width = c.height = 740;
      const ctx = c.getContext('2d'), pixels = ctx.createImageData(740, 740);
      let seed = 123456;
      for (let i = 0; i < pixels.data.length; i++) {
        seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
        pixels.data[i] = i % 4 === 3 ? 255 : seed >>> 24;
      }
      ctx.putImageData(pixels, 0, 0); return c.toDataURL('image/png');
    });
    const file = path.join(out, 'large-valid.png');
    fs.writeFileSync(file, Buffer.from(dataUrl.split(',')[1], 'base64'));
    assert.ok(fs.statSync(file).size < 2097152, 'Upload stays within the advertised 2MB limit');
    assert.ok(dataUrl.length > 2097152, 'Encoded image exercises CSS variable overflow');
    const open = async () => {
      await page.evaluate(() => window.dispatchEvent(new CustomEvent('linger:open-settings')));
      await page.waitForSelector('.settings-drawer');
      await page.evaluate(() => [...document.querySelectorAll('.settings-drawer .base-tabs__item')].find(b => b.textContent.trim() === '外观').click());
      await page.$eval('.settings-drawer', async el => { await Promise.all(el.getAnimations().map(animation => animation.finished.catch(() => {}))); });
    };
    const save = async () => {
      const before = await page.evaluate(() => __calls.filter(c => c[0] === 'update_settings').length);
      await page.evaluate(() => [...document.querySelectorAll('.settings-drawer .linger-ui-drawer__footer button')].find(b => b.textContent.includes('保存')).click());
      await page.waitForFunction(n => __calls.filter(c => c[0] === 'update_settings').length > n, {}, before);
    };
    const verify = async () => {
      await page.waitForFunction(() => document.querySelector('.linger-ui-app-shell')?.style.backgroundImage.includes('data:image/png;base64,'));
      return page.evaluate(async () => {
        const el = document.querySelector('.linger-ui-app-shell');
        const style = getComputedStyle(el), settings = JSON.parse(localStorage.getItem('background-fixture-settings'));
        const image = new Image(); image.src = settings.messageBackgroundCustom; await image.decode();
        return { preset: settings.messageBackgroundPreset, opacity: settings.messageBackgroundOpacity,
          renderedLength: style.backgroundImage.length, gradient: style.backgroundImage.slice(0, 100),
          layer: getComputedStyle(el, '::before').backgroundImage, size: style.backgroundSize,
          dimensions: [image.naturalWidth, image.naturalHeight] };
      });
    };
    await open();
    // The background input belongs to the same group as the background options.
    const input = await page.evaluateHandle(() => document.querySelector('.linger-ui-bg-option').closest('.linger-ui-form-group')?.querySelector('input[type=file]')
      || [...document.querySelectorAll('.settings-drawer input[type=file]')].find(el => el.parentElement.querySelector('.linger-ui-bg-option')));
    assert.ok(input.asElement(), 'Background upload control exists');
    await input.asElement().uploadFile(file);
    await page.waitForFunction(() => [...document.querySelectorAll('.linger-ui-bg-option.active')].some(b => b.textContent.includes('自定义')));
    await page.$eval('.linger-ui-bg-opacity__range', el => { el.value = '40'; el.dispatchEvent(new Event('input', { bubbles: true })); });
    await save();
    const saved = await verify();
    assert.equal(saved.preset, 'custom'); assert.equal(saved.opacity, 40);
    assert.ok(saved.renderedLength > 2097152); assert.match(saved.gradient, /0\.6/);
    assert.equal(saved.layer, 'none'); assert.deepEqual(saved.dimensions, [740, 740]);
    const surfaces = await page.evaluate(() => {
      const root = document.querySelector('.linger-ui-app-shell');
      const ctx = document.createElement('canvas').getContext('2d');
      const alpha = color => { ctx.clearRect(0, 0, 1, 1); ctx.fillStyle = color; ctx.fillRect(0, 0, 1, 1); return ctx.getImageData(0, 0, 1, 1).data[3] / 255; };
      return { active: root.classList.contains('linger-has-background'), fullWindow: root.clientWidth === innerWidth && root.clientHeight === innerHeight,
        panels: ['.linger-ui-titlebar', '.linger-ui-sidebar', '.linger-ui-main', '.linger-ui-main__body-wrapper', '.linger-ui-main__header', '.linger-ui-composer', '.linger-ui-file-tree']
          .map(selector => ({ selector, alpha: alpha(getComputedStyle(document.querySelector(selector)).backgroundColor) })),
        messageLayer: getComputedStyle(document.querySelector('.linger-ui-main__body-wrapper'), '::before').content };
    });
    assert.equal(surfaces.active, true); assert.equal(surfaces.fullWindow, true);
    assert.ok(surfaces.panels.filter(p => p.selector !== '.linger-ui-main').every(p => p.alpha > 0 && p.alpha < .85), JSON.stringify(surfaces));
    assert.equal(surfaces.panels.find(p => p.selector === '.linger-ui-main').alpha, 0);
    assert.ok(Math.abs(surfaces.panels.find(p => p.selector === '.linger-ui-main__body-wrapper').alpha - .2) < .01);
    assert.equal(surfaces.messageLayer, 'none', 'The image is not repeated inside the chat area');
    await page.waitForSelector('.linger-ui-code-block');
    await page.evaluate(() => {
      const host = document.querySelector('.linger-ui-msg-row:not(.user) .linger-ui-bubble-body');
      const step = { bubbleId: 'background-command', kind: 'tool', status: 'loading', detail: 'node --version',
        facet: { type: 'term', activity: 'command', command: 'node --version' } };
      const view = lingerFormat.renderStep(step);
      view.append(lingerFormat.content(step, { kind: 'term', command: 'node --version', output: 'v22.19.0', exitCode: 0 }));
      host.append(view);
    });
    const layers = await page.evaluate(() => {
      const ctx = document.createElement('canvas').getContext('2d');
      const alpha = selector => { const el = document.querySelector(selector); if (!el) throw Error('Missing layer: ' + selector);
        ctx.clearRect(0, 0, 1, 1); ctx.fillStyle = getComputedStyle(el).backgroundColor; ctx.fillRect(0, 0, 1, 1); return ctx.getImageData(0, 0, 1, 1).data[3] / 255; };
      return { assistant: alpha('.linger-ui-msg-row:not(.user) .linger-ui-bubble-wrap'), user: alpha('.linger-ui-msg-row.user .linger-ui-bubble-wrap'),
        code: alpha('.linger-ui-code-block'), table: alpha('.linger-ui-bubble-body table'), field: alpha('.linger-ui-composer__input-wrap'),
        step: alpha('.linger-format-step'), output: alpha('.linger-format-output'), metadata: alpha('.linger-ui-msg-meta'),
        compactMetadata: [...document.querySelectorAll('.linger-ui-msg-meta')].every(el => el.clientWidth < 300),
        portalMode: document.documentElement.hasAttribute('data-linger-window-background') };
    });
    for (const key of ['assistant', 'user', 'step']) assert.ok(Math.abs(layers[key] - .65) < .01, JSON.stringify(layers));
    for (const key of ['code', 'table', 'output']) assert.ok(Math.abs(layers[key] - .92) < .01, JSON.stringify(layers));
    assert.ok(Math.abs(layers.field - .84) < .01); assert.equal(layers.portalMode, true);
    assert.ok(Math.abs(layers.metadata - .84) < .01 && layers.compactMetadata, 'Metadata has a compact local reading plate');
    const sidebar = await page.evaluate(() => {
      const el = document.querySelector('.linger-ui-sidebar'), root = el.parentElement;
      const a = el.getBoundingClientRect(), b = root.getBoundingClientRect();
      return { flush: a.left === b.left && a.top === b.top && a.bottom === b.bottom,
        normalRows: [...el.querySelectorAll('.linger-ui-sidebar__item:not(.active)')].map(row => getComputedStyle(row).backgroundColor),
        selected: getComputedStyle(el.querySelector('.linger-ui-sidebar__item.active')).backgroundColor,
        groups: [...el.querySelectorAll('.linger-ui-sidebar__group-head')].map(head => ({ bg: getComputedStyle(head).backgroundColor, blur: getComputedStyle(head).backdropFilter })) };
    });
    assert.equal(sidebar.flush, true, 'No bright image rim around the session rail');
    assert.ok(sidebar.normalRows.length >= 2 && sidebar.normalRows.every(c => c === 'rgba(0, 0, 0, 0)'), JSON.stringify(sidebar));
    assert.ok(sidebar.groups.length === 2 && sidebar.groups.every(g => g.bg === 'rgba(0, 0, 0, 0)' && g.blur === 'none'), JSON.stringify(sidebar));
    assert.notEqual(sidebar.selected, 'rgba(0, 0, 0, 0)', 'The active conversation keeps its accent');
    await page.hover('.linger-ui-sidebar__item:not(.active)');
    assert.notEqual(await page.$eval('.linger-ui-sidebar__item:not(.active)', el => getComputedStyle(el).backgroundColor), 'rgba(0, 0, 0, 0)', 'Hover remains visible');
    await page.mouse.move(1100, 800);
    await page.$eval('.linger-ui-sidebar__list', el => { el.scrollTop = 500; el.dispatchEvent(new Event('scroll')); });
    await page.waitForSelector('.linger-ui-sidebar__group-head[data-linger-stuck]');
    assert.notEqual(await page.$eval('.linger-ui-sidebar__group-head[data-linger-stuck]', el => getComputedStyle(el).backgroundColor), 'rgba(0, 0, 0, 0)', 'A stuck header masks rows scrolling behind it');
    await page.$eval('.linger-ui-sidebar__list', el => { el.scrollTop = 0; el.dispatchEvent(new Event('scroll')); });
    await page.waitForFunction(() => !document.querySelector('.linger-ui-sidebar__group-head[data-linger-stuck]'));
    await page.screenshot({ path: path.join(out, 'saved.png') });
    await page.reload({ waitUntil: 'networkidle2' });
    assert.deepEqual(await verify(), saved, 'Persisted background survives a fresh application boot');
    await open();
    const preview = await page.$eval('.linger-ui-bg-option.active .linger-ui-bg-option__preview', el => getComputedStyle(el).backgroundImage.length);
    assert.ok(preview > 2097152, 'Custom thumbnail also renders the large image');
    const overlayLayers = await page.evaluate(() => {
      const ctx = document.createElement('canvas').getContext('2d');
      const alpha = el => { ctx.clearRect(0, 0, 1, 1); ctx.fillStyle = getComputedStyle(el).backgroundColor; ctx.fillRect(0, 0, 1, 1); return ctx.getImageData(0, 0, 1, 1).data[3] / 255; };
      return { drawer: alpha(document.querySelector('.settings-drawer')) };
    });
    await page.click('.linger-ui-font-settings__select .base-select__trigger');
    await page.waitForSelector('.base-select.is-open .base-select__dropdown', { visible: true, timeout: 6000 });
    overlayLayers.menu = await page.$eval('.base-select.is-open .base-select__dropdown', el => {
      const ctx = document.createElement('canvas').getContext('2d'); ctx.fillStyle = getComputedStyle(el).backgroundColor; ctx.fillRect(0, 0, 1, 1); return ctx.getImageData(0, 0, 1, 1).data[3] / 255;
    });
    await page.click('.base-select.is-open .base-select__trigger');
    await page.evaluate(() => [...document.querySelectorAll('.settings-drawer .base-tabs__item')].find(el => el.textContent.trim() === '会话设置').click());
    const nickname = '.settings-drawer input[maxlength="8"]';
    const previousNickname = await page.$eval(nickname, el => { const old = el.value; el.value = ''; el.dispatchEvent(new Event('input', { bubbles: true })); return old; });
    await page.focus(nickname); await page.keyboard.type('glass');
    assert.equal(await page.$eval(nickname, el => el === document.activeElement && el.value === 'glass'), true, 'The protected form retains keyboard focus and input');
    await page.$eval(nickname, (el, value) => { el.value = value; el.dispatchEvent(new Event('input', { bubbles: true })); }, previousNickname);
    assert.equal(await page.evaluate(() => [...document.querySelectorAll('.linger-reply-sound button')].find(el => el.textContent.includes('恢复默认'))?.disabled), true, 'Disabled controls remain disabled');
    await page.evaluate(() => [...document.querySelectorAll('.settings-drawer button')].find(el => el.textContent.includes('更换头像')).click());
    await page.waitForFunction(() => [...document.querySelectorAll('.linger-ui-modal')].some(el => el.getClientRects().length && el.textContent.includes('选择头像')));
    overlayLayers.modal = await page.evaluate(() => {
      const el = [...document.querySelectorAll('.linger-ui-modal')].find(el => el.getClientRects().length && el.textContent.includes('选择头像'));
      const ctx = document.createElement('canvas').getContext('2d'); ctx.fillStyle = getComputedStyle(el).backgroundColor; ctx.fillRect(0, 0, 1, 1);
      const alpha = ctx.getImageData(0, 0, 1, 1).data[3] / 255;
      el.querySelector('.linger-ui-modal__close').click(); return alpha;
    });
    assert.ok(Object.values(overlayLayers).every(alpha => Math.abs(alpha - .96) < .01), JSON.stringify(overlayLayers));
    await page.evaluate(() => [...document.querySelectorAll('.settings-drawer .base-tabs__item')].find(el => el.textContent.trim() === '外观').click());
    await page.evaluate(() => [...document.querySelectorAll('.settings-drawer button')].find(b => b.textContent.includes('清除自定义背景')).click());
    await save();
    await page.waitForFunction(() => getComputedStyle(document.querySelector('.linger-ui-app-shell')).backgroundImage === 'none');
    assert.equal(await page.$eval('.linger-ui-app-shell', el => el.classList.contains('linger-has-background')), false);
    assert.equal(await page.$eval('.linger-ui-sidebar', el => getComputedStyle(el).marginLeft), baselineSidebarMargin, 'Disabling the image restores the default sidebar');
    assert.equal(await page.evaluate(() => document.documentElement.hasAttribute('data-linger-window-background')), false);
    assert.equal(await page.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue('--linger-ui-surface-2').trim()), baselineSurface, 'Disabling the image restores original portal theme tokens');
    await open();
    await page.evaluate(() => [...document.querySelectorAll('.linger-ui-bg-option')].find(b => b.textContent.includes('极光')).click());
    await save();
    await page.waitForFunction(() => getComputedStyle(document.querySelector('.linger-ui-app-shell'), '::before').backgroundImage.includes('data:image/svg+xml'));
    assert.deepEqual(errors, []);
    // Verify real theme changes and narrow desktop geometry without resizing a native WebView.
    const themes = await page.evaluate(async () => (await import('/assets/colorTheme-CIeXqpaX.js')).t.map(t => t.id));
    const themeReports = [];
    for (const theme of themes) {
      const expected = await page.evaluate(async theme => {
        __lingerThemePreview.value = theme;
        return (await import('/assets/colorTheme-CIeXqpaX.js')).r(theme)['--linger-ui-main-bg'];
      }, theme);
      await page.waitForFunction(expected => document.querySelector('.linger-ui-app-shell').style.getPropertyValue('--linger-ui-main-bg') === expected, {}, expected);
      await page.setViewport({ width: theme === 'daylight' ? 1280 : 900, height: 820 });
      await page.screenshot({ path: path.join(out, theme + '.png') });
      themeReports.push(await page.evaluate(theme => {
        const ctx = document.createElement('canvas').getContext('2d');
        const rgba = color => { ctx.clearRect(0, 0, 1, 1); ctx.fillStyle = color; ctx.fillRect(0, 0, 1, 1); return [...ctx.getImageData(0, 0, 1, 1).data].map(v => v / 255); };
        const luminance = rgb => rgb.slice(0, 3).map(v => v <= .04045 ? v / 12.92 : ((v + .055) / 1.055) ** 2.4).reduce((sum, v, i) => sum + v * [.2126, .7152, .0722][i], 0);
        const contrast = (a, b) => (Math.max(a, b) + .05) / (Math.min(a, b) + .05);
        const parent = rgba(getComputedStyle(document.querySelector('.linger-ui-main__body-wrapper')).backgroundColor);
        const cards = [...document.querySelectorAll('.linger-ui-msgs .linger-ui-bubble-wrap')].map(el => {
          const color = rgba(getComputedStyle(el).color), bg = rgba(getComputedStyle(el).backgroundColor);
          return { alpha: bg[3], contrast: Math.min(...[0, 1].map(photo => {
            const underneath = parent.slice(0, 3).map(v => v * parent[3] + photo * (1 - parent[3]));
            return contrast(luminance(color), luminance(bg.slice(0, 3).map((v, i) => v * bg[3] + underneath[i] * (1 - bg[3]))));
          })) };
        });
        return { theme, width: innerWidth, rootWidth: document.querySelector('.linger-ui-app-shell').clientWidth,
          overflow: document.documentElement.scrollWidth > innerWidth,
          active: document.querySelector('.linger-ui-app-shell').classList.contains('linger-has-background'), cards };
      }, theme));
    }
    assert.ok(themeReports.every(r => !r.overflow && r.width === r.rootWidth && r.active));
    assert.ok(themeReports.every(r => r.cards.every(card => Math.abs(card.alpha - .65) < .01 && card.contrast >= 4.5)), JSON.stringify(themeReports));
    const emulation = await page.createCDPSession();
    await emulation.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-transparency', value: 'reduce' }] });
    assert.equal(await page.evaluate(() => matchMedia('(prefers-reduced-transparency: reduce)').matches), true);
    const reduced = await page.evaluate(() => getComputedStyle(document.querySelector('.linger-ui-msgs .linger-ui-bubble-wrap')).backgroundColor);
    assert.ok(!reduced.includes(' / '), 'Reduced transparency uses an opaque content surface');
    await emulation.send('Emulation.setEmulatedMedia', { features: [] }); await emulation.detach();
    fs.writeFileSync(path.join(out, 'report.json'), JSON.stringify({ ok: true, bytes: fs.statSync(file).size, saved, preview, surfaces, sidebar, layers, overlayLayers, themeReports }, null, 2));
    console.log('PASS: <2MB upload with >2MB data URL, 40% opacity, preview, save, reboot, clear and built-in preset');
  } finally { await browser?.close(); await new Promise(resolve => server.close(resolve)); }
})().catch(e => { console.error(e); process.exitCode = 1; });
