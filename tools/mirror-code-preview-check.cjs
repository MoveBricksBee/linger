// Render the shipped mirror and hover functions with real Vue, highlighting and CSS.
// Runs in a separate headless browser; never changes the native WebView viewport.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const root = path.resolve(__dirname, '..');
const assets = path.join(root, 'frontend/assets');
const source = fs.readFileSync(path.join(assets, 'AppShell-BD2qs8dX.js'), 'utf8');
const output = path.join(root, '.linger-recon');

function extract(name) {
  const start = source.indexOf('function ' + name + '(');
  assert.ok(start >= 0, 'Missing function ' + name);
  let depth = 0;
  for (let i = source.indexOf('{', start); i < source.length; i++) {
    if (source[i] === '{') depth++;
    else if (source[i] === '}' && --depth === 0) return source.slice(start, i + 1);
  }
  throw Error('Unclosed function ' + name);
}
const imports = source.split('\n').filter(line => /^import .*from "\.\/(?:charts-|vue-vendor-|highlight-)/.test(line)).join('\n');
const highlighter = source.slice(source.indexOf('_0x3454bd.registerLanguage('), source.indexOf('var Gc ='));
const functions = [
  'Jc', 'ol', 'sl', 'cl', 'lingerMirrorFileExt', 'lingerMirrorFileLang',
  'lingerMirrorFileLangLabel', 'lingerMirrorEscapeHtml', 'lingerMirrorHighlightHtml',
  'lingerMirrorClipPreviewLine', 'lingerMirrorCodeSpan', 'lingerMirrorDiffView',
  'lingerMirrorSnippetPre', 'lingerMirrorModifiedText', 'lingerMirrorFileIsMarkdown',
  'lingerMirrorHoverKind', 'lingerMirrorHoverText', 'lingerMirrorHoverCodeView',
  'lingerMirrorHoverDisposePreview', 'lingerMirrorHoverEnsure', 'lingerMirrorHoverPlace',
  'lingerMirrorHoverFollow', 'lingerMirrorHoverHold', 'lingerMirrorHoverInside',
  'lingerMirrorHoverScheduleHide', 'lingerMirrorHoverHide', 'lingerMirrorHoverSurface',
  'lingerMirrorHoverShowNote', 'lingerMirrorHoverPaintMarkdown', 'lingerMirrorHoverPaint',
  'lingerMirrorHoverSync', 'lingerMirrorHoverShow', 'lingerMirrorStepKey'
].map(extract).join('\n');
const stateStart = source.indexOf('var lingerMirrorHover = {');
const state = source.slice(stateStart, source.indexOf('\n};', stateStart) + 3);
const fixtures = {
  html: { path: 'C:/workspace/web/index.html', lines: [
    { t: ' ', n: 1, s: '<!doctype html>' },
    { t: ' ', n: 2, s: '<html lang="zh-CN">' },
    { t: ' ', n: 3, s: '<head>' },
    { t: '-', n: 4, s: '  <title>旧的标题</title>' },
    { t: '+', n: 4, s: '  <title>资料问答助手</title>' },
    { t: '+', n: 5, s: '  <meta charset="UTF-8">' },
    { t: '+', n: 6, s: '  <link rel="stylesheet" href="styles.css">' },
    { t: ' ', n: 7, s: '</head>' },
    { t: '+', n: 8, s: '<body>' },
    { t: '+', n: 9, s: '  <div class="app">' },
    { t: '+', n: 10, s: '    <header class="app-header">资料问答助手</header>' },
    { t: '+', n: 11, s: '    <main class="workspace"></main>' },
    { t: '+', n: 12, s: '  </div>' },
    { t: '+', n: 13, s: '</body>' },
    { t: ' ', n: 14, s: '</html>' }
  ] },
  css: { path: 'C:/workspace/web/styles.css', lines: [
    { t: ' ', n: 1, s: ':root {' },
    { t: '-', n: 2, s: '  --text-primary: #fff;' },
    { t: '+', n: 2, s: '  --text-primary: #e6edf3;' },
    { t: '+', n: 3, s: '  --font: ui-sans-serif, system-ui, sans-serif;' },
    { t: ' ', n: 4, s: '}' }
  ] },
  js: { path: 'C:/workspace/web/app.js', lines: [
    { t: ' ', n: 1, s: 'export function answer(question) {' },
    { t: '-', n: 2, s: '  return "旧答案";' },
    { t: '+', n: 2, s: '  const ready = question.length > 0;' },
    { t: '+', n: 3, s: '  return ready ? "可核对的答案" : null;' },
    { t: ' ', n: 4, s: '}' }
  ] }
};
const fixtureModule = imports + '\n' + highlighter + '\n' + functions + '\n' + state + `
var lingerMirrorSeenMode = '';
var lingerMirrorBodyCache = new Map();
function lingerMirrorEnsureFileBody() {}
function lingerMirrorMarkdownHtml(text) { return '<p>' + Jc(text) + '</p>'; }
const samples = ${JSON.stringify(fixtures)};
let mirrorApp;
window.previewFixture = {
  samples,
  show(name, override) {
    lingerMirrorHoverHide(true);
    const fixture = override || samples[name];
    const body = { kind: 'diff', lang: lingerMirrorFileLang(fixture.path), lines: fixture.lines, total: fixture.lines.length, truncated: !!fixture.truncated };
    mirrorApp?.unmount();
    mirrorApp = lingerMirrorCreatePreviewApp({ render: () => lingerMirrorDiffView(body, null, false) });
    mirrorApp.mount(document.querySelector('#inline'));
    document.querySelector('#file-path').textContent = fixture.path;
    document.querySelector('#file-lang').textContent = lingerMirrorFileLangLabel(fixture.path);
    lingerMirrorBodyCache.set('fixture/change', body);
    lingerMirrorHoverShow(document.querySelector('#anchor'), { bubbleId: 'change' }, { type: 'file', op: 'edit', path: fixture.path }, 'fixture', true, { x: 340, y: 190 });
  },
  code(text) { lingerMirrorHoverPaint('code', 'app.js', { kind: 'snippet', text }, lingerMirrorHover.gen); },
  markdown() { lingerMirrorHoverPaint('markdown', 'plan.md', { kind: 'markdown', text: '计划预览正常' }, lingerMirrorHover.gen); },
  note() { lingerMirrorHoverPaint('diff', 'app.js', { kind: 'note', text: '没有文本差异' }, lingerMirrorHover.gen); },
  stale() { lingerMirrorHoverPaint('diff', 'app.js', { kind: 'note', text: '过期内容' }, lingerMirrorHover.gen - 1); },
  hasApp() { return !!lingerMirrorHover.app; }
};
window.previewFixture.show('html');
window.fixtureReady = true;
`;
const html = `<!doctype html><html data-v-16f19d09><head><meta charset="utf-8">
${['style-dvEcO-n1.css', 'perf-override.css', 'linger-panel.css', 'linger-shape.css'].map(n => '<link rel="stylesheet" href="/assets/' + n + '">').join('\n')}
<style>body{margin:0;background:var(--linger-ui-bg);color:var(--linger-ui-text);font-family:var(--linger-ui-font)}main{padding:28px;max-width:1000px}#anchor{padding:14px;margin-top:16px}h1{font-size:16px;font-weight:500;margin:0 0 18px}.preview-head{display:flex;align-items:center;gap:12px}#file-path{font:500 var(--linger-ui-fs-11)/1.55 var(--linger-ui-mono)}#inline{margin-top:10px}.linger-ui-mirror__filecard--inline{margin-left:0}</style>
</head><body><main><h1>镜像与差异弹框 · 同一套代码样式</h1><div id="anchor" class="linger-ui-mirror__filecard linger-ui-mirror__filecard--inline linger-ui-mirror__filecard--edit linger-ui-mirror__filecard--open"><div class="preview-head"><span id="file-path"></span><span id="file-lang" class="linger-ui-mirror__file-lang"></span><button class="linger-ui-mirror__file-open">对比改动</button></div><div id="inline"></div></div></main><script type="module" src="/assets/preview-fixture.js"></script></body></html>`;

(async () => {
  fs.mkdirSync(output, { recursive: true });
  const server = http.createServer((req, res) => {
    const pathname = new URL(req.url, 'http://localhost').pathname;
    if (pathname === '/') { res.setHeader('Content-Type', 'text/html; charset=utf-8'); res.end(html); return; }
    if (pathname === '/assets/preview-fixture.js') { res.setHeader('Content-Type', 'text/javascript; charset=utf-8'); res.end(fixtureModule); return; }
    const file = path.resolve(root, 'frontend', '.' + pathname);
    if (!file.startsWith(assets + path.sep) || !fs.existsSync(file)) { res.writeHead(404); res.end(); return; }
    res.setHeader('Content-Type', file.endsWith('.js') ? 'text/javascript' : 'text/css');
    fs.createReadStream(file).pipe(res);
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  let browser;
  try {
    const executablePath = ['C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', 'C:/Program Files/Microsoft/Edge/Application/msedge.exe'].find(fs.existsSync);
    assert.ok(executablePath, 'Edge is installed');
    browser = await puppeteer.launch({ executablePath, headless: true });
    const page = await browser.newPage();
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    // This page belongs to the separate headless browser, never the native app.
    await page.setViewport({ width: 1200, height: 820, deviceScaleFactor: 1 });
    await page.goto('http://127.0.0.1:' + server.address().port, { waitUntil: 'networkidle0' });
    await page.waitForFunction(() => window.fixtureReady);
    const results = [];
    for (const name of Object.keys(fixtures)) {
      await page.evaluate(name => window.previewFixture.show(name), name);
      await page.waitForSelector('.linger-ui-mirror-hover.is-on .linger-ui-mirror__difftext');
      const proof = await page.evaluate(() => {
        const inline = document.querySelector('#inline');
        const popup = document.querySelector('.linger-ui-mirror-hover__editor');
        const rowStyles = root => ['.linger-ui-mirror__difftext', '.linger-ui-mirror__diffno', '.linger-ui-mirror__diffsign', '.linger-ui-mirror__diffline--add', '.linger-ui-mirror__diffline--del'].map(selector => {
          const s = getComputedStyle(root.querySelector(selector));
          return { selector, font: s.fontFamily, size: s.fontSize, weight: s.fontWeight, lineHeight: s.lineHeight, color: s.color, background: s.backgroundColor, whiteSpace: s.whiteSpace };
        });
        const tokens = root => [...root.querySelectorAll('.hljs [class^="hljs-"]')].map(n => ({ text: n.textContent, class: n.className, color: getComputedStyle(n).color, weight: getComputedStyle(n).fontWeight }));
        return { mirror: rowStyles(inline), popup: rowStyles(popup), mirrorTokens: tokens(inline), popupTokens: tokens(popup), source: [...popup.querySelectorAll('.linger-ui-mirror__difftext')].map(n => n.textContent), editorCount: popup.querySelectorAll('.monaco-editor').length };
      });
      assert.deepEqual(proof.popup, proof.mirror, name + ' uses identical fonts, spacing and diff colors');
      assert.ok(proof.popupTokens.length > 0, name + ' is syntax highlighted');
      assert.deepEqual(proof.popupTokens, proof.mirrorTokens, name + ' token styling matches');
      assert.deepEqual(proof.source, fixtures[name].lines.map(line => line.s), name + ' preserves every source character');
      assert.equal(proof.editorCount, 0);
      results.push({ name, lines: proof.source.length, tokens: proof.popupTokens.length, style: proof.popup[0] });
    }
    const longLine = '  const escaped = "<img src=x onerror=window.fixtureInjected=true>"; // ' + '完整长行'.repeat(180);
    await page.evaluate(longLine => window.previewFixture.show('', { path: 'app.js', lines: [{ t: '+', n: 200, s: longLine }, ...Array.from({ length: 100 }, (_, i) => ({ t: '+', n: i + 201, s: '  const row' + i + ' = ' + i + ';' }))], truncated: true }), longLine);
    const overflow = await page.evaluate(() => {
      const host = document.querySelector('.linger-ui-mirror-hover__editor');
      host.scrollTop = 400; host.scrollLeft = 200;
      const selection = getSelection(), range = document.createRange();
      range.selectNodeContents(host.querySelector('.linger-ui-mirror__diffline')); selection.removeAllRanges(); selection.addRange(range);
      return { text: host.querySelector('.linger-ui-mirror__difftext').textContent, selected: selection.toString(), x: host.scrollLeft, y: host.scrollTop, truncated: host.textContent.includes('共 101 行'), injected: !!window.fixtureInjected || !!host.querySelector('img'), rows: host.querySelectorAll('.linger-ui-mirror__diffline').length };
    });
    assert.equal(overflow.text, longLine, 'Popover never applies the 500-character inline clipping');
    assert.equal(overflow.selected, longLine, 'Copying a code row excludes its line number and sign');
    assert.ok(overflow.x > 0 && overflow.y > 0, 'Both scroll axes are usable');
    assert.equal(overflow.truncated, true, 'Partial source records retain their truncation notice');
    assert.equal(overflow.injected, false, 'Highlighted HTML stays inert');
    assert.equal(overflow.rows, 101);
    // Backgrounds must cover the shared scroll width, including short/empty rows.
    const backgroundCoverage = [];
    const mixedLines = [
      { t: ' ', n: 1, s: 'def inspect_thread(args):' },
      { t: '-', n: 2, s: '    parser.add_argument("--read-only", action="store_true", help="Read metadata")' },
      { t: '+', n: 2, s: '    parser.add_argument("--read-only", action="store_true", help="Exercise MCP with zero model turns; preserve the full diagnostic output")' },
      { t: '+', n: 3, s: '' },
      { t: '-', n: 4, s: '    timeout = 15' },
      { t: '+', n: 4, s: '    timeout = 25' }
    ];
    for (const [width, fontSize] of [[1200, '13px'], [700, '21px'], [390, '16px']]) {
      await page.setViewport({ width, height: 820, deviceScaleFactor: 1 });
      await page.evaluate(({ fontSize, lines }) => {
        document.documentElement.style.setProperty('--linger-ui-fs-11', fontSize);
        window.previewFixture.show('', { path: 'tools/thread_check.py', lines });
      }, { fontSize, lines: mixedLines });
      await page.waitForFunction(() => getComputedStyle(document.querySelector('.linger-ui-mirror-hover__card')).transform === 'none');
      for (const fraction of [0, 0.5, 1]) {
        const proof = await page.evaluate(fraction => {
          const host = document.querySelector('.linger-ui-mirror-hover__editor');
          const view = host.querySelector('.linger-ui-mirror__diffview');
          host.scrollTop = 0;
          host.scrollLeft = (host.scrollWidth - host.clientWidth) * fraction;
          const bounds = view.getBoundingClientRect();
          const viewport = host.getBoundingClientRect();
          return {
            scrollLeft: host.scrollLeft,
            maxScroll: host.scrollWidth - host.clientWidth,
            viewWidth: bounds.width,
            viewportRight: viewport.left + host.clientWidth,
            rows: [...view.querySelectorAll('.linger-ui-mirror__diffline')].map(row => {
              const rect = row.getBoundingClientRect();
              const text = row.querySelector('.linger-ui-mirror__difftext');
              return { left: rect.left, right: rect.right, width: rect.width,
                contentRight: text.getBoundingClientRect().left + text.scrollWidth,
                background: getComputedStyle(row).backgroundColor };
            })
          };
        }, fraction);
        assert.ok(proof.maxScroll > 0, 'Mixed diff rows require horizontal scrolling');
        for (const row of proof.rows) {
          assert.ok(row.contentRight <= row.right + 1, 'Diff row background covers every source character: ' + JSON.stringify({ width, fontSize, fraction, ...proof }));
          assert.ok(row.right >= proof.viewportRight - 1, 'Diff row background reaches the visible right edge at every scroll position');
          assert.ok(Math.abs(row.width - proof.viewWidth) <= 1, 'Short, empty and context rows share the widest diff row');
        }
        assert.notEqual(proof.rows[1].background, proof.rows[2].background, 'Deletion and addition retain distinct colors');
        assert.equal(proof.rows[2].background, proof.rows[3].background, 'Blank added lines retain their full background');
        backgroundCoverage.push({ width, fontSize, fraction, ...proof });
        if (width === 700 && fraction === 0.5) {
          await page.screenshot({ path: path.join(output, 'mirror-code-preview-long-scrolled.png') });
        }
      }
    }
    await page.evaluate(() => document.documentElement.style.removeProperty('--linger-ui-fs-11'));
    await page.setViewport({ width: 1200, height: 820, deviceScaleFactor: 1 });
    await page.evaluate(() => window.previewFixture.code('  const answer = "已高亮";\n\treturn answer;'));
    assert.equal(await page.$eval('.linger-ui-mirror-hover__editor pre', n => n.textContent), '  const answer = "已高亮";\n\treturn answer;');
    await page.evaluate(() => window.previewFixture.markdown());
    assert.equal(await page.$eval('.linger-ui-mirror-hover__preview p', n => n.textContent), '计划预览正常');
    assert.equal(await page.evaluate(() => window.previewFixture.hasApp()), false, 'Switching to Markdown unmounts the code preview');
    await page.evaluate(() => window.previewFixture.note());
    await page.evaluate(() => window.previewFixture.stale());
    assert.equal(await page.$eval('.linger-ui-mirror-hover__note', n => n.textContent), '没有文本差异');
    await page.evaluate(() => window.previewFixture.show('html'));
    await page.waitForSelector('.linger-ui-mirror-hover.is-on');
    await page.waitForFunction(() => getComputedStyle(document.querySelector('.linger-ui-mirror-hover__card')).opacity === '1');
    await page.screenshot({ path: path.join(output, 'mirror-code-preview-desktop.png') });
    await page.keyboard.press('Escape');
    assert.equal(await page.$eval('.linger-ui-mirror-hover', n => n.classList.contains('is-on')), false);
    assert.equal(await page.evaluate(() => window.previewFixture.hasApp()), false, 'Closing unmounts the code preview');
    for (const fontSize of ['16px', '21px']) {
      await page.evaluate(fontSize => { document.documentElement.style.setProperty('--linger-ui-fs-11', fontSize); window.previewFixture.show('js'); }, fontSize);
      const sizes = await page.$$eval('.linger-ui-mirror__difftext', ns => [...new Set(ns.map(n => getComputedStyle(n).fontSize))]);
      assert.deepEqual(sizes, [fontSize], 'Mirror and popup track the same user font setting');
    }
    await page.evaluate(() => document.documentElement.style.removeProperty('--linger-ui-fs-11'));
    await page.setViewport({ width: 390, height: 844, deviceScaleFactor: 1 });
    await page.evaluate(() => window.previewFixture.show('css'));
    await page.waitForSelector('.linger-ui-mirror-hover.is-on');
    await page.waitForFunction(() => getComputedStyle(document.querySelector('.linger-ui-mirror-hover__card')).transform === 'none');
    const bounds = await page.$eval('.linger-ui-mirror-hover__card', n => { const r = n.getBoundingClientRect(); return { x: r.x, right: r.right, bottom: r.bottom }; });
    assert.ok(bounds.x >= 0 && bounds.right <= 390 && bounds.bottom <= 844, 'Popup fits a narrow window');
    await page.screenshot({ path: path.join(output, 'mirror-code-preview-narrow.png') });
    await page.$eval('.linger-ui-mirror-hover__x', n => n.click());
    assert.equal(await page.evaluate(() => window.previewFixture.hasApp()), false);
    assert.deepEqual(errors, [], 'No browser runtime errors');
    const report = { ok: true, results, longLineCharacters: longLine.length, scroll: { x: overflow.x, y: overflow.y }, backgroundCoverage, narrowWindow: bounds, browserErrors: errors, nativeViewportChanged: false };
    fs.writeFileSync(path.join(output, 'mirror-code-preview-result.json'), JSON.stringify(report, null, 2));
    console.log(JSON.stringify(report));
  } finally {
    if (browser) await browser.close();
    await new Promise(resolve => server.close(resolve));
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
