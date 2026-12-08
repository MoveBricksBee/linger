// Real shipped Vue UI, isolated browser and stubbed IPC; never touches ChatGPT.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
process.env.TEMP ||= os.tmpdir();
const puppeteer = require(process.env.LINGER_PUPPETEER_MODULE || path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
let fixture = fs.readFileSync(path.join(__dirname, 'chatgpt-scroll-smoke.cjs'), 'utf8');
fixture = fixture.replace(/^const puppeteer = require\([^\r\n]+\);\r?\n/m, '');
fixture = fixture.replace('const stub = `', `
responses.linger_chatgpt_environment_status = { connected:false, running:true, installed:true, restartRequired:true, canRepair:true, message:'当前环境未连接' };
responses.linger_chatgpt_environment_repair = { connected:true, running:true, installed:true, restartRequired:false, canRepair:false, message:'ChatGPT 已连接' };
responses.linger_chatgpt_environment_confirm = false;
const stub = \``);
// Additional scenarios use the same shipped header with isolated IPC responses.
const scenarioCode = `
const scenario = sessionStorage.getItem('environment-scenario');
if (scenario) {
  localStorage.setItem('linger:client-engine', 'cursor');
  const data = window.__responses.get_state;
  data.sessions = [{id:'cursor-fixture',platform:'cursor',workspace:'C:/projects/env',title:'Environment fixture',messages:[]}];
  data.activeSessionId = 'cursor-fixture';
  data.rulesStatus = {status:'missing',workspace:'C:/projects/env'};
  data.bridgeConnected = false;
  for (const name of ['check_mcp_session_patch_installed','auto_chat_hook_status','auto_chat_hook_check','linger_hook_get_status','linger_hook_check_status'])
    window.__responses[name] = {installed:true,needsReinstall:false};
  window.__responses.diagnose_mcp_bridge = {diskOk:false,stdioOk:false};
  const original = window.__TAURI_INTERNALS__.invoke;
  window.__TAURI_INTERNALS__.invoke = async (cmd,args) => {
    if (cmd === 'diagnose_and_retry_mcp_bridge') {
      window.__calls.push([cmd,args]);
      await new Promise(resolve => { window.__finishEnvironmentRecovery = resolve; });
      if (scenario === 'cursor-fail') throw Error('fixture directory is read-only');
      window.__responses.diagnose_mcp_bridge = {diskOk:true,stdioOk:true};
      return {diagnosis:window.__responses.diagnose_mcp_bridge};
    }
    if (cmd === 'write_rules') {
      window.__calls.push([cmd,args]);
      data.rulesStatus = {status:'ok',workspace:'C:/projects/env'};
      window.__emitState();
      return 'C:/projects/env/.cursor/rules/linger.mdc';
    }
    return original(cmd,args);
  };
}
// Polling and explicit refresh read the same backend cache. Keep those two
// fixture paths consistent even when screenshots or a busy host delay a step.
const quotaInvoke = window.__TAURI_INTERNALS__.invoke;
window.__TAURI_INTERNALS__.invoke = async (cmd, args) => {
  const result = await quotaInvoke(cmd, args);
  if (cmd === 'linger_chatgpt_quota_refresh') window.__responses.linger_account_quota = result;
  return result;
};
`;
fixture = fixture.replace(/};`;\r?\nconst server/, '};\n' + scenarioCode + '`;\nconst server');
const {server} = new Function('require', '__dirname', 'puppeteer', fixture.slice(0, fixture.indexOf('(async () =>')) + '\nreturn {server};')(require, __dirname, puppeteer);
(async () => {
  let browser;
  try {
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    browser = await puppeteer.launch({ executablePath: process.env.LINGER_BROWSER_EXECUTABLE ||
      (process.platform === 'darwin' ? '/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge' : 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe'), headless:true });
    const page = await browser.newPage(), errors = [];
    page.on('pageerror', e => errors.push(e.message));
    await page.setViewport({width:1440,height:960});
    await page.goto('http://127.0.0.1:' + server.address().port, {waitUntil:'networkidle2'});
    const row = '[data-environment-id="chatgpt-connection"]';
    await page.waitForSelector('.linger-env-status', {timeout:10000}).catch(async error => {
      console.error({errors, state:await page.evaluate(() => ({engine:localStorage.getItem('linger:client-engine'), calls:window.__calls?.filter(([cmd]) => cmd.includes('environment')), text:document.body.innerText.slice(0,400)}))});
      throw error;
    });
    await page.hover('.linger-env-status');
    await page.waitForFunction(selector => document.querySelector(selector)?.textContent.includes('重启并修复'), {}, row);
    assert.match(await page.$eval(row, el => el.textContent), /需要重启以恢复连接/);
    const output = path.join(os.tmpdir(), 'linger-environment-ui');
    fs.mkdirSync(output,{recursive:true});
    await page.screenshot({path:path.join(output,'disconnected.png')});
    // Reproduce native WKWebView's lack of browser dialogs. The header must
    // request a Tauri-native confirmation through IPC instead.
    await page.evaluate(() => { window.confirm = () => { throw Error('Browser confirm is unavailable'); }; });
    await page.click(row);
    await page.waitForFunction(() => !document.querySelector('[data-environment-id="chatgpt-connection"]').disabled);
    assert.equal(await page.evaluate(() => window.__calls.filter(([cmd]) => cmd === 'linger_chatgpt_environment_repair').length), 0);
    assert.equal(await page.evaluate(() => window.__calls.filter(([cmd]) => cmd === 'linger_chatgpt_environment_confirm').length), 1);
    await page.evaluate(() => {
      window.__responses.linger_chatgpt_environment_confirm = true;
      const original = window.__TAURI_INTERNALS__.invoke;
      window.__TAURI_INTERNALS__.invoke = (cmd,args) => {
        if (cmd === 'linger_chatgpt_environment_repair') window.__responses.linger_chatgpt_environment_status = window.__responses.linger_chatgpt_environment_repair;
        return original(cmd,args);
      };
    });
    await page.hover('.linger-env-status');
    await page.waitForSelector(row, {visible:true});
    await page.click(row);
    await page.waitForFunction(() => !document.querySelector('.linger-env-status'));
    assert.equal(await page.evaluate(() => window.__calls.filter(([cmd]) => cmd === 'linger_chatgpt_environment_repair').length), 1);
    await page.screenshot({path:path.join(output,'connected.png')});
    await page.evaluate(() => {
      window.__responses.get_state.sessions[0].chatgptTransport = 'silent';
      window.__responses.linger_chatgpt_environment_status = { connected:false, running:true, installed:true, restartRequired:true, canRepair:true };
      window.__emitState();
    });
    await new Promise(resolve => setTimeout(resolve, 100));
    await page.evaluate(() => { window.__calls.length = 0; window.dispatchEvent(new Event('focus')); });
    await new Promise(resolve => setTimeout(resolve, 100));
    assert.equal(await page.evaluate(() => window.__calls.filter(([cmd]) => cmd === 'linger_chatgpt_environment_status').length), 0, 'silent sessions never probe desktop CDP');
    assert.equal(await page.$('.linger-env-status'), null);
    // Quota failures still matter in silent mode and share the ring's snapshot.
    await page.evaluate(() => {
      const quota = {chatgpt:{error:'ChatGPT 主窗口调试连接未就绪'}};
      window.__responses.linger_account_quota = quota;
      window.__lingerUpdateQuota(quota);
    });
    const quotaRow = '[data-environment-id="chatgpt-quota"]';
    await page.waitForSelector('.linger-env-status');
    await page.hover('.linger-env-status');
    await page.waitForSelector(quotaRow, {visible:true});
    assert.equal(await page.$eval(quotaRow, el => {
      const rect = el.getBoundingClientRect();
      return rect.left >= 0 && rect.right <= innerWidth;
    }), true, 'environment rows stay within the desktop window');
    assert.match(await page.$eval(quotaRow, el => el.title), /主窗口调试连接未就绪/);
    assert.equal(await page.$(row), null, 'silent mode hides the automatic desktop connection row');
    await page.evaluate(() => window.dispatchEvent(new Event('focus')));
    await new Promise(resolve => setTimeout(resolve, 100));
    assert.equal(await page.evaluate(() => window.__calls.filter(([cmd]) => cmd === 'linger_chatgpt_environment_status').length), 0);
    assert.match(await page.$eval(quotaRow, el => el.textContent), /修复/);
    await page.screenshot({path:path.join(output,'silent-quota-failed.png')});
    await page.evaluate(() => {
      window.__responses.linger_chatgpt_quota_refresh = {chatgpt:{error:'ChatGPT 未登录，请在官方客户端登录'}};
    });
    await page.hover('.linger-env-status');
    await page.click(quotaRow);
    await page.waitForFunction(selector => document.querySelector(selector)?.title.includes('未登录') && !document.querySelector(selector).disabled, {}, quotaRow);
    assert.equal(await page.evaluate(() => window.__calls.filter(([cmd]) => cmd === 'linger_chatgpt_environment_status').length), 0, 'login repair never restarts ChatGPT');
    await page.evaluate(() => {
      window.__responses.linger_chatgpt_quota_refresh = {chatgpt:{primary:{usedPercent:20},updatedAt:Date.now(),error:null}};
    });
    await page.hover('.linger-env-status');
    await page.click(quotaRow);
    await page.waitForFunction(() => !document.querySelector('.linger-env-status'));
    assert.equal(await page.evaluate(() => window.__calls.filter(([cmd]) => cmd === 'linger_chatgpt_quota_refresh').length), 2);
    assert.equal(await page.$eval('.linger-quota__summary', el => el.textContent), '剩余 80%', 'repair updates the quota ring');
    await page.evaluate(() => localStorage.setItem('linger:client-engine','cursor'));
    await page.reload({waitUntil:'networkidle2'});
    assert.equal(await page.$(row), null, 'ChatGPT status must not appear in Cursor mode');
    for (const scenario of ['cursor-recover','cursor-fail']) {
      await page.evaluate(scenario => sessionStorage.setItem('environment-scenario',scenario), scenario);
      await page.reload({waitUntil:'networkidle2'});
      await page.waitForFunction(() => typeof window.__finishEnvironmentRecovery === 'function');
      assert.equal(await page.$('[data-environment-id="mcp"]'), null, 'first automatic recovery stays hidden');
      await page.evaluate(() => window.__finishEnvironmentRecovery());
      if (scenario === 'cursor-fail') {
        await page.waitForSelector('[data-environment-id="mcp"]');
        assert.match(await page.$eval('[data-environment-id="mcp"]',el => el.title), /read-only/);
        await page.evaluate(() => window.dispatchEvent(new Event('focus')));
        await new Promise(resolve => setTimeout(resolve, 600));
      } else {
        await page.waitForFunction(() => window.__calls.some(([cmd]) => cmd === 'write_rules'));
        await new Promise(resolve => setTimeout(resolve, 100));
        assert.equal(await page.$('.linger-env-status'), null, 'healthy and auto-recovered rows stay hidden');
      }
      assert.equal(await page.evaluate(() => window.__calls.filter(([cmd]) => cmd === 'diagnose_and_retry_mcp_bridge').length), 1);
      assert.equal(await page.$('[data-environment-id="bridge"]'), null, 'no global socket prerequisite');
    }
    assert.deepEqual(errors, []);
    console.log('Environment UI: exception visibility, restart cancellation/confirmation, silent isolation, Cursor automatic repair and failed recovery passed. Screenshots: ' + output);
  } finally { if(browser) await browser.close(); server.close(); }
})().catch(error => {console.error(error);process.exitCode=1;});
