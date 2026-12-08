'use strict';
const fs = require('node:fs'), path = require('node:path'), vm = require('node:vm'), assert = require('node:assert/strict');
const root = path.join(__dirname, '..');
const context = vm.createContext({});
vm.runInContext(fs.readFileSync(path.join(root, 'frontend/assets/linger-chatgpt-mirror.js'), 'utf8'), context);
const api = context.lingerChatgptMirror;
const command = (id, script, status = 'completed', exitCode = 0, output = '') => ({
  bubbleId: 'codex-item-' + id, kind: 'tool', label: 'run_terminal_command_v2', status,
  detail: script, expandable: true, createdAt: new Date().toISOString(),
  facet: {type: 'chatgpt', activity: 'command', command: script, exitCode, outputEmpty: !output.trim()},
});
const success = command('ok', 'node --version');
assert.equal(api.commandOutcome(success).label, '命令成功 · 退出码 0');
const failure = command('bad', 'node missing.cjs', 'error', 1, 'Cannot find module missing.cjs');
const noMatch = command('no-match', 'rg -n "missing|absent" src', 'error', 1);
const title = (steps, hold) => api.title(api.entries(steps)[0], hold);
assert.equal(title([success, failure]), '运行了 2 条命令 · 1 条成功 · 1 条未成功');
assert.equal(title([failure]), '命令未成功 · 退出码 1');
assert.equal(title([noMatch]), '搜索无匹配 · 退出码 1');
assert.equal(noMatch.status, 'error', 'Presentation must preserve the raw client status');
for (const script of ['rg x .; node bad.cjs', 'rg x . | node bad.cjs', 'rg x . && false',
  'rg x .\nfalse', 'rg "$(node bad.cjs)" .', 'rg x . > result.txt', 'rg "unterminated']) {
  assert.equal(api.commandOutcome(command('compound', script, 'error', 1)).kind, 'error', script);
}
assert.equal(api.commandOutcome(command('io-error', 'rg x missing-file', 'error', 2, 'No such file')).kind, 'error');
assert.equal(api.commandOutcome(command('stderr', 'rg x .', 'error', 1, 'ParserError')).kind, 'error');
const unknown = command('old', 'rg x .', 'error', 1); delete unknown.facet.outputEmpty;
assert.equal(api.commandOutcome(unknown).kind, 'error', 'Missing output evidence cannot prove no matches');
assert.equal(api.commandOutcome(unknown, {kind: 'term', command: 'rg x .', output: '', exitCode: 1}).kind, 'no-match');
assert.equal(api.commandOutcome({facet: {command: 'false'}}, {kind: 'term', output: '', exitCode: 7}).kind, 'error');
const running = command('running', 'node slow.cjs', 'loading', null);
assert.equal(title([failure, running]), '正在运行 node slow.cjs · 1 条未成功');
assert.equal(title([running], true), '命令未完成');
const stopped = command('stopped', 'node slow.cjs', 'cancelled', null);
assert.equal(title([success, stopped]), '运行了 2 条命令 · 1 条成功 · 1 条已停止');
assert.equal(title([success]), '运行了命令');
const cp = require('node:child_process'), os = require('node:os');
const searchDirectory = fs.mkdtempSync(path.join(os.tmpdir(), 'linger-command-status-'));
const searchFile = path.join(searchDirectory, 'sample.txt');
try {
  fs.writeFileSync(searchFile, 'existing text\n');
  for (const [file, code, kind] of [[searchFile, 1, 'no-match'], [path.join(searchDirectory, 'missing.txt'), 2, 'error']]) {
    const result = cp.spawnSync('rg', ['--no-config', '--fixed-strings', 'absent-needle', file], {encoding:'utf8', windowsHide:true, timeout:5000});
    assert.equal(result.status, code, result.error?.message);
    assert.equal(api.commandOutcome(command('real-rg', 'rg absent-needle "' + file + '"', 'error', result.status, result.stdout + result.stderr)).kind, kind);
  }
} finally { fs.unlinkSync(searchFile); fs.rmdirSync(searchDirectory); }
console.log('PASS: command outcomes distinguish partial failures, no matches, real errors, running and stopped commands without rewriting source status.');

if (process.argv.includes('--unit')) process.exit(0);
const spawn = cp.spawn;
cp.spawn = (command, args, options) => spawn(command, args, { ...options, windowsHide: true });
require('node:module').syncBuiltinESMExports();
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const desktopFixture = fs.readFileSync(path.join(__dirname, 'chatgpt-scroll-smoke.cjs'), 'utf8');
const fixture = desktopFixture.replace("if(cmd==='mirror_subscribe'||cmd==='mirror_get')return", `
    if(cmd==='mirror_subscribe') await new Promise(resolve=>{ window.__releaseLiveSubscription=resolve; });
    if(cmd==='mirror_subscribe'||cmd==='mirror_get')return`);
assert.notEqual(fixture, desktopFixture, 'The fixture must hold its live subscription');
const {server} = new Function('require', '__dirname', fixture.slice(0, fixture.indexOf('(async () =>')) + '\nreturn {server};')(require, __dirname);
(async () => {
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const browser = await puppeteer.launch({executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless: true});
  try {
    const page = await browser.newPage(), errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.setViewport({width: 1280, height: 900});
    await page.goto('http://127.0.0.1:' + server.address().port, {waitUntil: 'networkidle2'});
    await page.waitForFunction(() => window.__releaseLiveSubscription && window.__calls.some(([cmd]) => cmd === 'mirror_archive'));
    await page.evaluate(steps => {
      const invoke = window.__TAURI_INTERNALS__.invoke;
      window.__TAURI_INTERNALS__.invoke = async (cmd, q) => {
        if (cmd !== 'mirror_archive') return invoke(cmd, q);
        if (q.kind === 'native') {
          if (window.__archiveOffline) {
            window.__archiveFailures = (window.__archiveFailures || 0) + 1;
            throw Error('fixture desktop archive unavailable');
          }
          return {steps: steps.map((s, sequence) => ({...s, sequence, revision: 'status-v1'})), totalSteps: steps.length, cursor: 1};
        }
        const s = steps.find(s => s.bubbleId === q.bubbleId);
        const output = s.facet.outputEmpty ? '' : 'Cannot find module missing.cjs';
        const text = s.facet.command + '\n\n' + output;
        return {text, revision: 'status-v1', nextOffset: Array.from(text).length, totalChars: Array.from(text).length, done: true,
          terminal: {commandStart: 0, commandChars: s.facet.command.length, outputStart: s.facet.command.length + 2,
            outputChars: output.length, exitCode: s.facet.exitCode}};
      };
      window.__mirror.steps = steps; window.__mirror.order = steps.map(s => s.bubbleId); window.__mirror.totalSteps = steps.length; window.__emitMirror();
    }, [success, failure, noMatch]);
    const rootSelector = '.linger-ui-mirror-live--chatgpt';
    await page.waitForFunction(() => document.querySelector('.linger-ui-chatgpt-activity__head')?.textContent.includes('1 条未成功'));
    await page.evaluate(() => {
      window.__releaseLiveSubscription();
      window.__archiveOffline = true;
      window.__emitMirror();
    });
    const syncNotice = rootSelector + ' .linger-ui-mirror__notice[role="status"]';
    await page.waitForFunction(selector => window.__archiveFailures >= 2 &&
      document.querySelector(selector)?.textContent === '执行记录暂未同步', {}, syncNotice);
    assert.equal(await page.$(syncNotice + ' button, ' + rootSelector + ' .linger-ui-mirror__retry'), null);
    assert.ok(await page.$eval(rootSelector, node => node.textContent.includes('1 条未成功')));
    await page.evaluate(() => { window.__archiveOffline = false; });
    await page.waitForFunction(selector => !document.querySelector(selector), {}, syncNotice);
    assert.equal(await page.$eval(rootSelector + ' .linger-ui-chatgpt-activity__head', node => node.getAttribute('aria-expanded')), 'false');
    await page.$eval(rootSelector + ' .linger-ui-chatgpt-activity__head', node => node.click());
    try {
      await page.waitForFunction(() => document.querySelector('.linger-ui-mirror-live--chatgpt')?.textContent.includes('Cannot find module missing.cjs'));
    } catch (error) {
      console.error(await page.$eval(rootSelector, node => ({text:node.textContent,html:node.innerHTML.slice(0,1800)})), errors);
      throw error;
    }
    const text = await page.$eval(rootSelector, node => node.textContent);
    assert.ok(text.includes('命令未成功 · 退出码 1') && text.includes('搜索无匹配 · 退出码 1'));
    assert.ok(text.includes('node missing.cjs') && text.includes('rg -n "missing|absent" src'));
    const outputDirectory = path.join(root, '.linger-recon/mirror-command-status-20261104');
    fs.mkdirSync(outputDirectory, {recursive: true});
    await (await page.$(rootSelector)).screenshot({path: path.join(outputDirectory, 'desktop-status.png')});
    const phone = await browser.newPage();
    phone.on('pageerror', error => errors.push(error.message));
    await phone.setContent('<html><head><meta name="viewport" content="width=device-width, initial-scale=1"></head><body><main id="phone"></main></body></html>');
    await phone.addStyleTag({path: path.join(root, 'frontend/assets/linger-format.css')});
    await phone.addStyleTag({content: 'body{margin:0;font:14px system-ui;background:#f4f6fa;color:#243048}main{box-sizing:border-box;padding:16px;max-width:100%;min-width:0}summary{overflow-wrap:anywhere}details{margin-bottom:16px}'});
    await phone.addScriptTag({path: path.join(root, 'frontend/assets/linger-chatgpt-mirror.js')});
    await phone.addScriptTag({path: path.join(root, 'frontend/assets/linger-format.js')});
    for (const width of [1280, 390]) {
      await phone.setViewport({width, height: 900});
      const result = await phone.evaluate(steps => {
        const host = document.querySelector('#phone'); host.replaceChildren();
        for (const step of steps) {const row=window.lingerFormat.renderStep(step);row.open=true;host.append(row);}
        return {text: host.textContent, overflow: host.scrollWidth > host.clientWidth + 1};
      }, [failure, noMatch]);
      assert.ok(result.text.includes('命令未成功 · 退出码 1') && result.text.includes('搜索无匹配 · 退出码 1'));
      assert.equal(result.overflow, false, 'Shared command renderer fits ' + width + 'px');
    }
    await phone.screenshot({path: path.join(outputDirectory, 'phone-status.png'), fullPage: true});
    assert.deepEqual(errors, []);
    console.log('PASS: shipped desktop command group and shared phone renderer show precise failures/no matches at 1280px and 390px; no page errors.');
  } finally { await browser.close(); server.close(); server.closeAllConnections(); }
})().catch(error => { console.error(error.stack); server.close(); server.closeAllConnections(); process.exitCode = 1; });
