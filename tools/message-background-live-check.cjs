// Opt-in native-window repair/verification. Never changes saved settings,
// messages, viewport or selected conversation. Select the backend by bridgePort.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path');
const crypto = require('node:crypto');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
(async () => {
  const port = Number(process.argv[2] || 9336), bridgePort = Number(process.argv[3]);
  assert.ok(bridgePort > 0, 'Pass the intended get_state.bridgePort');
  const browser = await puppeteer.connect({ browserURL: 'http://127.0.0.1:' + port, defaultViewport: null });
  try {
    let page;
    for (const candidate of await browser.pages()) {
      if (!/^http:\/\/tauri\.localhost\//.test(candidate.url())) continue;
      const bridge = await candidate.evaluate(async () => (await __TAURI_INTERNALS__.invoke('get_state')).bridgePort).catch(() => null);
      if (bridge === bridgePort && await candidate.$('.linger-ui-app-shell')) { page = candidate; break; }
    }
    assert.ok(page, 'Matching native backend exists');
    const before = await page.evaluate(() => [innerWidth, innerHeight, devicePixelRatio]);
    const assets = ['messageBackground-B6UfMGQX.js', 'AppShell-BD2qs8dX.js', 'SettingsModal-BoaCs-wE.js', 'linger-window-background.css', 'linger-window-surfaces.js', 'linger-conversation-layout.css'];
    const sourceRoot = process.env.LINGER_FRONTEND_ROOT || path.join(__dirname, '../frontend');
    const sources = new Map(assets.map(name => ['/assets/' + name, fs.readFileSync(path.join(sourceRoot, 'assets', name), 'utf8')]));
    if (process.argv.includes('--reload')) {
      // Load the workspace fix into this running WebView. The executable on disk
      // stays unchanged; the next application restart needs the rebuilt binary.
      await page.setRequestInterception(true);
      const intercept = request => {
        const pathname = new URL(request.url()).pathname, body = sources.get(pathname);
        return body ? request.respond({ status: 200, contentType: pathname.endsWith('.css') ? 'text/css' : 'text/javascript', body }) : request.continue();
      };
      page.on('request', intercept);
      try {
        await page.reload({ waitUntil: 'domcontentloaded' });
        await page.waitForSelector('.linger-ui-app-shell');
        await page.addStyleTag({ content: sources.get('/assets/linger-window-background.css') });
        await page.addStyleTag({ content: sources.get('/assets/linger-conversation-layout.css') });
      } finally {
        page.off('request', intercept);
        await page.setRequestInterception(false);
      }
    }
    if (process.argv.includes('--css')) {
      await page.addStyleTag({ content: sources.get('/assets/linger-window-background.css') });
      await page.addStyleTag({ content: sources.get('/assets/linger-conversation-layout.css') });
    }
    const result = await page.evaluate(async () => {
      const settings = (await __TAURI_INTERNALS__.invoke('get_state')).settings;
      const node = document.querySelector('.linger-ui-app-shell');
      if (!node || settings.messageBackgroundPreset !== 'custom') throw Error('Select a saved custom background first: ' + JSON.stringify({ node: !!node, preset: settings.messageBackgroundPreset }));
      const image = new Image(); image.src = settings.messageBackgroundCustom; await image.decode();
      const style = getComputedStyle(node);
      const main = document.querySelector('.linger-ui-main').getBoundingClientRect();
      const headerNode = document.querySelector('.linger-ui-main__header'), header = headerNode.getBoundingClientRect();
      const body = document.querySelector('.linger-ui-main__body-wrapper').getBoundingClientRect();
      const history = document.querySelector('.linger-chat-history');
      return { imageLength: settings.messageBackgroundCustom.length,
        history: history ? {
          state:history.dataset.state,
          standingScrollHint:history.textContent.includes('向上滚动'),
          combinedEntries:history.querySelectorAll('.linger-chat-history__actions').length,
          label:history.querySelector('.linger-chat-history__label')?.textContent,
          count:history.querySelector('.linger-chat-history__count')?.textContent,
          statusPosition:getComputedStyle(history.querySelector('.linger-chat-history__status')).position,
          allInDisclosure:!!history.querySelector('.linger-chat-history__options .linger-chat-history__all'),
          actionBackground:history.querySelector('.linger-chat-history__more') ? getComputedStyle(history.querySelector('.linger-chat-history__more')).backgroundColor : null
        } : null,
        frame: { topGap: header.top-main.top, leftGap: header.left-main.left, rightGap:main.right-header.right,
          bodyGap:body.top-header.bottom, radius:getComputedStyle(headerNode).borderRadius },
        matchesSavedImage: style.backgroundImage.includes(settings.messageBackgroundCustom),
        opacity: settings.messageBackgroundOpacity, gradient: style.backgroundImage.split('url(')[0],
        dimensions: [image.naturalWidth, image.naturalHeight], size: style.backgroundSize,
        fullWindow: node.clientWidth === innerWidth && node.clientHeight === innerHeight,
        glass: ['.linger-ui-titlebar', '.linger-ui-sidebar', '.linger-ui-main__header', '.linger-ui-composer']
          .map(selector => ({ selector, color: getComputedStyle(document.querySelector(selector)).backgroundColor })),
        portalMode: document.documentElement.hasAttribute('data-linger-window-background'),
        contentLayers: [...document.querySelectorAll('.linger-ui-msgs .linger-ui-bubble-wrap, .linger-ui-composer__input-wrap, .linger-ui-code-block')]
          .slice(0, 12).map(el => ({ cls: el.className, color: getComputedStyle(el).backgroundColor })),
        viewport: [innerWidth, innerHeight, devicePixelRatio] };
    });
    result.reloadedWithWorkspaceFix = process.argv.includes('--reload');
    if (process.argv.includes('--embedded')) {
      assert.ok(!process.argv.includes('--reload') && !process.argv.includes('--css'), 'Embedded verification must not override live assets');
      result.embeddedSources = [];
      for (const name of ['AppShell-BD2qs8dX.js', 'linger-conversation-layout.css', 'linger-window-background.css', 'linger-window-surfaces.js']) {
        const pathname = '/assets/' + name;
        const actual = await page.evaluate(async pathname => {
          const response = await fetch(pathname, {cache:'no-store'});
          if (!response.ok) throw Error('Embedded asset unavailable: ' + pathname);
          return response.text();
        }, pathname);
        const hash = text => crypto.createHash('sha256').update(text).digest('hex');
        assert.equal(hash(actual), hash(sources.get(pathname)), 'Embedded workspace asset matches: ' + name);
        result.embeddedSources.push({name,sha256:hash(actual)});
      }
    }
    assert.deepEqual(result.viewport, before, 'Native viewport stays unchanged');
    assert.equal(result.matchesSavedImage, true, 'The rendered image is the actual saved upload');
    assert.equal(result.fullWindow, true, 'The background spans the complete native window');
    assert.equal(result.portalMode, true, 'The shared component and portal surface mode is active');
    if (process.argv.includes('--frame')) {
      for (const gap of ['topGap','leftGap','rightGap','bodyGap']) assert.ok(Math.abs(result.frame[gap]) < 1, gap + ' is closed');
      assert.equal(result.frame.radius, '0px', 'The header joins the surrounding surfaces');
    }
    if (process.argv.includes('--history')) {
      assert.ok(result.history, 'The intended conversation has a history boundary');
      assert.equal(result.history.standingScrollHint, false, 'No standing scroll instruction remains');
      if (result.history.state !== 'start') {
        assert.equal(result.history.combinedEntries, 1);
        assert.equal(result.history.statusPosition, 'absolute', 'Status stays available without a separate visual block');
        assert.equal(result.history.allInDisclosure, true);
        assert.equal(result.history.actionBackground, 'rgba(0, 0, 0, 0)', 'Actions share a single reading surface');
      }
    }
    const out = path.resolve(__dirname, '../.linger-recon/message-background');
    fs.mkdirSync(out, { recursive: true });
    fs.writeFileSync(path.join(out, 'native-report.json'), JSON.stringify(result, null, 2));
    if (process.argv.includes('--screenshot')) await page.screenshot({ path: path.join(out, 'current-window.png') });
    console.log(JSON.stringify(result));
  } finally { browser.disconnect(); }
})().catch(e => { console.error(e.message); process.exitCode = 1; });
