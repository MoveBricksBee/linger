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

const phoneSource = readTool('chatgpt-mobile-smoke.cjs');
const phoneModel = modelStore();
const phone = new Function('require', '__dirname', 'session', 'catalogFixture', phoneSource
  .slice(0, phoneSource.indexOf('(async () =>'))
  .replace(/const sessions = \[\{[\s\S]*?\}\];/, 'const sessions = [session];')
  .replace("  if (route === '/api/chatgpt/models')", `
  if (route === '/api/antigravity/models') return json(catalogFixture.snapshot());
  if (route === '/api/session-model') return json(req.method === 'POST' ? catalogFixture.save(body) : catalogFixture.snapshot());
  if (route === '/api/antigravity/create') {
    sessions.push({...session,id:'antigravity-created'});
    return json({ok:true,sessionId:'antigravity-created'});
  }
  if (route === '/api/chatgpt/models')`) + '\nreturn {server, requests};'
)(require, __dirname, session, phoneModel);

const settingsSource = readTool('settings-smoke.cjs');
const startup = new Function(settingsSource.slice(settingsSource.indexOf('const settingsJson ='), settingsSource.indexOf('const stubJs =')) + '\nreturn responses;')();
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
    await desktop.exposeFunction('fixtureReadModel', () => modelFixture.snapshot());
    await desktop.exposeFunction('fixtureSaveModel', payload => modelFixture.save(payload));
    await desktop.evaluateOnNewDocument(responses => {
      localStorage.setItem('linger:client-engine', 'antigravity');
      let next = 1;
      window.__TAURI_INTERNALS__ = {
        async invoke(cmd, payload) {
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

    const mobile = await browser.newPage();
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
    await tap('#back-btn');
    await mobile.waitForSelector('#compose-btn:not([disabled])');
    await tap('#compose-btn');
    await mobile.waitForSelector('#create-mode-sheet:not([hidden])');
    await tap('#create-conversation');
    await mobile.waitForSelector('#compose-grok-model-peek:not([disabled]):not([hidden])');
    await tap('#compose-grok-model-peek');
    const composePicker = '#compose-model-sheet.is-antigravity:not([hidden])';
    await mobile.waitForSelector(composePicker+' [data-effort="201"]');
    await tap(composePicker+` [data-model="${groups[0].id}"]`);
    await tap(composePicker+' [data-effort="104"]');
    await tap('#compose-model-close');
    const create = mobile.waitForResponse(response => new URL(response.url()).pathname==='/api/antigravity/create');
    await tap('#compose-send');
    await create;
    assert.equal(phone.requests.find(request => request.route==='/api/antigravity/create').body.model, '104');
    assert.equal(phone.requests.some(request => request.route==='/api/reply'), false);
    console.log('Antigravity PC and phone model groups, effort switching, fixed/disabled variants, remembered choices and native create ID passed');
  } finally {
    await browser?.close();
    for (const server of [pc, phone.server]) { server.closeAllConnections(); server.close(); }
  }
})().catch(error => { console.error(error.stack); process.exitCode=1; });
