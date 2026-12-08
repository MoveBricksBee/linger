'use strict';
const assert = require('node:assert/strict'), fs = require('node:fs'), path = require('node:path');
const { spawn } = require('node:child_process');
const runtime = require('./decision-test-runtime.cjs');
const source = fs.readFileSync(process.env.LINGER_MOBILE_APP_PATH || path.join(__dirname, '../src-tauri/src/mobile/web/app.js'), 'utf8');
const output = path.resolve(process.argv[2] || 'output/mobile-sync-diagnostics-20261115');
(async () => {
  const mock = spawn(process.execPath, [path.join(__dirname, 'mobile-ui-mock.cjs')], {
    env: { ...process.env, LINGER_MOBILE_MOCK_PORT: '0' }, windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'],
  });
  let browser;
  try {
    const origin = await new Promise((resolve, reject) => {
      let log = '';
      const timer = setTimeout(() => reject(Error('Mock startup: ' + log)), 10000);
      mock.once('error', error => { clearTimeout(timer); reject(error); });
      mock.once('exit', code => { clearTimeout(timer); reject(Error('Mock exited: ' + code)); });
      mock.stderr.on('data', chunk => { log += chunk; });
      mock.stdout.on('data', chunk => { log += chunk; const match = log.match(/http:\/\/127\.0\.0\.1:\d+/); if (match) { clearTimeout(timer); resolve(match[0]); } });
    });
    browser = await runtime.puppeteer().launch({ executablePath: runtime.browserPath(), headless: true,
      windowsHide: true, args: ['--no-first-run', '--disable-gpu'] });
    const page = await browser.newPage(), errors = [];
    page.on('pageerror', error => errors.push(error.message)); page.setDefaultTimeout(10000);
    await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
    await page.setRequestInterception(true);
    page.on('request', request => {
      const route = new URL(request.url()).pathname;
      if (route === '/' && process.env.LINGER_MOBILE_INDEX_PATH) return request.respond({ status: 200, contentType: 'text/html', body: fs.readFileSync(process.env.LINGER_MOBILE_INDEX_PATH) });
      if (route === '/app.css' && process.env.LINGER_MOBILE_CSS_PATH) return request.respond({ status: 200, contentType: 'text/css', body: fs.readFileSync(process.env.LINGER_MOBILE_CSS_PATH) });
      if (route === '/app.js') return request.respond({ status: 200, contentType: 'text/javascript', body: source.replace(
        'window.lingerStartMobile = async function (context) {', 'window.lingerStartMobile = async function (context) { globalThis.__diagnosticContext = context;')
        .replace("if (measurement && measurement.outcome === 'decoding')", "globalThis.__diagnosticCaughtError = String(e.stack || e); if (measurement && measurement.outcome === 'decoding')") });
      if (route === '/phone/') return request.respond({ status: 200, contentType: 'text/html', headers: { 'x-linger-phone-version': '1111222233334444' }, body: '<!doctype html><title>fixture</title>' });
      request.continue();
    });
    await page.evaluateOnNewDocument(() => {
      const nativeFetch = fetch.bind(window); window.__stateDelay = 0; window.__copied = '';
      window.fetch = async (input, options) => {
        const response = await nativeFetch(input, options);
        if (new URL(input, location.href).pathname === '/api/state' && __stateDelay) await new Promise(resolve => setTimeout(resolve, __stateDelay));
        return response;
      };
      Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: async text => { window.__copied = text; } } });
    });
    await page.goto(origin + '/#k=mock', { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('#sync-diagnostics-btn');
    await page.waitForSelector('.session-item');
    await page.waitForFunction(() => document.getElementById('flight-overlay').hidden
      && !document.getElementById('list-screen').hidden);
    await page.evaluate(() => {
      window.__originalPush=window.lingerPush;window.__pushCap='ready';window.__muteFailure=false;window.__pushFailure=false;window.__pushTests=0;
      window.lingerPush={capability:()=>__pushCap,keyChanged:()=>false,
        setMuted:async()=>__muteFailure?{ok:false,reason:'fixture: 桌面同步中断'}:{ok:true},
        enable:async()=>{if(__pushFailure)return{ok:false,reason:'fixture: 推送授权失败'};__pushCap='subscribed';return{ok:true};},
        disable:async()=>{__pushCap='ready';return{ok:true};},test:async()=>{__pushTests++;return{ok:true,delayMs:10000};}};
    });
    await page.click('#mobile-account-entry');
    await page.click('#alerts-btn');await page.waitForSelector('#alerts-sheet:not([hidden])').catch(async error=>{
      fs.mkdirSync(output,{recursive:true});await page.screenshot({path:path.join(output,'alerts-open-failure.png')});
      console.error(JSON.stringify({errors,state:await page.evaluate(()=>({button:document.querySelector('#alerts-btn')?.outerHTML,panel:document.querySelector('#alerts-sheet')?.outerHTML.slice(0,250),active:document.activeElement?.id,stopped:__diagnosticContext.stopped}))}));throw error;
    });
    await page.click('#alerts-dnd');await page.waitForFunction(()=>localStorage.getItem('linger.mobile.dnd.v1')==='1');
    await page.waitForFunction(()=>document.querySelector('.linger-feedback-signal'));
    assert.equal(await page.$('.linger-notice'),null,'Successful DND with negative wording stays quiet');
    await page.click('#alerts-enable');await page.waitForFunction(()=>document.querySelector('#alerts-btn').classList.contains('is-on')&&!document.querySelector('#alerts-test').disabled);
    assert.equal(await page.$('.linger-notice'),null,'Enabling push has no success popup');
    await page.click('#alerts-test');await page.waitForFunction(()=>__pushTests===1&&!document.querySelector('#alerts-test').disabled);
    assert.equal(await page.$('.linger-notice'),null,'Scheduling a test notification has no success popup');
    await page.click('#alerts-disable');await page.waitForFunction(()=>!document.querySelector('#alerts-btn').classList.contains('is-on')&&!document.querySelector('#alerts-enable').disabled);
    assert.equal(await page.$('.linger-notice'),null,'Disabling push has no success popup');
    await page.evaluate(()=>{__pushFailure=true;});await page.click('#alerts-enable');
    await page.waitForSelector('.linger-notice[data-state="open"]');assert.match(await page.$eval('.linger-notice-message',n=>n.textContent),/推送授权失败/);
    await page.click('.linger-notice-close');await page.waitForFunction(()=>!document.querySelector('.linger-notice'));
    await page.evaluate(()=>{__muteFailure=true;});await page.click('#alerts-dnd');
    await page.waitForSelector('.linger-notice[data-state="open"]');assert.match(await page.$eval('.linger-notice-message',n=>n.textContent),/桌面同步中断/);
    await page.click('.linger-notice-close');await page.waitForFunction(()=>!document.querySelector('.linger-notice'));
    await page.click('#account-menu-back');
    await page.keyboard.press('Escape');await page.waitForFunction(()=>!document.getElementById('mobile-account-panel').open);
    await page.evaluate(()=>{window.lingerPush=__originalPush;});
    assert.equal(await page.evaluate(() => __diagnosticContext.syncDiagnostics.report().samples.length), 0,
      'No telemetry is retained before the user opens diagnostics');
    await page.evaluate(() => { __stateDelay = 180; });
    assert.equal(await page.$('#list-tools #sync-diagnostics-btn'), null);
    await page.click('#mobile-account-entry');
    await page.waitForSelector('#mobile-account-panel[open]');
    await page.$eval('#mobile-account-panel', node => Promise.all(node.getAnimations({ subtree: true })
      .filter(animation => animation.effect.getTiming().iterations !== Infinity).map(animation => animation.finished.catch(() => {}))));
    assert.equal(await page.$eval('.account-menu-links button:last-child', node => node.id), 'sync-diagnostics-btn');
    await page.click('#sync-diagnostics-btn');
    await page.waitForSelector('#sync-diagnostics-dialog[open]').catch(async error => {
      console.error(JSON.stringify(await page.evaluate(() => ({ errors: [], stopped: __diagnosticContext.stopped,
        menu: document.getElementById('list-tools').outerHTML, dialog: document.getElementById('sync-diagnostics-dialog')?.outerHTML,
        active: document.activeElement?.outerHTML?.slice(0, 250) })))); console.error(errors); throw error;
    });
    assert.equal(await page.$eval('#mobile-account-panel', node => node.open), false);
    await page.waitForFunction(() => !document.querySelector('#sync-diagnostics-dialog [data-measure]').disabled
      && JSON.parse(document.querySelector('[data-report]').value).samples.length > 0);
    const report = await page.$eval('[data-report]', node => JSON.parse(node.value));
    assert.equal(report.diagnosticRevision, 'sync-diagnostics-20261115');
    assert.equal(report.loadedStateRevision, 'sync-diagnostics-20261115', 'Read the loaded script tag outside the account root');
    assert.equal(report.observedServerVersion, '1111222233334444');
    const sample = report.samples.at(-1);
    assert.equal(sample.status, 200); assert.equal(sample.outcome, 'applied', await page.evaluate(() => globalThis.__diagnosticCaughtError || 'State was not applied'));
    assert.ok(sample.requestAndTransferMs >= 170, 'Measure the real asynchronous state-request path');
    assert.ok(sample.parseMs >= 0 && sample.applyMs >= 0 && sample.totalMs >= sample.requestAndTransferMs);
    assert.ok(sample.payloadBytes > 0 && sample.replying >= 0 && sample.waiting >= 0);
    const raw = JSON.stringify(report);
    assert.ok(!/mock-workspace|mcp-|\?k=|requestId|sessionId|messages|"token"|"secret"/.test(raw), 'Report excludes identities, URLs with auth, bodies and credentials');
    await page.click('#sync-diagnostics-dialog [data-copy]');
    await page.waitForFunction(() => !!__copied);
    assert.equal(JSON.parse(await page.evaluate(() => __copied)).format, 'linger-sync-diagnostics-v1');
    await page.waitForSelector('#sync-diagnostics-dialog [data-copy][data-linger-feedback="success"]');
    assert.equal(await page.$eval('#sync-diagnostics-dialog [data-status]',node=>node.textContent),'','Diagnostic copy has no text acknowledgement');
    assert.equal(await page.$('.linger-notice'),null,'Diagnostic copy has no success popup');
    fs.mkdirSync(output, { recursive: true });
    for (const theme of ['light', 'dark']) {
      await page.evaluate(value => lingerMobileApplyTheme(value), theme);
      assert.equal(await page.evaluate(() => document.documentElement.dataset.theme), theme);
      for (const width of [320, 390, 430]) {
        await page.setViewport({ width, height: 844, isMobile: true, hasTouch: true });
        const layout = await page.$eval('#sync-diagnostics-dialog', node => {
          const r = node.getBoundingClientRect(); return { fits: r.left >= 0 && r.right <= innerWidth && r.bottom <= innerHeight,
            overflow: node.scrollWidth > node.clientWidth, actions: [...node.querySelectorAll('.group-delete-actions button')].map(n => n.getBoundingClientRect().height) };
        });
        assert.equal(layout.fits, true); assert.equal(layout.overflow, false); assert.ok(layout.actions.every(height => height >= 44));
      }
      await page.screenshot({ path: path.join(output, theme + '.png') });
    }
    await page.setViewport({ width: 320, height: 844, isMobile: true, hasTouch: true });
    await page.click('#sync-diagnostics-dialog summary');
    assert.equal(await page.$eval('#sync-diagnostics-dialog', node => node.scrollWidth <= node.clientWidth), true);
    await page.screenshot({ path: path.join(output, 'expanded-320.png') });
    await page.evaluate(()=>{Object.defineProperty(navigator,'clipboard',{configurable:true,value:{writeText:async()=>{throw Error('fixture denied');}}});document.execCommand=()=>false;});
    await page.click('#sync-diagnostics-dialog [data-copy]');await page.waitForSelector('.linger-notice[data-state="open"]');
    assert.match(await page.$eval('.linger-notice-message',node=>node.textContent),/复制失败/,'Diagnostic copy failure still opens a popup');
    await page.click('.linger-notice-close');await page.waitForFunction(()=>!document.querySelector('.linger-notice'));
    await page.keyboard.press('Escape');
    assert.equal(await page.$eval('#sync-diagnostics-dialog', node => node.open), false);
    await page.waitForFunction(() => document.activeElement.id === 'mobile-account-entry').catch(async error => {
      console.error(JSON.stringify(await page.evaluate(() => ({ active: document.activeElement?.outerHTML?.slice(0, 250),
        trigger: document.getElementById('mobile-account-entry').outerHTML, stopped: __diagnosticContext.stopped,
        listHidden: document.getElementById('list-screen').hidden })))); console.error(errors); throw error;
    });
    await page.evaluate(() => {
      Object.defineProperty(document, 'hidden', { configurable: true, value: true }); document.dispatchEvent(new Event('visibilitychange'));
      Object.defineProperty(document, 'hidden', { configurable: true, value: false }); document.dispatchEvent(new Event('visibilitychange'));
    });
    await page.waitForFunction(() => __diagnosticContext.syncDiagnostics.report().events.some(row => row.type === 'visible'));
    const bounded = await page.evaluate(() => {
      const diag = __diagnosticContext.syncDiagnostics;
      for (let i = 0; i < 40; i++) {
        const ticket = diag.begin(true); ticket.outcome = 'applied'; ticket.status = 200;
        diag.decoded(ticket, { secret: 'DO-NOT-RETAIN-THIS', messages: ['private body'], waitSnapshot: { sessionRuntimeStatuses: {} } });
        diag.end(ticket); diag.event('sse-state');
      }
      return diag.report();
    });
    assert.equal(bounded.samples.length, 20); assert.equal(bounded.events.length, 30);
    assert.ok(!JSON.stringify(bounded).includes('DO-NOT-RETAIN-THIS'));
    assert.equal(await page.evaluate(() => {
      const original = Date.now; Date.now = () => original() + 11 * 60000;
      try { return __diagnosticContext.syncDiagnostics.begin(false) === null && !__diagnosticContext.syncDiagnostics.report().recording; }
      finally { Date.now = original; }
    }), true, 'Ten-minute recording limit is enforced even while timers were frozen');
    await page.evaluate(() => __diagnosticContext.stop());
    assert.equal(await page.$('#sync-diagnostics-btn'), null);
    assert.equal(await page.$('#sync-diagnostics-dialog'), null);
    assert.equal(await page.evaluate(() => __diagnosticContext.syncDiagnostics.report().stopped), true);
    assert.deepEqual(errors, []);
    const result = { ok: true, measuredRequestMs: sample.requestAndTransferMs, optIn: true, bounded: true,
      clipboard: true, lifecycleEvents: true, scopedDisposal: true, responsiveThemes: 6, physicalPhoneTest: false };
    fs.writeFileSync(path.join(output, 'result.json'), JSON.stringify(result, null, 2)); console.log(JSON.stringify(result));
  } finally {
    try { if (browser) await browser.close(); }
    finally { if (mock.exitCode === null) { const exited = new Promise(resolve => mock.once('exit', resolve)); mock.kill(); await exited; } }
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
