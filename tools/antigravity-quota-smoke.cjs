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

function checkSendQuota() {
  let warning;
  const window = { lingerInteractions: { notify(message, tone, options) { warning = message; assert.equal(tone, 'warning'); assert.equal(options.title, '模型额度不足'); } }, confirm() { assert.fail('no paid-overage confirmation'); }, alert() { assert.fail('use in-app feedback'); } };
  vm.runInNewContext(read('frontend/assets/linger-antigravity-send.js'), {window});
  const send = window.lingerConfirmAntigravitySend;
  const now = Date.now();
  const weekly = {id:'gemini-weekly', usedPercent:100, resetsAt:Math.floor(now/1000)+3600};
  const short = {id:'3p-5h', usedPercent:0};
  const rows = [
    {id:'1', modelId:'gemini-test', label:'Gemini test', usedPercent:15},
    {id:'2', modelId:'claude-test', label:'Claude test', usedPercent:0},
    {id:'3', modelId:'gpt-test', label:'GPT test', usedPercent:null},
  ];
  const data = {port:9001, updatedAt:now, usedPercent:100, model:'1', models:rows,
    usageGroups:[{buckets:[weekly,{id:'gemini-5h',usedPercent:10}]},{buckets:[short]}]};
  assert.equal(send(data, null, '1'), false, 'weekly exhaustion still matters with 5h left');
  assert.match(warning, /Gemini test.*基础额度已用完.*重置.*本次未发送/);
  assert.doesNotMatch(warning, /继续发送|额外的 AI 积分/);
  assert.equal(send(data, null, '2'), true, 'another pool stays usable');
  assert.equal(send(data, null, '3'), true, 'unknown per-model quota is not zero');
  assert.equal(send(data, {port:9002}, '1'), true, 'never use a different instance');
  assert.equal(send({...data, ok:false}, null, '1'), true);
  assert.equal(send({...data, updatedAt:now-180000}, null, '1'), true);
  assert.equal(send({...data, updatedAt:null}, null, '1'), true, 'unknown timestamp does not block');
  assert.equal(send(data, {model:'1', modelLabel:'Gemini test'}, 'unknown'), true, 'do not infer another model from picker selection');
  assert.equal(send(data, null, ''), true, 'do not infer an unselected model from the top bar');
  weekly.resetsAt -= 7200;
  assert.equal(send(data, null, '1'), true, 'old exhaustion expires at reset');
  short.usedPercent = 100;
  assert.equal(send(data, null, '2'), false);
  assert.equal(send(data, null, '3'), false, 'Claude and GPT share the 5h window');
  short.usedPercent = 0;
  const catalog = {updatedAt:now, nativeModels:[{...rows[0], usedPercent:100}]};
  assert.equal(send({...data, updatedAt:now-1}, catalog, '1'), false, 'fresh native variant');
  assert.equal(send({...data, updatedAt:now+1}, catalog, '1'), true, 'a refreshed quota clears the warning');
  console.log('PASS: send warnings follow the selected model, shared windows, instance and resets.');
}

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
  // Current localized Antigravity has only the stable test ID plus a Chinese
  // aria-label. The old English-only query cannot find it.
  let selector = 'button[data-testid="model-selector-trigger"]';
  const document = {querySelector:key=>key===selector?trigger:null,querySelectorAll:()=>[]};
  const ui = vm.runInNewContext(read('src-tauri/src/platforms/antigravity_desktop_ui.js'),{document,location:{pathname:'/'}});
  const quota = JSON.parse(JSON.stringify(await ui.quota()));
  for (const legacy of ['button[aria-label^="Select model"]','button[aria-label^="选择模型"]','button[aria-label^="選擇模型"]']) {
    selector = legacy;
    assert.equal((await ui.quota()).usedPercent, quota.usedPercent, 'localized and legacy picker: ' + legacy);
  }
  selector = 'button[data-testid="model-selector-trigger"]';
  assert.equal(quota.usedPercent,100,'the shared Gemini pool governs the top-bar ring');
  assert.deepEqual(quota.usageGroups.map(group=>group.buckets.map(bucket=>bucket.usedPercent)),[[100],[0,0]]);
  props.selectedModel.modelId='claude-test';
  summary.groups[1].buckets[0].remaining.value=0.1;
  summary.groups[1].buckets[1].remaining.value=0.75;
  assert.equal((await ui.quota()).usedPercent,100,'Gemini pool still governs the top-bar ring when a Claude/GPT model is selected');
  summary.groups[0].buckets[0].remaining.value=0.728;
  summary.groups[0].buckets[1]=bucket('gemini-5h','5h',0.956);
  summary.groups[1].buckets[0].remaining.value=0.5;
  summary.groups[1].buckets[1].remaining.value=1;
  const geminiNearest = (await ui.quota()).usedPercent;
  assert.ok(Math.abs(geminiNearest - 4.4) < 1e-9,'Gemini 5h window wins over both Gemini weekly and Claude/GPT 5h 100%');
  summary.groups[0].buckets[0].remaining.value=null;
  summary.groups[0].buckets[1].remaining.value=null;
  summary.groups[1].buckets[0].remaining.value=0.1;
  summary.groups[1].buckets[1].remaining.value=0.75;
  assert.equal((await ui.quota()).usedPercent,25,'falls back to Claude/GPT nearer 5h window when Gemini has no reading');
  summary.groups[1].buckets[0].remaining.value=1;
  summary.groups[1].buckets[1].remaining.value=0.25;
  assert.equal((await ui.quota()).usedPercent,75,'Claude/GPT fallback tracks the 5h window when 5h is tighter');
  summary.groups[1].buckets[0].remaining.value=0.4;
  summary.groups[1].buckets[1].remaining.value=null;
  assert.equal((await ui.quota()).usedPercent,60,'Claude/GPT fallback uses weekly when 5h has no reading');
  props.selectedModel.modelId='gemini-test';
  assert.equal((await ui.quota()).usedPercent,60,'falls back to remaining pool when Gemini model has no bucket reading');
  summary.groups[0].buckets[0].remaining.value=0;
  summary.groups[0].buckets[1].remaining.value=0.75;
  assert.equal((await ui.quota()).usedPercent,25,'Gemini ring also prioritizes a nearer 5h bucket when present');
  summary.groups[0].buckets.pop();
  props.userStatus = {userInfo:{email:'quota-fixture@example.invalid'}, isAuthenticated:true};
  const identity = ui.accountIdentity().key;
  let calls = 0;
  context.memoizedValue.core.cloudCodeService = {async retrieveUserQuotaSummary(){calls++; return {response:summary};}};
  const groupedDisplay = await ui.quota({identity, displayOnly:true});
  assert.equal(calls,1,'display-only reads vendor-grouped shared buckets when Cloud Usage is available');
  assert.equal(groupedDisplay.quotaNote,undefined);
  assert.deepEqual(groupedDisplay.usageGroups.map(group=>group.label),['Gemini Models','Claude and GPT models']);
  assert.equal(groupedDisplay.usedPercent,100);
  const topBarDisplay = await ui.quota({displayOnly:true});
  assert.equal(calls,2);
  assert.equal(topBarDisplay.quotaNote,undefined);
  assert.deepEqual(topBarDisplay.usageGroups.map(group=>group.label),['Gemini Models','Claude and GPT models']);
  context.memoizedValue.core.cloudCodeService = {async retrieveUserQuotaSummary(){throw Error('transient cloud error');}};
  const modelOnly = await ui.quota({identity, displayOnly:true});
  assert.equal(modelOnly.quotaNote, '共享额度未返回，仅显示原生模型余量');
  assert.equal(modelOnly.usageGroups,undefined);
  assert.ok(Math.abs(modelOnly.usedPercent - 20) < 1e-9);
  context.memoizedValue.core.cloudCodeService = undefined;
  const fallback = await ui.quota({identity, displayOnly:true});
  assert.equal(fallback.quotaNote, '共享额度未返回，仅显示原生模型余量');
  assert.ok(Math.abs(fallback.usedPercent - 20) < 1e-9);
  assert.equal(fallback.usageGroups, undefined);
  await assert.rejects(ui.quota({identity, displayOnly:false}), /Usage/);
  await assert.rejects(ui.quota({identity:'another', displayOnly:true}), /身份已变化/);
  props.modelOptions[0].quotaInfo.remainingFraction = null;
  await assert.rejects(ui.quota({identity, displayOnly:true}), /Usage/);
  return {antigravity:quota};
}

(async () => {
  let browser;
  const errors = [];
  try {
    checkSendQuota();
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
    await desktop.addStyleTag({content: read('frontend/assets/linger-chatgpt-reset.css')});
    await desktop.addScriptTag({content: read('frontend/assets/linger-chatgpt-reset.js')});
    await desktop.evaluate(q => {
      localStorage.setItem('linger:client-engine', 'antigravity');
      window.__TAURI_INTERNALS__ = {invoke: async () => q};
    }, snapshot(models));
    await desktop.addScriptTag({content: read('frontend/assets/linger-quota.js')});
    await desktop.waitForSelector('.linger-chatgpt-usage-popover .linger-usage-window');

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
    await mobile.waitForSelector('#quota-bar .quota-pop.linger-chatgpt-usage-popover');
    const desktopWindows = '.linger-chatgpt-usage-popover .linger-usage-window';
    const mobileWindows = '#quota-bar .linger-chatgpt-usage-popover .linger-usage-window';
    const checkWindows = async (count, pattern) => {
      for (const [page, selector] of [[desktop, desktopWindows], [mobile, mobileWindows]]) {
        await page.bringToFront();
        await page.waitForFunction((selector, count) => document.querySelectorAll(selector).length === count,
          {polling: 100, timeout: 7000}, selector, count);
        const text = await page.$$eval(selector, rows => rows.map(row => row.textContent).join('\n'));
        assert.match(text, pattern);
      }
    };
    await checkWindows(5, /Claude Opus 5\.5/);
    console.log('PASS: both rendered model lists contain 5 models.');
    for (const [page, selector] of [[desktop, desktopWindows], [mobile, mobileWindows]]) {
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
    await checkWindows(3, /Gemini 4 Argon \(High\)/);
    assert.equal(await desktop.$eval('.linger-quota__summary', el => el.textContent), '剩余 20%');
    await mobile.waitForFunction(() => document.querySelector('#quota-bar .quota-summary-value')?.textContent === '20%');
    different[2].usedPercent = 0;
    different[2].resetsAt++;
    await update(different);
    await checkWindows(3, /Gemini 4 Argon \(High\)/);
    await update(variants('Gemini 4 Argon', null));
    await checkWindows(3, /Gemini 4 Argon \(Low\)/);
    await update([]);
    for (const [page, selector] of [[desktop, '.linger-chatgpt-usage-popover .linger-usage-message'], [mobile, '#quota-bar .linger-chatgpt-usage-popover .linger-usage-message']]) {
      await page.bringToFront();
      await page.waitForFunction(selector => document.querySelector(selector)?.textContent.includes('暂无可读取数据'), {polling: 100, timeout: 7000}, selector);
    }
    const grouped = await nativeUsageFixture();
    publish(grouped);
    await desktop.evaluate(q => window.__lingerUpdateQuota(q), grouped);
    await checkWindows(3, /5 小时额度.*100%/);
    for (const [page, selector, name] of [[desktop, '.linger-usage-group', 'desktop-grouped'], [mobile, '#quota-bar .linger-usage-group', 'mobile-grouped']]) {
      await page.bringToFront();
      const groups = await page.$$eval(selector, nodes => nodes.map(node => ({
        text: node.textContent,
        rows: node.querySelectorAll('.linger-usage-window').length,
        meters: node.querySelectorAll('.linger-usage-meter[role="meter"]').length,
      })));
      assert.deepEqual(groups.map(group=>group.rows),[1,2]);
      assert.deepEqual(groups.map(group=>group.meters),[1,2]);
      assert.match(groups[0].text,/Gemini Models.*周额度.*剩余0%.*重置于/);
      assert.match(groups[1].text,/Claude and GPT models.*周额度.*剩余100%.*5 小时额度.*剩余100%/);
      await page.screenshot({path: path.join(output, name + '.png')});
    }
    assert.equal(await desktop.$eval('.linger-quota__summary', el => el.textContent), '剩余 0%');
    await mobile.waitForFunction(() => document.querySelector('#quota-bar .quota-summary-value')?.textContent === '0%');
    // Even if an older backend reports Claude/GPT 5h (0% used / 100% remaining), both UIs prioritize Gemini's nearest window.
    const staleMixed = {antigravity: {
      usedPercent: 0,
      updatedAt: Date.now(),
      usageGroups: [
        {label: 'Gemini Models', buckets: [
          {id: 'gemini-weekly', label: '周额度', usedPercent: 27.2, windowDurationMins: 10080, resetsAt: Math.floor(Date.now() / 1000) + 6 * 86400 + 12 * 3600},
          {id: 'gemini-5h', label: '5 小时额度', usedPercent: 4.4, windowDurationMins: 300, resetsAt: Math.floor(Date.now() / 1000) + 4 * 3600 + 56 * 60},
        ]},
        {label: 'Claude and GPT models', buckets: [
          {id: '3p-weekly', label: '周额度', usedPercent: 50, windowDurationMins: 10080, resetsAt: Math.floor(Date.now() / 1000) + 6 * 86400 + 16 * 3600},
          {id: '3p-5h', label: '5 小时额度', usedPercent: 0, windowDurationMins: 300, resetsAt: null},
        ]},
      ],
    }};
    publish(staleMixed);
    await desktop.evaluate(q => window.__lingerUpdateQuota(q), staleMixed);
    await desktop.waitForFunction(() => document.querySelector('.linger-quota__summary')?.textContent === '剩余 95.6%');
    await mobile.waitForFunction(() => document.querySelector('#quota-bar .quota-summary-value')?.textContent === '95.6%');
    // Without finite Gemini readings, both UIs fall back to the backend/other pool reading.
    const geminiEmpty = {antigravity: {
      usedPercent: 25,
      updatedAt: Date.now(),
      usageGroups: [
        {label: 'Gemini Models', buckets: [{id: 'gemini-weekly', label: '周额度', usedPercent: null, windowDurationMins: 10080}]},
        {label: 'Claude and GPT models', buckets: [
          {id: '3p-weekly', label: '周额度', usedPercent: 50, windowDurationMins: 10080},
          {id: '3p-5h', label: '5 小时额度', usedPercent: 25, windowDurationMins: 300},
        ]},
      ],
    }};
    publish(geminiEmpty);
    await desktop.evaluate(q => window.__lingerUpdateQuota(q), geminiEmpty);
    await desktop.waitForFunction(() => document.querySelector('.linger-quota__summary')?.textContent === '剩余 75%');
    await mobile.waitForFunction(() => document.querySelector('#quota-bar .quota-summary-value')?.textContent === '75%');
    console.log('PASS: authoritative account buckets render once per native group, with independent windows and reset countdown.');
    const isolated = await desktop.evaluate(() => ({
      cursor: window.__lingerQuotaView('cursor', {percent: 42}).percent,
      chatgpt: window.__lingerQuotaView('chatgpt', {chatgpt: {primary: {usedPercent: 17}}}).percent,
      kiro: window.__lingerQuotaView('kiro', {kiro: {usedPercent: 25}}).percent,
    }));
    assert.deepEqual(isolated, {cursor: null, chatgpt: 17, kiro: 25}, "legacy Cursor percent must never be shown as Grok Build");
    // A paired-phone Grok Build view must not render the old Cursor account.
    const legacy = {percent:42,autoPercent:75,apiPercent:15,email:'wrong-cursor@example.invalid',plan:'Legacy Cursor'};
    publish(legacy);
    await mobile.click('#engine-more');
    await mobile.waitForSelector('#engine-more-menu button[data-engine="cursor"]:not([disabled])');
    await mobile.click('#engine-more-menu button[data-engine="cursor"]');
    await mobile.waitForSelector('#quota-bar .quota-icon[aria-label^="Grok Build 账户额度"]');
    await mobile.click('#quota-bar .quota-icon');
    await mobile.waitForSelector('#quota-bar .quota-pop a[href="https://grok.com/dashboard/usage"]');
    const buildPopup = await mobile.$eval('#quota-bar .quota-pop',el=>el.innerText);
    assert.ok(buildPopup.includes('暂无可核验额度'));
    assert.ok(!buildPopup.includes('wrong-cursor') && !buildPopup.includes('Legacy Cursor') && !buildPopup.includes('58%'));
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
