// Shipped UI in an isolated browser; --native-fixture exports business stubs for
// the Rust example, which supplies stub business commands in its Rust handler.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path');
const output = path.resolve(__dirname, '../.linger-recon/windows-titlebar');
fs.mkdirSync(output, {recursive: true});
const puppeteer = require(process.env.LINGER_PUPPETEER_MODULE ||
  path.join(require('node:os').tmpdir(), 'linger-mobile-probe/node_modules/puppeteer-core'));
let fixture = fs.readFileSync(path.join(__dirname, 'chatgpt-scroll-smoke.cjs'), 'utf8');
fixture = fixture.replace(/^const puppeteer = require\([^\n]+\);\r?\n/m, '');
fixture = fixture.replace('const stub = `', `
responses.list_panel_config = {modes:[],appModes:[
  {id:'mcp',label:'桥接模式',productId:'bridge',blocks:[]},
  {id:'retryMcp',label:'重试 MCP',productId:'bridge',blocks:[]},
  {id:'refund',label:'对话退款',productId:'bridge',blocks:[]}
]};
responses.get_state.sessions = [];
responses.get_state.activeSessionId = null;
responses.get_state.bridgeConnected = true;
responses.get_state.waitSnapshot.sessionRuntimeStatuses = {};
responses.get_state.settings.colorTheme = 'aurora';
responses.get_local_settings.colorTheme = 'aurora';
responses.linger_account_quota = {percent:42,grokPercent:33,botPercent:55,
  chatgpt:{primary:{usedPercent:65},secondary:{usedPercent:12}},
  kiro:{usedPercent:20,used:20,limit:100},antigravity:{model:'fixture',models:[]}};
responses.linger_chatgpt_environment_status = {connected:true,running:true,installed:true};
const stub = \``);
fixture = fixture.replace('window.__calls=[];', `window.__calls=[];
document.addEventListener('DOMContentLoaded', () => {
  document.documentElement.dataset.lingerTitlebar = sessionStorage.getItem('chrome-platform') || 'windows';
}, {once:true});
window.__responses.get_activation_status.activated = sessionStorage.getItem('chrome-inactive') !== 'true';
if(sessionStorage.getItem('chrome-inactive') === 'true') {
  for(const key of ['get_activation_status','recover_activation','get_access_identity_preview'])
    window.__responses[key] = {activated:false,recoverable:false,status:'inactive',message:''};
}
if(sessionStorage.getItem('chrome-policy-unavailable') === 'true') {
  window.__responses.get_activation_status = {activated:false,status:'activation_policy_unavailable',message:'请联网后重试'};
}
window.__setActivation = status => {
  window.__responses.get_activation_status = {recoverable:false,message:'',...status};
  for (const [id, listener] of listeners) {
    if (listener.event === 'linger:activation-access') window['_cb'+listener.handler]({id,event:listener.event});
  }
};
window.__chromeMaximized = false;
const chromeInvoke = async (cmd) => {
  if(cmd === 'plugin:window|is_maximized') return window.__chromeMaximized;
  if(cmd === 'plugin:window|toggle_maximize') window.__chromeMaximized = !window.__chromeMaximized;
  return null;
};`);
fixture = fixture.replace("window.__calls.push([cmd,payload]);", `window.__calls.push([cmd,payload]);
    if(cmd === 'activation_redeem_invite_code'){
      if (payload.inviteCode !== 'fixture-valid') return {activated:false,message:'激活码无效'};
      window.__responses.get_activation_status = {activated:true,status:'active',recoverable:false,message:''};
      return window.__responses.get_activation_status;
    }
    if(cmd === 'open_authorized_main_window'){
      window.__setActivation(window.__responses.get_activation_status);
      return {opened:true};
    }
    if(cmd === 'retry_activation_policy'){
      window.__setActivation({activated:true,status:'not_required'});
      return window.__responses.get_activation_status;
    }
    if(cmd.startsWith('plugin:window|')) {
      if(window.__chromeReject) throw Error('fixture window IPC failure');
      return chromeInvoke(cmd);
    }`);
const {server, responses} = new Function('require', '__dirname', 'puppeteer',
  fixture.slice(0, fixture.indexOf('(async () =>')) + '\nreturn {server,responses};')(require, __dirname, puppeteer);

if (process.argv.includes('--native-fixture')) {
  const script = `
localStorage.setItem('linger:client-engine','chatgpt');
window.__responses = ${JSON.stringify(responses)};
window.__calls = [];
window.__responses.get_activation_status.activated = sessionStorage.getItem('chrome-inactive') !== 'true';
if(sessionStorage.getItem('chrome-inactive') === 'true') {
  for(const key of ['get_activation_status','recover_activation','get_access_identity_preview'])
    window.__responses[key] = {activated:false,recoverable:false,status:'inactive',message:''};
}
const nativeInvoke = window.__TAURI_INTERNALS__.invoke.bind(window.__TAURI_INTERNALS__);
window.__emitState = () => nativeInvoke('plugin:event|emit', {
  event:'linger:state', payload:structuredClone(window.__responses.get_state)
});`;
  const file = path.join(output, 'native-fixture.js');
  fs.writeFileSync(file, script);
  fs.writeFileSync(path.join(output, 'native-fixture.json'), JSON.stringify(responses));
  console.log(file);
} else (async () => {
  let browser, page;
  try {
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    browser = await puppeteer.launch({executablePath: process.env.LINGER_BROWSER_EXECUTABLE ||
      'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless:true});
    page = await browser.newPage();
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.setViewport({width:1280,height:820});
    await page.goto('http://127.0.0.1:' + server.address().port, {waitUntil:'networkidle2'});
    await page.waitForSelector('.linger-ui-titlebar');
    await page.waitForSelector('.linger-windows-controls');
    const choose = async value => {
      await page.click('.linger-client-picker__trigger');
      await page.waitForSelector('.linger-client-picker__dropdown');
      await page.click('.linger-client-picker__dropdown [data-value="' + value + '"]');
      await page.waitForFunction(value => localStorage.getItem('linger:client-engine') === value, {}, value);
    };
    let cases = 0;
    for (const client of ['chatgpt','cursor','grok','grok-bot','claude','antigravity','kiro']) {
      await choose(client);
      for (const width of [800,980,1280,1920]) for (const theme of ['daylight','aurora']) {
        await page.setViewport({width,height:820});
        await page.evaluate(theme => {
          window.__responses.get_state.settings.colorTheme = theme;
          window.__responses.get_local_settings.colorTheme = theme;
          window.__emitState();
        }, theme);
        await page.waitForFunction(theme => document.documentElement.dataset.lingerTheme === theme, {}, theme);
        const layout = await page.evaluate(() => {
          const box = el => el.getBoundingClientRect().toJSON();
          const controls = document.querySelector('.linger-windows-controls');
          const bar = document.querySelector('.linger-ui-titlebar');
          return {bar:box(bar),controls:box(controls),fallback:!document.querySelector('.linger-windows-fallback').hidden,
            logos:[...document.querySelectorAll('.linger-ui-titlebar__logo')].filter(el=>el.getBoundingClientRect().width).length,
            buttons:[...document.querySelectorAll('.linger-ui-titlebar button,.linger-ui-titlebar .base-select__trigger,.linger-windows-controls button')]
              .filter(el=>el.getBoundingClientRect().width).map(el=>{
                const r=box(el), hit=document.elementFromPoint(r.x+r.width/2,r.y+r.height/2);
                return {...r,window:!!el.closest('.linger-windows-controls'),reachable:hit===el||el.contains(hit)};
              })};
        });
        assert.equal(layout.bar.height,44);
        assert.equal(layout.bar.top,0);
        assert.equal(layout.logos,1);
        assert.equal(layout.fallback,false);
        assert.equal(layout.controls.right,width);
        assert.ok(layout.buttons.every(b => b.height>=28 && b.left>=0 && b.right<=width && b.reachable
          && (b.window || b.right<=layout.controls.left)), JSON.stringify({client,width,theme,layout}));
        if(width===1280 && ['chatgpt','cursor'].includes(client))
          await page.screenshot({path:path.join(output, client+'-'+theme+'.png'),clip:{x:0,y:0,width,height:90}});
        cases++;
      }
    }
    console.log('PASS: '+cases+' client/width/theme layouts');
    await choose('chatgpt');
    const control = action => '.linger-windows-controls [data-window-action="' + action + '"]';
    await page.click(control('toggle_maximize'));
    await page.waitForFunction(() => document.querySelector('.linger-windows-controls').dataset.maximized === 'true');
    assert.equal(await page.$eval(control('toggle_maximize'),el=>el.getAttribute('aria-label')),'还原');
    await page.focus(control('toggle_maximize'));
    await page.keyboard.press('Space');
    await page.waitForFunction(() => document.querySelector('.linger-windows-controls').dataset.maximized === 'false');
    await page.click(control('minimize'));
    await page.click(control('close'));
    for(const action of ['minimize','close']) assert.ok(await page.evaluate(action =>
      window.__calls.some(([cmd]) => cmd === 'plugin:window|' + action),action));
    // Header blanks/logo drag once; double press maximizes once; controls never drag.
    await page.evaluate(() => {window.__calls=[];});
    await page.$eval('.linger-ui-titlebar__logo',el=>el.dispatchEvent(new MouseEvent('mousedown',{button:0,detail:1,bubbles:true})));
    await page.$eval('.linger-ui-titlebar',el=>el.dispatchEvent(new MouseEvent('mousedown',{button:0,detail:2,bubbles:true})));
    await page.waitForFunction(() => document.querySelector('.linger-windows-controls').dataset.maximized === 'true');
    const calls = await page.evaluate(() => window.__calls.map(([cmd])=>cmd));
    assert.equal(calls.filter(cmd=>cmd==='plugin:window|start_dragging').length,1);
    assert.equal(calls.filter(cmd=>cmd==='plugin:window|toggle_maximize').length,1);
    await page.$eval('.linger-ui-titlebar',el=>el.dispatchEvent(new MouseEvent('dblclick',{button:0,detail:2,bubbles:true})));
    assert.equal(await page.evaluate(()=>window.__calls.filter(([cmd])=>cmd==='plugin:window|toggle_maximize').length),1,
      'mousedown + dblclick must maximize only once');
    await page.evaluate(() => {window.__calls=[];});
    await page.click('.linger-client-picker__trigger');
    await page.waitForSelector('.linger-client-picker__dropdown');
    await page.keyboard.press('Escape');
    await page.evaluate(() => window.dispatchEvent(new CustomEvent('linger:open-settings')));
    await page.waitForSelector('.settings-drawer');
    assert.equal(await page.evaluate(() => window.__calls.some(([cmd]) => cmd==='plugin:window|start_dragging')),false);
    // Drawer close and OS window close must have separate, reachable hit areas.
    for (const width of [800,980,1280,1920]) for (const height of [600,820]) for (const theme of ['daylight','aurora']) {
      await page.setViewport({width,height});
      await page.evaluate(theme => {
        window.__responses.get_state.settings.colorTheme = theme;
        window.__responses.get_local_settings.colorTheme = theme;
        window.__emitState();
      }, theme);
      await page.waitForFunction(theme => document.documentElement.dataset.lingerTheme === theme, {}, theme);
      await page.waitForFunction(() => Math.abs(document.querySelector('.settings-drawer').getBoundingClientRect().right - innerWidth) < 1);
      const layout = await page.evaluate(() => {
        const drawer = document.querySelector('.settings-drawer');
        const close = drawer.querySelector('.linger-ui-drawer__header button');
        const controls = document.querySelector('.linger-windows-controls');
        const box = el => el.getBoundingClientRect().toJSON();
        const reachable = el => {
          const r = box(el), hit = document.elementFromPoint(r.x+r.width/2,r.y+r.height/2);
          return hit === el || el.contains(hit);
        };
        return {drawer:box(drawer),close:box(close),controls:box(controls),
          footer:box(drawer.querySelector('.linger-ui-drawer__footer')),
          reachable:reachable(close) && [...controls.children].every(reachable)};
      });
      assert.ok(layout.drawer.top >= layout.controls.bottom && layout.close.top >= layout.controls.bottom,
        'Settings must start below window controls: ' + JSON.stringify({width,height,theme,layout}));
      assert.ok(layout.footer.bottom <= height && layout.reachable,
        'Settings footer and both close buttons stay reachable: ' + JSON.stringify({width,height,theme,layout}));
    }
    await page.screenshot({path:path.join(output,'settings-close-separated.png')});
    const closesBefore = await page.evaluate(() => window.__calls.filter(([cmd]) => cmd==='plugin:window|close').length);
    await page.click('.settings-drawer .linger-ui-drawer__header button');
    await page.waitForFunction(() => !document.querySelector('.settings-drawer')?.getBoundingClientRect().width);
    assert.equal(await page.evaluate(() => window.__calls.filter(([cmd]) => cmd==='plugin:window|close').length),closesBefore,
      'Closing settings must not close the application');
    await page.evaluate(() => window.dispatchEvent(new CustomEvent('linger:open-settings')));
    await page.waitForSelector('.settings-drawer');
    // Failed IPC leaves controls usable and reports the error visibly.
    await page.evaluate(() => {window.__chromeReject=true;});
    await page.click(control('toggle_maximize'));
    await page.waitForSelector('.linger-windows-chrome-error:not([hidden])');
    await page.evaluate(() => {window.__chromeReject=false;});
    await page.click(control('toggle_maximize'));
    await page.waitForFunction(() => document.querySelector('.linger-windows-controls').dataset.maximized === 'false');
    // A live policy transition locks the current UI in place.
    await page.evaluate(() => {
      window.__previousShell = document.querySelector('.linger-client-picker__trigger');
      window.__setActivation({activated:false,status:'inactive'});
    });
    const activationInput = '.linger-activation-lock input[placeholder="激活码"]';
    await page.waitForSelector(activationInput, {visible:true});
    assert.equal(await page.evaluate(() => !!window.__previousShell.closest('[inert]')),true);
    assert.equal((await page.$$('.linger-windows-controls')).length,1);
    await page.type(activationInput,'fixture-invalid');
    await page.click('.linger-activation-lock button[type="submit"]');
    await page.waitForFunction(() => document.querySelector('.linger-activation-lock').innerText.includes('激活码无效'));
    await page.evaluate(() => window.__setActivation({activated:true,status:'not_required'}));
    await page.waitForSelector('.linger-activation-lock', {hidden:true});
    assert.equal(await page.evaluate(() => window.__previousShell === document.querySelector('.linger-client-picker__trigger') &&
      !window.__previousShell.closest('[inert]')),true);
    await page.evaluate(() => window.__setActivation({activated:false,status:'inactive'}));
    await page.waitForSelector(activationInput, {visible:true});
    await page.type(activationInput,'fixture-valid');
    await page.click('.linger-activation-lock button[type="submit"]');
    await page.waitForSelector('.linger-activation-lock', {hidden:true});
    assert.equal(await page.evaluate(() => window.__previousShell.isConnected),true);

    // A device with no policy yet can retry without restarting the page.
    await page.evaluate(() => sessionStorage.setItem('chrome-policy-unavailable','true'));
    await page.reload({waitUntil:'networkidle2'});
    await page.waitForSelector('.linger-activation-retry', {visible:true});
    assert.equal(await page.$('input[placeholder="激活码"]'),null);
    await page.click('.linger-activation-retry');
    await page.waitForSelector('.linger-client-picker__trigger', {visible:true});
    await page.evaluate(() => sessionStorage.removeItem('chrome-policy-unavailable'));

    // Activation has its own draggable fallback; reload must not duplicate controls.
    await page.evaluate(() => sessionStorage.setItem('chrome-inactive','true'));
    await page.reload({waitUntil:'networkidle2'});
    await page.waitForSelector('.linger-ui-access-gate, .linger-windows-fallback:not([hidden]), input[placeholder="激活码"]');
    assert.equal(await page.$('.linger-client-picker__trigger'),null);
    assert.equal((await page.$$('.linger-windows-controls')).length,1);
    await page.screenshot({path:path.join(output,'activation.png')});
    await page.$eval('.linger-ui-titlebar,.linger-windows-fallback:not([hidden])',el=>el.dispatchEvent(new MouseEvent('mousedown',{button:0,detail:1,bubbles:true})));
    assert.ok(await page.evaluate(()=>window.__calls.some(([cmd])=>cmd==='plugin:window|start_dragging')));
    await page.evaluate(() => {sessionStorage.removeItem('chrome-inactive');sessionStorage.setItem('chrome-platform','macos');});
    await page.reload({waitUntil:'networkidle2'});
    await page.waitForSelector('.linger-ui-titlebar');
    assert.equal(await page.$('.linger-windows-controls'),null);
    assert.equal(await page.$eval('.linger-ui-titlebar',el=>el.getBoundingClientRect().height),36);
    await page.evaluate(() => window.dispatchEvent(new CustomEvent('linger:open-settings')));
    await page.waitForSelector('.settings-drawer');
    assert.equal(await page.$eval('.settings-drawer',el=>el.getBoundingClientRect().top),0,
      'Windows settings inset must not change the macOS drawer');
    assert.deepEqual(errors,[]);
    assert.equal(await page.evaluate(()=>window.__calls.some(([cmd])=>/submit_reply|send_reply/.test(cmd))),false);
    console.log('PASS: '+cases+' titlebar layouts; 16 settings layouts; separate close hit areas; settings close preserves window; window commands/keyboard/state; blank drag/double press; IPC failure; activation/reload; live activation changes and network retry; Mac regression.');
  } catch(error) {
    if(page) {
      await page.screenshot({path:path.join(output,'failure.png')}).catch(()=>{});
      console.error(await page.evaluate(()=>({text:document.body.innerText.slice(0,500),
        activation:window.__responses.get_activation_status,calls:window.__calls.slice(-8)})).catch(()=>null));
    }
    throw error;
  } finally {
    if(browser) await browser.close();
    server.closeAllConnections();
    await new Promise(resolve=>server.close(resolve));
  }
})().catch(error=>{console.error(error);process.exitCode=1;});
