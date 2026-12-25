// Real shipped Vue UI, isolated browser and stubbed IPC; never touches Antigravity.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
process.env.TEMP ||= os.tmpdir();
const puppeteer = require(process.env.LINGER_PUPPETEER_MODULE || path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));

let fixture = fs.readFileSync(path.join(__dirname, 'chatgpt-scroll-smoke.cjs'), 'utf8');
fixture = fixture.replace(/^const puppeteer = require\([^\r\n]+\);\r?\n/m, '');
fixture = fixture.replace('const stub = `', `
responses.linger_chatgpt_environment_status = { connected:true, running:true, installed:true, restartRequired:false, canRepair:false, message:'ChatGPT 已连接' };
responses.linger_antigravity_environment_status = { connected:false, running:true, installed:true, restartRequired:true, canRepair:true, message:'Antigravity 已在运行但未启用本机调试连接，点击「重启并修复」即可自动恢复' };
responses.linger_antigravity_environment_repair = { connected:true, running:true, installed:true, restartRequired:false, canRepair:false, message:'Antigravity 已连接' };
responses.linger_antigravity_environment_confirm = false;
responses.linger_account_quota = { antigravity: { ok:false, engine:'antigravity', active:false, error:'Antigravity 本机连接不可用，请在顶部环境检测中修复连接后重试。' } };
responses.linger_antigravity_quota_refresh = { antigravity: { ok:true, engine:'antigravity', active:true, usedPercent:30, updatedAt:Date.now(), usageGroups:[{ label:'Gemini Models', buckets:[{ label:'周额度', usedPercent:30 }] }] } };
const stub = \``);

const scenarioCode = `
const scenario = sessionStorage.getItem('antigravity-env-scenario') || 'restart-needed';
if (scenario === 'cursor-isolation') {
  localStorage.setItem('linger:client-engine', 'cursor');
} else if (scenario.startsWith('provider-')) {
  const engine = scenario.slice('provider-'.length);
  localStorage.setItem('linger:client-engine', engine);
  window.__responses.get_state.sessions = [{id:engine+'-fixture',platform:engine,workspace:'/tmp/provider-fixture',title:'Provider fixture',messages:[]}];
  window.__responses.get_state.activeSessionId = engine+'-fixture';
  window.__responses.linger_account_quota = {
    error:'Cursor quota fixture',grokError:'Grok quota fixture',botError:'Grok Bot quota fixture',
    kiro:{error:'Kiro quota fixture'},antigravity:{ok:true,updatedAt:Date.now(),usedPercent:20}
  };
} else {
  localStorage.setItem('linger:client-engine', 'antigravity');
  window.__responses.get_state.sessions = [{ id:'antigravity-fixture', platform:'antigravity', workspace:'/tmp/antigravity-fixture', title:'Antigravity fixture', messages:[] }];
  window.__responses.get_state.activeSessionId = 'antigravity-fixture';
}
if (scenario === 'cold-start') {
  window.__responses.linger_antigravity_environment_status = { connected:false, running:false, installed:true, restartRequired:false, canRepair:true, message:'当前环境未连接' };
}
const baseInvoke = window.__TAURI_INTERNALS__.invoke;
window.__TAURI_INTERNALS__.invoke = async (cmd, args) => {
  if (cmd === 'linger_antigravity_quota_refresh' && window.__quotaDelay) {
    await new Promise(resolve => setTimeout(resolve, window.__quotaDelay));
  }
  if (cmd === 'linger_antigravity_environment_repair') {
    window.__responses.linger_antigravity_environment_status = window.__responses.linger_antigravity_environment_repair;
  }
  const result = await baseInvoke(cmd, args);
  if (cmd === 'linger_antigravity_quota_refresh') {
    window.__responses.linger_account_quota = result;
  }
  return result;
};
`;
fixture = fixture.replace(/};`;\r?\nconst server/, '};\n' + scenarioCode + '`;\nconst server');

const { server } = new Function('require', '__dirname', 'puppeteer', fixture.slice(0, fixture.indexOf('(async () =>')) + '\nreturn {server};')(require, __dirname, puppeteer);

function browserExecutable() {
  if (process.env.LINGER_BROWSER_EXECUTABLE) return process.env.LINGER_BROWSER_EXECUTABLE;
  const candidates = process.platform === 'darwin'
    ? [
        '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
        '/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge',
        '/Applications/Chromium.app/Contents/MacOS/Chromium',
      ]
    : ['C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', 'C:/Program Files/Google/Chrome/Application/chrome.exe'];
  return candidates.find(p => fs.existsSync(p)) || candidates[0];
}

(async () => {
  let browser;
  try {
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    browser = await puppeteer.launch({ executablePath: browserExecutable(), headless: true });
    const page = await browser.newPage(), errors = [];
    page.on('pageerror', e => errors.push(e.message));
    await page.setViewport({ width: 1440, height: 960 });
    await page.goto('http://127.0.0.1:' + server.address().port, { waitUntil: 'networkidle2' });

    const connRow = '[data-environment-id="antigravity-connection"]';
    const quotaRow = '[data-environment-id="antigravity-quota"]';

    // 1. Disconnected running Antigravity: unified into single env issue, no red error on quota pill.
    await page.waitForSelector('.linger-env-status', { timeout: 10000 });
    await page.waitForSelector('.linger-quota__btn');
    assert.equal(await page.$eval('.linger-env-status__btn', el => el.textContent.trim()), '需处理 · 1', 'connection error must not duplicate quota row');
    assert.equal(await page.$eval('.linger-quota', el => el.classList.contains('linger-quota--error')), false, 'quota ring stays neutral while env check owns the error');
    assert.equal(await page.$('.linger-quota__err'), null, 'quota popover must not display raw red connection error');
    assert.match(await page.$eval('.linger-quota__pop', el => el.textContent), /环境检测/);

    await page.hover('.linger-env-status');
    await page.waitForFunction(selector => document.querySelector(selector)?.textContent.includes('重启并修复'), {}, connRow);
    assert.match(await page.$eval(connRow, el => el.textContent), /需要重启以恢复连接/);
    assert.equal(await page.$(quotaRow), null, 'quota row stays hidden while connection row owns the failure');
    assert.equal(await page.$eval(connRow, el => {
      const rect = el.getBoundingClientRect();
      return rect.left >= 0 && rect.right <= innerWidth;
    }), true, 'environment row stays within window bounds');

    // 2. Native confirmation cancelled: never uses browser confirm, never restarts.
    await page.evaluate(() => { window.confirm = () => { throw Error('Browser confirm is unavailable'); }; });
    await page.click(connRow);
    await page.waitForFunction(selector => !document.querySelector(selector)?.disabled, {}, connRow);
    assert.equal(await page.evaluate(() => window.__calls.filter(([cmd]) => cmd === 'linger_antigravity_environment_confirm').length), 1);
    assert.equal(await page.evaluate(() => window.__calls.filter(([cmd]) => cmd === 'linger_antigravity_environment_repair').length), 0);

    // 3. Confirmed restart: repairs connection, refreshes quota, hides env badge, updates quota ring.
    await page.evaluate(() => { window.__responses.linger_antigravity_environment_confirm = true; });
    await page.hover('.linger-env-status');
    await page.waitForSelector(connRow, { visible: true });
    await page.click(connRow);
    await page.waitForFunction(() => !document.querySelector('.linger-env-status'));
    await page.waitForFunction(() => document.querySelector('.linger-quota__summary')?.textContent === '剩余 70%');
    assert.equal(await page.evaluate(() => window.__calls.filter(([cmd]) => cmd === 'linger_antigravity_environment_repair').length), 1);
    assert.equal(await page.evaluate(() => window.__calls.filter(([cmd]) => cmd === 'linger_antigravity_quota_refresh').length) >= 1, true);

    // 4. Non-connection quota error while connected appears as antigravity-quota and repairs without restart.
    await page.evaluate(() => {
      const broken = { antigravity: { ok: false, engine: 'antigravity', active: false, error: 'Antigravity 读取共享额度失败：未登录' } };
      window.__responses.linger_account_quota = broken;
      window.__responses.linger_antigravity_quota_refresh = { antigravity: { ok: true, engine: 'antigravity', active: true, usedPercent: 15, updatedAt: Date.now(), usageGroups: [{ label: 'Gemini Models', buckets: [{ label: '周额度', usedPercent: 15 }] }] } };
      window.__lingerUpdateQuota(broken);
    });
    await page.waitForSelector('.linger-env-status');
    await page.hover('.linger-env-status');
    await page.waitForSelector(quotaRow, { visible: true });
    assert.match(await page.$eval(quotaRow, el => el.title), /未登录/);
    const repairsBefore = await page.evaluate(() => window.__calls.filter(([cmd]) => cmd === 'linger_antigravity_environment_repair').length);
    assert.equal(await page.$eval(quotaRow, el => !!el.closest('[data-tauri-no-drag-region]')), true);
    await page.evaluate(() => { window.__quotaDelay = 500; });
    await page.click(quotaRow + ' .linger-env-status__fix');
    await page.waitForSelector(quotaRow + '[aria-busy="true"]');
    assert.match(await page.$eval(quotaRow, el => el.textContent), /正在修复额度/);
    await page.waitForFunction(() => !document.querySelector('.linger-env-status'));
    await page.evaluate(() => { window.__quotaDelay = 0; });
    await page.waitForFunction(() => document.querySelector('.linger-quota__summary')?.textContent === '剩余 85%');
    assert.equal(await page.evaluate(() => window.__calls.filter(([cmd]) => cmd === 'linger_antigravity_environment_repair').length), repairsBefore, 'quota recovery must not restart when connected');

    // 5. Cold start (not running) auto-repairs silently without confirmation and never shows env badge.
    await page.evaluate(() => { sessionStorage.setItem('antigravity-env-scenario', 'cold-start'); });
    await page.reload({ waitUntil: 'networkidle2' });
    await page.waitForFunction(() => window.__calls.some(([cmd]) => cmd === 'linger_antigravity_environment_repair'));
    await page.waitForFunction(() => document.querySelector('.linger-quota__summary')?.textContent === '剩余 70%');
    assert.equal(await page.$('.linger-env-status'), null, 'cold-start auto-repair succeeds silently');
    assert.equal(await page.evaluate(() => window.__calls.filter(([cmd]) => cmd === 'linger_antigravity_environment_confirm').length), 0, 'cold-start must not prompt for restart');
    assert.equal(await page.evaluate(() => window.__calls.find(([cmd]) => cmd === 'linger_antigravity_environment_repair')[1].confirmRestart), false);

    // 6. Client isolation: switching to cursor stops probing antigravity.
    await page.evaluate(() => {
      sessionStorage.setItem('antigravity-env-scenario', 'cursor-isolation');
    });
    await page.reload({ waitUntil: 'networkidle2' });
    assert.equal(await page.$(connRow), null);
    assert.equal(await page.$(quotaRow), null);
    assert.equal(await page.evaluate(() => window.__calls.filter(([cmd]) => cmd.startsWith('linger_antigravity_environment_')).length), 0, 'cursor mode never probes Antigravity environment');

    for (const [engine,label] of [['cursor','Cursor'],['grok','Grok CLI'],['grok-bot','Grok Bot'],['kiro','Kiro CLI']]) {
      await page.evaluate(engine => sessionStorage.setItem('antigravity-env-scenario','provider-'+engine),engine);
      await page.reload({waitUntil:'networkidle2'});
      await page.waitForSelector('.linger-env-status');
      await page.hover('.linger-env-status');
      const issue='[data-environment-id="provider-quota"]';
      await page.waitForSelector(issue,{visible:true});
      assert.match(await page.$eval(issue,el=>el.textContent),new RegExp(label+' 额度'));
      assert.equal(await page.$(issue+' .linger-env-status__fix'),null,'unsupported quota repair is not a fake button');
      assert.equal(await page.$(quotaRow),null);
      assert.ok(await page.$eval(issue,el=>!!el.closest('.linger-ui-titlebar')));
    }
    assert.deepEqual(errors, []);
    console.log('Antigravity environment UI: unified error badge, clean quota popover, native restart confirm/cancel, non-connection quota repair, silent cold-start and client isolation passed');
  } finally {
    if (browser) await browser.close();
    server.close();
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
