// Real desktop assets with isolated IPC; no native window or real chat is used.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
let fixture = fs.readFileSync(path.join(__dirname, 'chatgpt-scroll-smoke.cjs'), 'utf8');
if (process.env.LINGER_DESKTOP_FIXTURE_ROOT) {
  fixture = fixture.replace("const root = path.join(__dirname, '../frontend');",
    'const root = ' + JSON.stringify(path.resolve(process.env.LINGER_DESKTOP_FIXTURE_ROOT)) + ';');
}
const { server } = new Function('require', '__dirname', fixture.slice(0, fixture.indexOf('(async () =>')) + '\nreturn {server};')(require, __dirname);
const output = path.resolve(process.argv[2] || path.join(__dirname, '../.linger-recon/pc-ui-unification-20261027'));
fs.mkdirSync(output, { recursive: true });

(async () => {
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  let browser;
  const report = [], errors = [];
  try {
    browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
      headless: true, args: ['--no-first-run', '--disable-gpu'] });
    const page = await browser.newPage();
    page.on('pageerror', error => errors.push(error.message));
    await page.setViewport({ width: 1280, height: 900 });
    await page.goto('http://127.0.0.1:' + server.address().port, { waitUntil: 'networkidle2' });
    await page.waitForSelector('.linger-ui-msg-row');
    await page.evaluate(() => {
      const state = window.__responses.get_state;
      state.settings.autoCollapseLongMessages = false;
      window.__responses.get_local_settings.autoCollapseLongMessages = false;
      const avatar = 'data:image/svg+xml,' + encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><rect width="32" height="32" rx="8" fill="#718096"/><text x="16" y="22" text-anchor="middle" font-family="sans-serif" font-size="18" fill="white">U</text></svg>');
      state.settings.avatar = avatar;
      window.__responses.get_local_settings.avatar = avatar;
      state.sessions[0].title = '桌面界面 · 视觉与交互验证';
      state.sessions[0].messages = [
        { id: 'design-user', role: 'user', ts: Date.now() - 5000, body: '统一 PC 的视觉层级，保留主题、字体设置和全部操作。' },
        { id: 'design-answer', role: 'assistant', ts: Date.now() - 4000,
          body: '### 桌面界面调整\n\n保持清晰的阅读层级，让常用操作有一致的反馈。\n\n- 统一工具栏与按钮规格\n- 稳定正文和输入区的宽度\n- 保留代码、表格和附件的完整内容\n\n' +
            '```javascript\nclass Desktop extends BaseSurface {}\nconst desktop = { theme: "follow preferences", phone: "unchanged" };\n' +
            'const longValue = "' + 'long_unbroken_content_'.repeat(70) + '";\n```\n\n' +
            '| ' + Array.from({ length: 36 }, (_, i) => '字段 ' + i).join(' | ') + ' |\n| ' +
            Array(36).fill('---').join(' | ') + ' |\n| ' + Array(36).fill('完整数据').join(' | ') + ' |' },
        { id: 'design-short', role: 'assistant', ts: Date.now() - 1000, body: '正在核对交互和长内容布局。' },
      ];
      window.__emitState();
    });
    await page.waitForSelector('[data-linger-message-id="design-answer"] table');
    const themes = await page.evaluate(async () => (await import('/assets/colorTheme-CIeXqpaX.js')).t.map(theme => theme.id));
    for (const theme of themes) for (const width of [980, 1280, 1920]) {
      await page.setViewport({ width, height: 900 });
      await page.evaluate(theme => {
        window.__responses.get_state.settings.colorTheme = theme;
        window.__responses.get_local_settings.colorTheme = theme;
        window.__emitState();
      }, theme);
      await page.waitForFunction(theme => document.documentElement.getAttribute('data-linger-theme') === theme, {}, theme);
      await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
      await page.waitForFunction(() => document.querySelector('.linger-ui-sidebar__new-session').getAnimations().every(animation => animation.playState !== 'running'));
      const layout = await page.evaluate(() => {
        const rect = el => el.getBoundingClientRect().toJSON();
        const row = document.querySelector('[data-linger-message-id="design-answer"]');
        const code = row.querySelector('pre code') || row.querySelector('pre'), table = row.querySelector('table');
        const compose = document.querySelector('.linger-ui-composer__input-wrap');
        const send = document.querySelector('.linger-ui-composer__send-inline');
        const tools = [...document.querySelectorAll('.linger-ui-titlebar .base-select__trigger, .linger-ui-titlebar .linger-titlebar-settings, .linger-ui-titlebar .linger-ui-status-btn')]
          .filter(el => el.getBoundingClientRect().width > 0 && el.getBoundingClientRect().height > 0);
        const canvas = document.createElement('canvas'), ctx = canvas.getContext('2d');
        const rgb = color => { ctx.clearRect(0, 0, 1, 1); ctx.fillStyle = color; ctx.fillRect(0, 0, 1, 1); return [...ctx.getImageData(0, 0, 1, 1).data].slice(0, 3); };
        const lum = color => rgb(color).map(v => { v /= 255; return v <= .04045 ? v / 12.92 : ((v + .055) / 1.055) ** 2.4; })
          .reduce((sum, v, i) => sum + v * [.2126, .7152, .0722][i], 0);
        const button = getComputedStyle(document.querySelector('.linger-ui-sidebar__new-session'));
        const l1 = lum(button.color), l2 = lum(button.backgroundColor);
        const tokens = [...row.querySelectorAll('.hljs, .hljs-keyword, .hljs-string, .hljs-attr, .hljs-title, .hljs-punctuation')].slice(0, 18);
        const syntaxContrast = tokens.map(token => {
          const fg = lum(getComputedStyle(token).color);
          // Code surfaces may be transparent; composite the actual ancestor chain.
          const layers = []; let node = token;
          while (node) { layers.push(getComputedStyle(node).backgroundColor); node = node.parentElement; }
          let bg = [255, 255, 255];
          for (const color of layers.reverse()) {
            ctx.clearRect(0, 0, 1, 1); ctx.fillStyle = color; ctx.fillRect(0, 0, 1, 1);
            const pixel = ctx.getImageData(0, 0, 1, 1).data, alpha = pixel[3] / 255;
            bg = bg.map((v, i) => pixel[i] * alpha + v * (1 - alpha));
          }
          const bgl = lum('rgb(' + bg.join(',') + ')');
          return (Math.max(fg, bgl) + .05) / (Math.min(fg, bgl) + .05);
        });
        return { rootFits: document.documentElement.scrollWidth <= innerWidth,
          messagesFit: document.querySelector('.linger-ui-msgs').scrollWidth <= document.querySelector('.linger-ui-msgs').clientWidth,
          row: rect(row), timeline: rect(document.querySelector('.linger-ui-msgs')), compose: rect(compose), send: rect(send), code: { client: code.clientWidth, scroll: code.scrollWidth },
          mirrors: [...document.querySelectorAll('.linger-ui-msgs > .linger-ui-mirror, .linger-ui-msgs > .linger-ui-mirror-live--solo')].filter(el => el.getBoundingClientRect().width > 0).map(rect),
          table: { client: table.clientWidth, scroll: table.scrollWidth },
          primaryContrast: (Math.max(l1, l2) + .05) / (Math.min(l1, l2) + .05),
          syntaxContrast,
          primaryColors: { color: button.color, background: button.backgroundColor, foregroundRgb: rgb(button.color), backgroundRgb: rgb(button.backgroundColor) },
          codeMarkup: code.outerHTML.slice(0, 1200),
          codeRegions: [...row.querySelectorAll('pre, pre code, .linger-ui-code-block-pre')].map(el => ({ tag: el.tagName, class: el.className, client: el.clientWidth, scroll: el.scrollWidth, whiteSpace: getComputedStyle(el).whiteSpace })),
          gutter: document.querySelector('.linger-ui-msgs').offsetWidth - document.querySelector('.linger-ui-msgs').clientWidth,
          tools: tools.map(el => ({ name: el.textContent.trim(), ...rect(el) })),
          editorFont: getComputedStyle(document.querySelector('.linger-ui-composer__textarea')).fontFamily,
          bubbleFont: getComputedStyle(row.querySelector('.linger-ui-bubble-wrap')).fontFamily,
        };
      });
      report.push({ theme, width, ...layout });
      assert.ok(layout.rootFits && layout.messagesFit, 'No page or timeline overflow: ' + theme + '/' + width);
      assert.ok(Math.abs(layout.row.width - (layout.timeline.width - layout.gutter - 32)) <= 1,
        'Messages fill the conversation width with 16px side gutters: ' + JSON.stringify({ theme, width, row: layout.row, timeline: layout.timeline }));
      const alignmentTolerance = Math.max(4, layout.gutter + 1);
      assert.ok(Math.abs(layout.row.left - layout.compose.left) < alignmentTolerance && Math.abs(layout.row.right - layout.compose.right) < alignmentTolerance,
        'Input and message column align: ' + JSON.stringify({ theme, width, row: layout.row, compose: layout.compose }));
      assert.ok(layout.mirrors.length && layout.mirrors.every(mirror => Math.abs(mirror.left - layout.row.left - 36) < 2 && mirror.right <= layout.row.right + 1),
        'History and live execution summaries align with the message content: ' + JSON.stringify({ theme, width, mirrors: layout.mirrors, row: layout.row }));
      assert.ok(layout.code.scroll > layout.code.client && layout.table.scroll > layout.table.client, 'Long code and tables retain horizontal scrolling');
      assert.ok(layout.primaryContrast >= 4.5, 'Primary action remains readable: ' + theme + ' ' + layout.primaryContrast);
      assert.ok(layout.syntaxContrast.length && layout.syntaxContrast.every(value => value >= 4.5), 'Code colors remain readable: ' + theme + ' ' + layout.syntaxContrast);
      assert.ok(layout.send.right <= layout.compose.right && layout.send.bottom <= layout.compose.bottom, 'Send button remains inside the editor');
      assert.ok(layout.tools.length >= 4 && layout.tools.every(tool => tool.height >= 40 && tool.left >= 0 && tool.right <= width),
        'Toolbar controls fit without clipping: ' + JSON.stringify(layout.tools));
      for (let i = 0; i < layout.tools.length; i++) for (let j = i + 1; j < layout.tools.length; j++) {
        const a = layout.tools[i], b = layout.tools[j];
        assert.ok(Math.min(a.right, b.right) - Math.max(a.left, b.left) <= 1 || Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top) <= 1,
          'Toolbar controls do not overlap');
      }
      if (width === 1280 && ['indigoCyan', 'daylight'].includes(theme)) {
        await page.$eval('.linger-ui-msgs', el => { el.dispatchEvent(new Event('pointerdown')); el.scrollTop = 0; });
        await page.screenshot({ path: path.join(output, 'desktop-' + theme + '.png') });
        await page.evaluate(() => { [...document.styleSheets].find(sheet => sheet.href?.includes('linger-desktop-polish.css')).disabled = true; });
        await page.screenshot({ path: path.join(output, 'before-' + theme + '.png') });
        await page.evaluate(() => { [...document.styleSheets].find(sheet => sheet.href?.includes('linger-desktop-polish.css')).disabled = false; });
      }
      if (width === 1920 && theme === 'indigoCyan') {
        await page.$eval('.linger-ui-msgs', el => { el.dispatchEvent(new Event('pointerdown')); el.scrollTop = 0; });
        await page.screenshot({ path: path.join(output, 'desktop-wide.png') });
      }
    }
    await page.hover('.linger-ui-sidebar__item');
    assert.equal(await page.$eval('.linger-ui-sidebar__item', el => getComputedStyle(el).transform), 'none', 'Hover does not move list text');
    await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
    assert.equal(await page.$eval('.linger-ui-sidebar__new-session', el => getComputedStyle(el).transitionDuration), '0s');
    assert.equal(await page.$eval('.linger-ui-composer__send-inline', el => getComputedStyle(el).transitionDuration), '0s');
    await page.emulateMediaFeatures([]);
    await page.setViewport({ width: 1280, height: 900 });
    await page.evaluate(() => {
      const settings = window.__responses.get_state.settings;
      settings.fontFamily = 'custom'; settings.fontCustomFamily = 'Georgia'; settings.fontSize = 'xlarge';
      Object.assign(window.__responses.get_local_settings, settings); window.__emitState();
    });
    await page.waitForFunction(() => getComputedStyle(document.querySelector('.linger-ui-composer__textarea')).fontFamily.includes('Georgia'));
    const custom = await page.evaluate(() => ({
      editorFont: getComputedStyle(document.querySelector('.linger-ui-composer__textarea')).fontFamily,
      editorSize: parseFloat(getComputedStyle(document.querySelector('.linger-ui-composer__textarea')).fontSize),
      messageFont: getComputedStyle(document.querySelector('[data-linger-message-id="design-answer"] .linger-ui-bubble-wrap')).fontFamily,
    }));
    assert.ok(custom.messageFont.includes('Georgia') && custom.editorSize >= 16, 'User font family and size preferences remain effective: ' + JSON.stringify(custom));
    await page.setViewport({ width: 980, height: 900 });
    const customToolbar = await page.evaluate(() => [...document.querySelectorAll('.linger-ui-titlebar .base-select__trigger, .linger-ui-titlebar .linger-titlebar-settings, .linger-ui-titlebar .linger-ui-status-btn')]
      .map(el => ({ name: el.textContent.trim(), ...el.getBoundingClientRect().toJSON() })).filter(box => box.width > 0 && box.height > 0));
    assert.ok(customToolbar.every(box => box.left >= 0 && box.right <= 980), 'Custom font toolbar fits: ' + JSON.stringify(customToolbar));
    for (let i = 0; i < customToolbar.length; i++) for (let j = i + 1; j < customToolbar.length; j++) {
      const a = customToolbar[i], b = customToolbar[j];
      assert.ok(Math.min(a.right, b.right) - Math.max(a.left, b.left) <= 1 || Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top) <= 1,
        'Custom font toolbar controls do not overlap: ' + JSON.stringify(customToolbar));
    }
    assert.deepEqual(errors, []);
    assert.equal(await page.evaluate(() => window.__calls.some(([cmd]) => /submit_reply|send_reply/.test(cmd))), false);
    fs.writeFileSync(path.join(output, 'layout-results.json'), JSON.stringify(report, null, 2));
    console.log('PASS: 7 themes x 3 desktop widths; full-width messages and input, readable primary action, toolbar fit and separation, scrollable long code/tables, anchored send control, stable hover and reduced motion.');
  } catch (error) {
    fs.writeFileSync(path.join(output, 'layout-results.json'), JSON.stringify(report, null, 2));
    const page = browser && (await browser.pages()).at(-1);
    if (page) await page.screenshot({ path: path.join(output, 'failure.png') }).catch(() => {});
    throw error;
  } finally {
    if (browser) await browser.close();
    await new Promise(resolve => server.close(resolve));
  }
})().catch(error => { console.error(error.stack); process.exitCode = 1; server.close(); });
