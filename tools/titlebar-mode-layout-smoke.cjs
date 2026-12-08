// Shipped desktop UI in a separate browser; native WebView metrics stay untouched.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
process.env.TEMP ||= os.tmpdir();
const puppeteer = require(process.env.LINGER_PUPPETEER_MODULE || path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
let fixture = fs.readFileSync(path.join(__dirname, 'chatgpt-scroll-smoke.cjs'), 'utf8');
fixture = fixture.replace(/^const puppeteer = require\([^\n]+\);\r?\n/m, '');
fixture = fixture.replace('const stub = `', `
responses.list_panel_config = {modes:[], appModes:[
  {id:'mcp',label:'桥接模式',productId:'bridge',blocks:[]},
  {id:'retryMcp',label:'重试 MCP',productId:'bridge',blocks:[]},
  {id:'refund',label:'对话退款',productId:'bridge',blocks:[]}
]};
responses.get_state.bridgeConnected = true;
responses.get_state.sessions = [];
responses.get_state.activeSessionId = null;
responses.get_state.waitSnapshot.sessionRuntimeStatuses = {};
responses.linger_account_quota = {percent:42,grokPercent:33,botPercent:55,
  chatgpt:{primary:{usedPercent:79,windowDurationMins:300},secondary:{usedPercent:12,windowDurationMins:10080}},
  kiro:{usedPercent:20,used:20,limit:100},antigravity:{model:'fixture',models:[{id:'fixture',label:'Fixture',usedPercent:60}]}};
const stub = \``);
fixture = fixture.replace('window.__calls=[];', `window.__calls=[];
window.__responses.list_panel_config.appModes = window.__responses.list_panel_config.appModes.slice(0, Number(sessionStorage.getItem('mode-count') ?? 3));
window.__responses.linger_chatgpt_environment_status = {connected:true,running:true,installed:true};`);
const {server} = new Function('require', '__dirname', 'puppeteer', fixture.slice(0, fixture.indexOf('(async () =>')) + '\nreturn {server};')(require, __dirname, puppeteer);

(async () => {
  let browser;
  const output = path.join(__dirname, '../.linger-recon/titlebar-mode-layout');
  fs.mkdirSync(output, {recursive:true});
  try {
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    browser = await puppeteer.launch({executablePath: process.env.LINGER_BROWSER_EXECUTABLE ||
      (process.platform === 'darwin' ? '/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge' : 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe'), headless:true});
    const page = await browser.newPage(), errors = [];
    page.on('pageerror', e => errors.push(e.message));
    await page.setViewport({width:1280,height:820});
    await page.goto('http://127.0.0.1:' + server.address().port, {waitUntil:'networkidle2'});
    const picker = '.linger-client-picker__trigger';
    const mode = '.linger-ui-titlebar__actions > .linger-app-mode';
    await page.waitForSelector(picker);
    const choose = async value => {
      await page.click(picker);
      await page.waitForSelector('.linger-client-picker__dropdown');
      await page.click('.linger-client-picker__dropdown [data-value="' + value + '"]');
      await page.waitForFunction(value => localStorage.getItem('linger:client-engine') === value, {}, value);
      await page.waitForFunction(value => {
        const view = window.__lingerQuotaView(value,window.__responses.linger_account_quota);
        return document.querySelector('.linger-client-quota .linger-quota__btn')?.getAttribute('aria-label').startsWith(view.aria);
      }, {}, value);
    };
    const layout = async () => page.evaluate(() => {
      const box = el => el.getBoundingClientRect().toJSON();
      const actions = document.querySelector('.linger-ui-titlebar__actions');
      return {header:box(document.querySelector('.linger-ui-titlebar')),client:box(document.querySelector('.linger-client-engine')),actions:box(actions),
        versionVisible:!!document.querySelector('.linger-ui-titlebar__brand')?.getBoundingClientRect().width,
        controls:[...document.querySelectorAll('.linger-ui-titlebar .base-select__trigger,.linger-titlebar-settings,.linger-env-status__btn,.linger-quota__btn')].map(el => {
          const r = box(el), hit = document.elementFromPoint(r.x+r.width/2,r.y+r.height/2);
          return {...r,reachable:hit===el||el.contains(hit)};
        }),emptyStatus:!!actions.querySelector('.linger-ui-titlebar__status:empty')};
    });
    // Mirror the native initialization script in this isolated browser fixture.
    await page.evaluate(() => {document.documentElement.dataset.lingerTitlebar = 'macos';});
    let cases = 0;
    for (const client of ['chatgpt','cursor','grok','grok-bot','claude','antigravity','kiro','cursor','chatgpt']) {
      await choose(client);
      await page.waitForFunction(({mode,show}) => !!document.querySelector(mode) === show, {}, {mode,show:client==='cursor'});
      for (const width of [800,980,1280,1920]) for (const theme of ['daylight','indigoCyan']) {
        await page.setViewport({width,height:820});
        await page.evaluate(theme => {
          window.__responses.get_state.settings.colorTheme = theme;
          window.__responses.get_local_settings.colorTheme = theme;
          window.__emitState();
        }, theme);
        await page.waitForFunction(theme => document.documentElement.dataset.lingerTheme === theme, {}, theme);
        const r = await layout();
        assert.equal(r.header.height,36,'Compact native titlebar');
        assert.equal(r.versionVisible,false,'Version no longer occupies the navigation');
        assert.ok(r.client.left>=88 && r.client.right < r.actions.left && !r.emptyStatus, JSON.stringify({client,width,theme,r}));
        assert.ok(r.controls.every(b => b.height>=27 && b.left>=0 && b.right<=width && b.reachable), JSON.stringify({client,width,theme,r}));
        if (width===1280 && ['cursor','chatgpt'].includes(client))
          await page.screenshot({path:path.join(output,client+'-'+theme+'.png'),clip:{x:0,y:0,width,height:72}});
        cases++;
      }
    }
    await page.hover('.linger-quota__btn');
    await page.waitForSelector('.linger-quota__pop',{visible:true});
    assert.equal(await page.$eval('.linger-quota__summary',el=>el.textContent),'剩余 21%');
    const arc = await page.$eval('.linger-quota__ring-arc',el=>Number(el.getAttribute('stroke-dashoffset')));
    assert.ok(Math.abs(arc-2*Math.PI*8*0.79)<0.01,'Arc represents the remaining 21%');
    assert.match(await page.$eval('.linger-quota__pop',el=>el.textContent),/5 小时已用79%每周已用12%/);
    await page.mouse.move(500,200);
    assert.equal(await page.$('.linger-titlebar-settings'), null, 'Settings lives in the bottom-left profile menu');
    // A hidden selector must retain Cursor's chosen mode when switching clients.
    await choose('cursor');
    await page.click(mode + ' .base-select__trigger');
    await page.waitForSelector('.base-select__dropdown');
    await page.$$eval('.base-select__option', els => els.find(el => el.textContent.includes('对话退款')).click());
    await page.waitForFunction(() => localStorage.getItem('linger:app-mode') === 'refund');
    await choose('chatgpt');
    assert.equal(await page.$(mode), null);
    await choose('cursor');
    assert.match(await page.$eval(mode, el => el.textContent), /对话退款/);
    // Zero/one options hide the whole row; exactly two options show it.
    for (const count of [0,1,2,3]) {
      await page.evaluate(count => sessionStorage.setItem('mode-count',count), count);
      await page.reload({waitUntil:'networkidle2'});
      await page.waitForSelector(picker);
      assert.equal(!!await page.$(mode), count>1, 'option count '+count);
    }
    await choose('chatgpt');
    for (const [data,expected,tone] of [
      [{primary:{usedPercent:0}},'剩余 100%',''],
      [{primary:{usedPercent:80}},'剩余 20%','linger-quota--high'],
      [{primary:{usedPercent:100}},'剩余 0%','linger-quota--full'],
      [{},'额度 —','']
    ]) {
      await page.evaluate(data=>{
        window.__responses.linger_account_quota.chatgpt=data;
        window.__lingerUpdateQuota(window.__responses.linger_account_quota);
      },data);
      assert.equal(await page.$eval('.linger-quota__summary',el=>el.textContent),expected);
      assert.equal(await page.$eval('.linger-quota',el=>el.className),'linger-quota'+(tone?' '+tone:''));
    }
    assert.deepEqual(errors, []);
    assert.equal(await page.evaluate(() => window.__calls.some(([cmd]) => /submit_reply|send_reply/.test(cmd))), false);
    console.log('PASS: '+cases+' client/theme/width layouts; hidden version; independent quota summary/tooltip, zero/missing data; 0/1/2/3 options; saved Cursor mode; no runtime errors.');
  } finally {
    if (browser) await browser.close();
    server.closeAllConnections();
    await new Promise(resolve => server.close(resolve));
  }
})().catch(error => {console.error(error);process.exitCode=1;});
