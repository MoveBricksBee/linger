// Isolated browser regression using the shipped desktop script and full mobile app.
// No signed-in client, model requests, or native WebView viewport changes.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const cp = require('node:child_process'), spawn = cp.spawn;
cp.spawn = (command, args, options) => spawn(command, args, { ...options, windowsHide: true });
require('node:module').syncBuiltinESMExports();
const root = path.join(__dirname, '..');
const read = file => fs.readFileSync(path.join(root, file), 'utf8');
const puppeteer = require(process.env.LINGER_PUPPETEER_MODULE ||
  path.join(process.env.TEMP || require('node:os').tmpdir(), 'linger-mobile-probe/node_modules/puppeteer-core'));

// Reuse the established HTTP/SSE fixture, replacing only its quota snapshot.
let fixture = read('tools/chatgpt-mobile-smoke.cjs');
fixture = fixture.slice(0, fixture.indexOf('(async () =>'))
  .replace('accountQuota: { percent: 99, email: \'wrong-cursor-account\', chatgpt: quota }', 'accountQuota: quota');
const { server, publish, requests } = new Function('require', '__dirname', fixture + `
  return {server, requests, publish(value) {
    quota = value;
    for (const entry of streams.values())
      entry.res.write('event: state\\ndata: ' + JSON.stringify(frame(entry.view)) + '\\n\\n');
  }};
`)(require, __dirname);
const mobileHandler = server.listeners('request')[0];
server.removeAllListeners('request');
server.on('request', (req, res) => {
  if (req.url === '/app.js' && process.env.LINGER_MOBILE_QUOTA_SOURCE) {
    res.setHeader('content-type', 'text/javascript');
    res.end(fs.readFileSync(process.env.LINGER_MOBILE_QUOTA_SOURCE));
  } else if (req.url === '/desktop-quota-fixture') {
    res.setHeader('content-type', 'text/html');
    res.end('<!doctype html><meta charset="utf-8"><div class="linger-client-quota"></div>');
  } else mobileHandler(req, res);
});

const reset = 1794815880;
const model = (label, usedPercent, resetsAt = reset) => ({ id: label, label, usedPercent, resetsAt });
const variants = (name, used) => ['Low', 'Medium', 'High'].map(effort => model(name + ' (' + effort + ')', used));
const models = [...variants('Gemini 4 Argon', 100), ...variants('Gemini 3.8 Flash', 0),
  ...variants('Claude Opus 5.5', 50.1), ...variants('Claude Sonnet 5.5', 50.1), model('GPT-OSS 120B (Medium)', 50.1)];
const snapshot = rows => ({antigravity: {models: rows, model: rows[2]?.id || rows[0]?.id || '', plan: 'Google AI Pro', updatedAt: Date.now()}});

async function nativeUsageFixture() {
  const resetTime = { seconds: BigInt(Math.floor(Date.now() / 1000) + 6 * 86400 + 19 * 3600 + 20 * 60) };
  const bucket = (bucketId, window, fraction, detail) => ({bucketId, window, ...detail,
    remaining:{case:'remainingFraction',value:fraction}});
  const summary = {groups:[
    {displayName:'Gemini Models',buckets:[bucket('gemini-weekly','weekly',0,{resetTime})]},
    {displayName:'Claude and GPT models',buckets:[bucket('3p-weekly','weekly',1),bucket('3p-5h','5h',1),
      bucket('disabled','weekly',0,{disabled:true})]},
  ]};
  const props = {selectedModel:{modelId:'gemini-test',value:1,label:'Gemini test'},
    modelOptions:[{value:1,label:'Gemini test',quotaInfo:{remainingFraction:0.8}}],setSelectedModel(){}};
  const context = {memoizedValue:{core:{cloudCodeService:{async retrieveUserQuotaSummary(){return {response:summary}}}}}};
  const trigger = {__reactFiberFixture:{memoizedProps:props,dependencies:{firstContext:context}}};
  const document = {querySelector:()=>trigger,querySelectorAll:()=>[]};
  const ui = vm.runInNewContext(read('src-tauri/src/platforms/antigravity_desktop_ui.js'),{document,location:{pathname:'/'}});
  const quota = JSON.parse(JSON.stringify(await ui.quota()));
  assert.equal(quota.usedPercent,100,'the shared Gemini pool governs the top-bar ring');
  assert.deepEqual(quota.usageGroups.map(group=>group.buckets.map(bucket=>bucket.usedPercent)),[[100],[0,0]]);
  props.selectedModel.modelId='claude-test';
  summary.groups[1].buckets[1].remaining.value=0.25;
  assert.equal((await ui.quota()).usedPercent,75,'Claude/GPT ring uses the tightest available native window');
  return {antigravity:quota};
}

(async () => {
  let browser;
  const errors = [];
  try {
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    browser = await puppeteer.launch({executablePath: process.env.LINGER_BROWSER_EXECUTABLE ||
      'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless: true,
      args: ['--no-first-run', '--disable-gpu']});
    const origin = 'http://127.0.0.1:' + server.address().port;
    const desktop = await browser.newPage();
    desktop.setDefaultTimeout(7000);
    desktop.on('pageerror', e => errors.push(e.message));
    await desktop.setViewport({width: 1440, height: 960});
    await desktop.goto(origin + '/desktop-quota-fixture');
    await desktop.addStyleTag({content: read('frontend/assets/linger-quota.css')});
    await desktop.evaluate(q => {
      localStorage.setItem('linger:client-engine', 'antigravity');
      window.__TAURI_INTERNALS__ = {invoke: async () => q};
    }, snapshot(models));
    await desktop.addScriptTag({content: read('frontend/assets/linger-quota.js')});
    await desktop.waitForSelector('.linger-quota__row');

    publish(snapshot(models));
    const mobile = await browser.newPage();
    mobile.on('pageerror', e => errors.push(e.message));
    mobile.setDefaultTimeout(7000);
    await mobile.setViewport({width: 390, height: 844, isMobile: true});
    await mobile.evaluateOnNewDocument(() => {
      const scope = JSON.stringify([location.origin, 'fixture', 'mobile-smoke']);
      localStorage.setItem('linger.mobile.clientEngine.v1', 'antigravity');
      localStorage.setItem('linger.partition.' + scope + '.linger.mobile.clientEngine.v1', 'antigravity');
    });
    await mobile.goto(origin + '/#k=fixture', {waitUntil: 'domcontentloaded'});
    await mobile.waitForSelector('#quota-bar .quota-icon');
    await mobile.evaluate(() => document.fonts.ready);
    await mobile.$eval('#quota-bar .quota-icon', el => el.click());
    await mobile.waitForSelector('#quota-bar .quota-pop');
    const desktopRows = '.linger-quota__row', mobileRows = '#quota-bar .quota-row';
    const checkRows = async (count, pattern) => {
      for (const [page, selector] of [[desktop, desktopRows], [mobile, mobileRows]]) {
        await page.bringToFront();
        await page.waitForFunction((selector, count) => document.querySelectorAll(selector).length === count,
          {polling: 100, timeout: 7000}, selector, count);
        const text = await page.$$eval(selector, rows => rows.map(row => row.textContent).join('\n'));
        assert.match(text, pattern);
      }
    };
    await checkRows(10, /Claude Opus 5\.5/);
    console.log('PASS: both rendered model lists contain 5 models.');
    for (const [page, selector] of [[desktop, desktopRows], [mobile, mobileRows]]) {
      await page.bringToFront();
      assert.doesNotMatch(await page.$$eval(selector, rows => rows.map(row => row.textContent).join('\n')), /\((Low|Medium|High)\)/);
    }
    assert.equal(await desktop.$eval('.linger-quota__summary', el => el.textContent), '剩余 0%');
    assert.equal(await mobile.$eval('#quota-bar .quota-summary-value', el => el.textContent), '0%');
    await desktop.bringToFront();
    await desktop.focus('.linger-quota__btn');
    const output = path.join(root, '.linger-recon/antigravity-quota-20261110');
    fs.mkdirSync(output, {recursive: true});
    for (const [page, selector, name] of [[desktop, '.linger-quota__pop', 'desktop'], [mobile, '#quota-bar .quota-pop', 'mobile']]) {
      await page.bringToFront();
      await page.screenshot({path: path.join(output, name + '.png')});
      const bounds = await page.$eval(selector, el => {
        const r = el.getBoundingClientRect();
        return {width: r.width, left: r.left, top: r.top, right: r.right, bottom: r.bottom,
          viewportWidth: innerWidth, viewportHeight: innerHeight};
      });
      assert.ok(bounds.width > 0 && bounds.left >= 0 && bounds.top >= 0 &&
        bounds.right <= bounds.viewportWidth && bounds.bottom <= bounds.viewportHeight,
        name + ' popup fits viewport: ' + JSON.stringify(bounds));
    }

    const update = async rows => {
      const q = snapshot(rows);
      publish(q);
      await desktop.evaluate(q => window.__lingerUpdateQuota(q), q);
    };
    // Different remaining amounts or reset times must never be hidden by grouping.
    const different = variants('Gemini 4 Argon', 0);
    different[2].usedPercent = 80;
    await update(different);
    await checkRows(6, /Gemini 4 Argon \(High\)/);
    assert.equal(await desktop.$eval('.linger-quota__summary', el => el.textContent), '剩余 20%');
    await mobile.waitForFunction(() => document.querySelector('#quota-bar .quota-summary-value')?.textContent === '20%');
    different[2].usedPercent = 0;
    different[2].resetsAt++;
    await update(different);
    await checkRows(6, /Gemini 4 Argon \(High\)/);
    await update(variants('Gemini 4 Argon', null));
    await checkRows(6, /Gemini 4 Argon \(Low\)/);
    await update([]);
    await checkRows(1, /暂无可读取数据/);
    const grouped = await nativeUsageFixture();
    publish(grouped);
    await desktop.evaluate(q => window.__lingerUpdateQuota(q), grouped);
    await checkRows(3, /5 小时额度.*100%/);
    for (const [page, selector] of [[desktop, '.linger-quota__usage-group'], [mobile, '#quota-bar .quota-usage-group']]) {
      const groups = await page.$$eval(selector, nodes => nodes.map(node => ({text:node.textContent,rows:node.querySelectorAll('.linger-quota__row,.quota-row').length})));
      assert.deepEqual(groups.map(group=>group.rows),[1,2]);
      assert.match(groups[0].text,/Gemini Models.*剩余 0%.*6 天 19 小时后重置/);
      assert.match(groups[1].text,/Claude and GPT models.*周额度.*剩余 100%.*5 小时额度.*剩余 100%/);
    }
    assert.equal(await desktop.$eval('.linger-quota__summary', el => el.textContent), '剩余 0%');
    await mobile.waitForFunction(() => document.querySelector('#quota-bar .quota-summary-value')?.textContent === '0%');
    console.log('PASS: authoritative account buckets render once per native group, with independent windows and reset countdown.');
    const isolated = await desktop.evaluate(() => ({
      cursor: window.__lingerQuotaView('cursor', {percent: 42}).percent,
      chatgpt: window.__lingerQuotaView('chatgpt', {chatgpt: {primary: {usedPercent: 17}}}).percent,
      kiro: window.__lingerQuotaView('kiro', {kiro: {usedPercent: 25}}).percent,
    }));
    assert.deepEqual(isolated, {cursor: 42, chatgpt: 17, kiro: 25});
    assert.equal(requests.some(row => /reply|\/create$/.test(row.route)), false, 'no model calls');
    assert.deepEqual(errors, []);
    console.log('PASS: desktop/mobile 13 variants become 5 models; distinct models stay separate; divergent/missing quotas preserved; selected strength ring and other clients unchanged; popup bounds; zero prompts.');
    console.log('Screenshots: ' + output);
  } finally {
    if (browser) await browser.close();
    server.closeAllConnections();
    await new Promise(resolve => server.close(resolve));
  }
})().catch(error => {console.error(error); process.exitCode = 1;});
