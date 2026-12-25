'use strict';
// Browser fixtures for the shipped PC and phone selectors. No real prompts or preferences.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const cp = require('node:child_process');
const spawn = cp.spawn;
cp.spawn = (command, args, options) => spawn(command, args, { ...options, windowsHide: true });
require('node:module').syncBuiltinESMExports();
const puppeteer = require(process.env.LINGER_PUPPETEER_MODULE || path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const readTool = name => fs.readFileSync(path.join(__dirname, name), 'utf8');
const root = path.resolve(__dirname, '../frontend');

const session = { id: 'antigravity-existing', platform: 'antigravity', title: 'Model fixture',
  workspace: 'C:/project', messages: [], lastTs: Date.now(), messageCount: 0 };
const groups = [
  ['Gemini 4 Hydrogen', [['101', 'Low'], ['102', 'Medium'], ['103', 'High'], ['104', 'XHigh']]],
  ['Gemini 3.8 Flash', [['201', 'Low'], ['202', 'Medium'], ['203', 'High', true]]],
  ['Claude Sonnet 4.6', [['301', 'Thinking']]],
].map(([label, efforts]) => ({id:'antigravity-model:'+label, label,
  efforts:efforts.map(([id, label, disabled]) => ({id, label, disabled:!!disabled, default:label==='Medium'||label==='Thinking'}))}));

function modelStore() {
  const models = structuredClone(groups);
  let row = models[0], effort = row.efforts[2];
  const nativeRows = models.flatMap(m => m.efforts.map(e => ({id:e.id,label:`${m.label} (${e.label})`,disabled:e.disabled})));
  const snapshot = () => ({ok:true, engine:'antigravity', models:nativeRows, model:effort.id,
    modelLabel:`${row.label} (${effort.label})`, picker:{models, model:row.id, modelLabel:row.label,
      effort:effort.id, effortLabel:effort.label}});
  const save = body => {
    const choice = models.find(m => m.id === body.model);
    const variant = choice?.efforts.find(e => !e.disabled && e.id === body.effort);
    assert.ok(variant, JSON.stringify(body));
    for (const item of row.efforts) item.default = item.id === effort.id;
    row = choice; effort = variant;
    for (const item of row.efforts) item.default = item.id === effort.id;
    return snapshot();
  };
  return { snapshot, save };
}

const quota = {
  model:'103', usedPercent:0, updatedAt:Date.now(),
  models:modelStore().snapshot().models.map(row => ({...row, usedPercent:['201','104'].includes(row.id) ? 100 : 0,
    resetsAt:Math.floor(Date.now()/1000)+3600})),
};
const phoneSource = readTool('chatgpt-mobile-smoke.cjs');
const phoneModel = modelStore();
const phone = new Function('require', '__dirname', 'session', 'catalogFixture', 'agQuota', phoneSource
  .slice(0, phoneSource.indexOf('(async () =>'))
  .replace('chatgpt: quota }, ts:', 'antigravity: agQuota }, ts:')
  .replace('linger-chatgpt-mirror', 'linger-(?:antigravity-send|chatgpt-mirror)')
  .replace(/const sessions = \[\{[\s\S]*?\}\];/, 'const sessions = [session];')
  .replace("  if (route === '/api/chatgpt/models')", `
  if (route === '/api/antigravity/models') return json(catalogFixture.snapshot());
  if (route === '/api/session-model') return json(req.method === 'POST' ? catalogFixture.save(body) : catalogFixture.snapshot());
  if (route === '/api/antigravity/create') {
    sessions.push({...session,id:'antigravity-created'});
    return json({ok:true,sessionId:'antigravity-created'});
  }
  if (route === '/api/chatgpt/models')`) + '\nreturn {server, requests};'
)(require, __dirname, session, phoneModel, quota);

const settingsSource = readTool('settings-smoke.cjs');
const startup = new Function(settingsSource.slice(settingsSource.indexOf('const settingsJson ='), settingsSource.indexOf('const stubJs =')) + '\nreturn responses;')();
startup.linger_account_quota = {antigravity:quota};
startup.get_state.sessions = [session];
startup.get_state.activeSessionId = session.id;
startup.get_state.bridgeConnected = true;
const pc = http.createServer((req, res) => {
  const route = new URL(req.url, 'http://localhost').pathname;
  const file = path.join(root, route === '/' ? 'index.html' : route.slice(1));
  if (!file.startsWith(root + path.sep) || !fs.existsSync(file)) { res.statusCode = 404; return res.end(); }
  const mime = {'.js':'text/javascript','.css':'text/css','.html':'text/html'};
  res.setHeader('content-type', mime[path.extname(file)] || 'application/octet-stream');
  res.end(fs.readFileSync(file));
});

const listen = async server => {
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  return 'http://127.0.0.1:' + server.address().port;
};

async function verifyPicker(page, {popover, modelAttr, effortAttr, selectedAttr}) {
  const model = index => `${popover} [${modelAttr}="${groups[index].id}"]`;
  const effort = id => `${popover} [${effortAttr}="${id}"]`;
  const chosen = selector => page.waitForFunction((sel, attr) => document.querySelector(sel)?.getAttribute(attr) === 'true', {}, selector, selectedAttr);
  await chosen(effort('103'));
  assert.equal(await page.$$eval(`${popover} [${modelAttr}]`, rows => rows.length), 3);
  assert.equal(await page.$$eval(`${popover} [${effortAttr}]`, buttons => buttons.length), 4);
  await page.click(model(1));
  await chosen(effort('202'));
  assert.equal(await page.$eval(effort('203'), b => b.disabled), true);
  await page.click(effort('201'));
  await chosen(effort('201'));
  await page.click(model(2));
  await chosen(effort('301'));
  assert.equal(await page.$eval(effort('301'), b => b.disabled), true);
  await page.click(model(0));
  await chosen(effort('103'));
  await page.click(model(1));
  await chosen(effort('201'));
  const rect = await page.$eval(popover, el => {
    const r = el.getBoundingClientRect();
    return {width:r.width, height:r.height, fits:r.left>=0 && r.right<=innerWidth+1 && r.top>=0 && r.bottom<=innerHeight+1};
  });
  assert.ok(rect.width > 0 && rect.height > 0 && rect.fits, JSON.stringify(rect));
}

(async () => {
  let browser;
  try {
    const [desktopUrl, phoneUrl] = await Promise.all([listen(pc), listen(phone.server)]);
    browser = await puppeteer.launch({ executablePath: process.env.LINGER_BROWSER_EXECUTABLE || 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
      headless:true, args:['--no-first-run','--disable-gpu'] });
    const desktop = await browser.newPage();
    const modelFixture = modelStore();
    const desktopDialogs = [];
    desktop.on('dialog', async dialog => { desktopDialogs.push(dialog.message()); await dialog.dismiss(); });
    const quotaNotice = async (page, model) => {
      await page.waitForFunction(name => document.querySelector('.linger-notice-title')?.textContent === '模型额度不足' && document.querySelector('.linger-notice-message')?.textContent.includes(name), {}, model);
      assert.match(await page.$eval('.linger-notice-message', el => el.textContent), /额度已用完.*本次未发送.*切换模型/);
    };
    const closeNotice = async page => {
      await page.click('.linger-notice-close');
      await page.waitForSelector('.linger-notice', {hidden:true});
    };
    await desktop.exposeFunction('fixtureReadModel', () => modelFixture.snapshot());
    await desktop.exposeFunction('fixtureSaveModel', payload => modelFixture.save(payload));
    await desktop.evaluateOnNewDocument(responses => {
      localStorage.setItem('linger:client-engine', 'antigravity');
      let next = 1;
      window.fixtureSubmissions = [];
      window.__TAURI_INTERNALS__ = {
        async invoke(cmd, payload) {
          if (cmd === 'linger_compose_catalog') return window.fixtureReadModel();
          if (/^submit_reply|^linger_create_antigravity_session/.test(cmd)) window.fixtureSubmissions.push(cmd);
          if (cmd === 'linger_get_session_model') return window.fixtureReadModel();
          if (cmd === 'linger_set_session_model') return window.fixtureSaveModel(payload);
          if (cmd === 'plugin:event|listen') return next++;
          return responses[cmd] ?? null;
        },
        transformCallback(fn) {const id=next++;window['_cb'+id]=fn;return id;},
        metadata:{currentWindow:{label:'linger-authorized-main'},currentWebview:{label:'linger-authorized-main'}},
        plugins:{path:{sep:'\\',delimiter:';'}}
      };
    }, startup);
    await desktop.setViewport({width:1000,height:680});
    await desktop.goto(desktopUrl, {waitUntil:'domcontentloaded'});
    await desktop.waitForSelector('.linger-ui-composer__model');
    await desktop.click('.linger-ui-composer__model');
    await verifyPicker(desktop, {popover:'.linger-ui-composer__model-pop--antigravity',
      modelAttr:'data-session-model', effortAttr:'data-session-effort', selectedAttr:'aria-selected'});

    const editor = '.linger-ui-composer__editable';
    await desktop.click(editor);
    await desktop.keyboard.type('keep draft');
    await desktop.waitForSelector('.linger-ui-composer__send-inline:not([disabled])');
    await desktop.click('.linger-ui-composer__send-inline');
    await quotaNotice(desktop, 'Gemini 3.8 Flash (Low)');
    await closeNotice(desktop);
    await desktop.focus(editor);
    await desktop.keyboard.press('Enter');
    await quotaNotice(desktop, 'Gemini 3.8 Flash (Low)');
    await closeNotice(desktop);
    assert.equal(await desktop.$eval(editor, el => el.textContent), 'keep draft');
    await desktop.evaluate(() => window.lingerOpenAntigravityCompose({paths:['C:/project'],preferred:'C:/project'}));
    await desktop.waitForSelector('.linger-compose textarea', {visible:true});
    await desktop.type('.linger-compose textarea','first draft');
    await desktop.click('.linger-compose .linger-modal__footer .linger-btn-pri');
    await quotaNotice(desktop, 'Gemini 3.8 Flash (Low)');
    assert.deepEqual(desktopDialogs, [], 'no native confirmation or paid bypass');
    assert.equal(await desktop.$eval('.linger-compose textarea', el => el.value), 'first draft');
    assert.deepEqual(await desktop.evaluate(() => window.fixtureSubmissions), []);

    const mobile = await browser.newPage();
    const mobileDialogs = [];
    mobile.on('dialog', async dialog => { mobileDialogs.push(dialog.message()); await dialog.dismiss(); });
    mobile.setDefaultTimeout(10000);
    await mobile.setViewport({width:360,height:740,isMobile:true,hasTouch:true});
    await mobile.evaluateOnNewDocument(() => {
      const scope = JSON.stringify([location.origin, 'fixture', 'mobile-smoke']);
      localStorage.setItem('linger.mobile.clientEngine.v1','antigravity');
      localStorage.setItem('linger.partition.'+scope+'.linger.mobile.clientEngine.v1','antigravity');
    });
    await mobile.goto(phoneUrl+'/#k=fixture',{waitUntil:'domcontentloaded'});
    const tap = selector => mobile.$eval(selector, el => el.click());
    const sessionRow = '.session-item[data-session-id="antigravity-existing"]';
    await mobile.waitForSelector(sessionRow);
    await tap(sessionRow);
    await mobile.waitForSelector('#chat-screen:not([hidden])');
    await mobile.waitForSelector('#model-peek:not([hidden])');
    await tap('#model-peek');
    await verifyPicker(mobile, {popover:'#session-model-sheet.is-antigravity:not([hidden])',
      modelAttr:'data-model', effortAttr:'data-effort', selectedAttr:'aria-pressed'});
    await tap('#session-model-close');
    await (await mobile.$('#attach-input')).uploadFile(path.join(root, 'assets/linger-icon.png'));
    await mobile.waitForSelector('#attach-strip .attach-chip');
    await mobile.type('#input', 'keep draft');
    await mobile.waitForSelector('#send-btn:not([disabled])');
    await tap('#send-btn');
    await quotaNotice(mobile, 'Gemini 3.8 Flash (Low)');
    assert.equal(await mobile.$eval('#input', el=>el.value), 'keep draft');
    assert.equal(await mobile.$$eval('#attach-strip .attach-chip', chips=>chips.length), 1);
    assert.equal(phone.requests.some(request => request.route==='/api/reply'), false);
    await closeNotice(mobile);
    await tap('#send-btn');
    await quotaNotice(mobile, 'Gemini 3.8 Flash (Low)');
    assert.equal(phone.requests.some(request => request.route==='/api/reply'), false, 'repeated clicks remain blocked');
    await closeNotice(mobile);
    await tap('#model-peek');
    await mobile.waitForSelector('#session-model-sheet.is-antigravity:not([hidden]) [data-effort="202"]');
    await tap('#session-model-sheet [data-effort="202"]');
    await mobile.waitForFunction(() => document.querySelector('#session-model-sheet [data-effort="202"]')?.getAttribute('aria-pressed') === 'true');
    await tap('#session-model-close');
    await Promise.all([
      mobile.waitForResponse(res => new URL(res.url()).pathname === '/api/reply'), tap('#send-btn')
    ]);
    await mobile.waitForFunction(() => !document.getElementById('input').value);
    const sent = phone.requests.filter(row => row.route === '/api/reply');
    assert.equal(sent.length, 1);
    assert.equal(sent[0].body.text, 'keep draft');
    assert.equal(sent[0].body.images.length, 1);
    await tap('#back-btn');
    await mobile.waitForSelector('#compose-btn:not([disabled])');
    await tap('#compose-btn');
    await mobile.waitForSelector('#create-mode-sheet:not([hidden])');
    await tap('#create-conversation');
    await mobile.waitForSelector('#compose-grok-model-peek:not([disabled]):not([hidden])');
    await tap('#compose-grok-model-peek');
    const composePicker = '#compose-model-sheet.is-antigravity:not([hidden])';
    await mobile.waitForSelector(composePicker+' [data-effort="202"]');
    await tap(composePicker+` [data-model="${groups[0].id}"]`);
    await tap(composePicker+' [data-effort="104"]');
    await tap('#compose-model-close');
    await mobile.type('#compose-grok-text','first draft');
    await tap('#compose-send');
    await quotaNotice(mobile, 'Gemini 4 Hydrogen (XHigh)');
    await closeNotice(mobile);
    assert.equal(await mobile.$eval('#compose-grok-text', el=>el.value), 'first draft');
    assert.equal(phone.requests.some(request => request.route==='/api/antigravity/create'), false);
    await mobile.$eval('#compose-grok-text', el=>{el.value='';el.dispatchEvent(new Event('input',{bubbles:true}));});
    const create = mobile.waitForResponse(response => new URL(response.url()).pathname==='/api/antigravity/create');
    await tap('#compose-send');
    await create;
    assert.equal(phone.requests.find(request => request.route==='/api/antigravity/create').body.model, '104');
    assert.equal(phone.requests.filter(request => request.route==='/api/reply').length, 1);
    assert.deepEqual(mobileDialogs, [], 'no native confirmation or paid bypass');
    assert.equal(await mobile.$('.linger-notice'), null, 'empty creation needs no quota');
    console.log('PASS: exhausted native variants block desktop click, Enter, mobile send and creation with in-app notice and intact drafts. Switching to a usable model sends text and attachment once.');
    console.log('Antigravity PC and phone model groups, effort switching, fixed/disabled variants, remembered choices and native create ID passed');
  } finally {
    await browser?.close();
    for (const server of [pc, phone.server]) { server.closeAllConnections(); server.close(); }
  }
})().catch(error => { console.error(error.stack); process.exitCode=1; });
