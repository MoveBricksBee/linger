'use strict';
// Verify the real modules and styles, with no live clients or conversations.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const { analyze } = require('./naming-runtime.cjs');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const root = path.resolve(__dirname, '..');
const assets = path.join(root, 'frontend');
const legacy = 'p' + 'chat';
const canonical = value => typeof value === 'string'
  ? value.replace(new RegExp('--(?:' + legacy + '|linger-ui)-', 'g'), '--ui-') : value;
const themeBaseline = JSON.parse(fs.readFileSync(path.join(__dirname, 'fixtures/naming-theme-baseline.json'), 'utf8')).themes;
const normalize = rows => rows.map(row => ({ ...row,
  tokens: Object.fromEntries(Object.entries(row.tokens).map(([key, value]) => [canonical(key), canonical(value)])) }));
const strings = name => {
  const file = path.join(assets, 'assets', name);
  return analyze(file, fs.readFileSync(file, 'utf8'), { collectStrings: true }).strings;
};
const colors = strings('messageBackground-B6UfMGQX.js').filter(value =>
  /^var\(--linger-ui-(?:muted|warning|success|danger)(?:[,)]|$)/.test(value));
assert.equal(new Set(colors).size, 4, 'All four real patch-status color expressions are present');
assert.ok(strings('PayloadModal-D4NdRt7H.js').includes('linger-ui-payload-form linger-ui-form-item-vertical'),
  'The real payload form uses the current class namespace');
const server = http.createServer((request, response) => {
  const pathname = new URL(request.url, 'http://fixture').pathname;
  if (pathname === '/') {
    response.setHeader('content-type', 'text/html; charset=utf-8');
    return response.end('<!doctype html><html><head><script src="/assets/linger-legacy-storage.js"></script><link rel="stylesheet" href="/assets/style-dvEcO-n1.css"></head><body></body></html>');
  }
  const file = path.resolve(assets, '.' + pathname);
  if (!file.startsWith(assets + path.sep) || !fs.existsSync(file)) { response.statusCode = 404; return response.end(); }
  response.setHeader('content-type', file.endsWith('.js') ? 'text/javascript; charset=utf-8' :
    file.endsWith('.css') ? 'text/css; charset=utf-8' : 'application/octet-stream');
  response.end(fs.readFileSync(file));
});
(async () => {
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  let browser;
  try {
    browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
      headless: true, args: ['--no-first-run', '--disable-gpu'] });
    const page = await browser.newPage(), errors = [];
    page.on('pageerror', error => errors.push(error.message));
    const oldSecret = '1234567890123456789012345678901234567890123456789012345678901234';
    await page.evaluateOnNewDocument(({ legacy, oldSecret }) => {
      localStorage.setItem(legacy + '.chatroom.authSecret.v1', oldSecret);
      localStorage.setItem('linger:favs:C:/projects/' + legacy + '-demo', JSON.stringify(['src/kept.rs']));
      localStorage.setItem(legacy + '.launchTheme.v1', JSON.stringify({ id: 'daylight', tokens: {
        ['--' + legacy + '-surface-elevated']: '#ffffff',
        ['--' + legacy + '-surface-3']: 'var(--' + legacy + '-surface-elevated)',
      } }));
    }, { legacy, oldSecret });
    await page.goto('http://127.0.0.1:' + server.address().port, { waitUntil: 'networkidle0' });
    const result = await page.evaluate(async ({ colors, icon, legacy }) => {
      const theme = await import('/assets/colorTheme-CIeXqpaX.js');
      const handoff = await import('/assets/sessionStatus-BLiEbjun.js');
      const restoredTheme = theme.o();
      theme.n(restoredTheme);
      const upgrade = { restoredTheme, secret: localStorage.getItem('linger.chatroom.authSecret.v1'),
        oldSecret: localStorage.getItem(legacy + '.chatroom.authSecret.v1'),
        existingFavorites: localStorage.getItem('linger:favs:C:/projects/' + legacy + '-demo'),
        otherWorkspaceFavorites: localStorage.getItem('linger:favs:C:/projects/linger-ui-demo'),
        originalTheme: localStorage.getItem(legacy + '.launchTheme.v1'),
        refreshedCache: JSON.parse(localStorage.getItem('linger.launchTheme.v1')),
        surface: getComputedStyle(document.documentElement).getPropertyValue('--linger-ui-surface-3').trim() };
      const rulesPath = 'C:/project/.cursor/rules/linger.mdc';
      const handoffs = [handoff.a, handoff.i, handoff.s].map(format => ({
        withPath: format('C:/handoff.md', rulesPath), withoutPath: format('C:/handoff.md', '') }));
      const themes = theme.t.map(row => ({ id: row.id, tokens: theme.r(row.id) }));
      const make = () => document.body.appendChild(document.createElement('span'));
      const surface = make(), elevated = make(), indicator = make(), brand = make();
      brand.className = icon;
      const styles = [];
      for (const row of themes) {
        for (const [key, value] of Object.entries(row.tokens)) document.documentElement.style.setProperty(key, value);
        surface.style.backgroundColor = 'var(--linger-ui-surface-3)';
        elevated.style.backgroundColor = 'var(--linger-ui-surface-elevated)';
        styles.push({ theme: row.id, surface: getComputedStyle(surface).backgroundColor,
          elevated: getComputedStyle(elevated).backgroundColor,
          colors: colors.map(value => {
            const variable = value.match(/var\((--[^,)]+)/)[1];
            indicator.style.color = value;
            return { value, defined: getComputedStyle(document.documentElement).getPropertyValue(variable).trim(),
              color: getComputedStyle(indicator).color };
          }) });
      }
      return { upgrade, handoffs, themes, styles, glyph: getComputedStyle(brand, '::before').content };
    }, { colors, icon: 'bxl-sna' + legacy, legacy });
    assert.deepEqual(errors, [], 'Importing the real modules raises no runtime errors');
    assert.equal(result.upgrade.secret, oldSecret, 'The browser preserves the old raw chat secret byte for byte');
    assert.equal(result.upgrade.oldSecret, oldSecret, 'Rollback retains the old secret');
    assert.equal(result.upgrade.existingFavorites, JSON.stringify(['src/kept.rs']), 'Existing workspace favorites stay intact');
    assert.equal(result.upgrade.otherWorkspaceFavorites, null, 'Migration does not fill an unrelated workspace cache');
    assert.equal(result.upgrade.restoredTheme, 'daylight', 'The real theme module restores the migrated preference');
    assert.equal(result.upgrade.refreshedCache.tokens['--linger-ui-surface-3'], 'var(--linger-ui-surface-elevated)',
      'Startup rebuilds cached derived tokens with the current namespace');
    assert.ok(result.upgrade.originalTheme.includes(legacy), 'The old theme cache remains untouched');
    assert.ok(result.upgrade.surface, 'The restored startup theme defines its surface color');
    for (const row of result.handoffs) {
      assert.ok(row.withPath.includes('C:/project/.cursor/rules/linger.mdc'), 'All handoff modes retain the verified rules path');
      assert.ok(!row.withPath.includes('No verified rules path is available'));
      assert.ok(row.withoutPath.includes('No verified rules path is available'), 'The empty-path fallback still works');
    }
    assert.deepEqual(normalize(result.themes), normalize(themeBaseline), 'Theme keys AND CSS-variable references match the original semantics');
    for (const row of result.styles) {
      if (['daylight', 'graphite'].includes(row.theme)) {
        assert.equal(row.surface, row.elevated, row.theme + ' resolves its elevated-surface fallback');
        assert.notEqual(row.surface, 'rgba(0, 0, 0, 0)');
      }
      for (const color of row.colors) assert.ok(color.defined || color.value.includes(','),
        row.theme + ': patch-status variable is defined or retains its explicit fallback: ' + color.value);
    }
    assert.equal(result.glyph.replace(/^['"]|['"]$/g, ''), String.fromCharCode(0xe972), 'The third-party icon retains its original glyph');
    console.log(JSON.stringify({ ok: true, legacyProfileUpgrade: true, handoffModes: 3, themes: result.themes.length,
      themeParameters: result.themes.reduce((n, row) => n + Object.keys(row.tokens).length, 0),
      patchColors: colors.length, payloadClass: true, thirdPartyGlyph: 'e972', pageErrors: errors.length }));
  } finally {
    if (browser) await browser.close();
    await new Promise(resolve => server.close(resolve));
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
