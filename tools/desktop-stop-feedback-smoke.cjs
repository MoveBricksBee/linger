// Exercise shipped PC composer feedback with isolated IPC; never stop a real chat.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path');
const puppeteer = require(process.env.LINGER_PUPPETEER_PATH||path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const fixture = fs.readFileSync(path.join(__dirname, 'chatgpt-scroll-smoke.cjs'), 'utf8').replace(/^const puppeteer = require\([^\n]+\);\r?\n/m, '');
const {server} = new Function('require', '__dirname', fixture.slice(0, fixture.indexOf('(async () =>')) + '\nreturn {server};')(require, __dirname);
const output = path.resolve(__dirname, '../.linger-recon/desktop-stop-feedback');
fs.mkdirSync(output, {recursive: true});
(async () => {
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  let browser;
  try {
    browser = await puppeteer.launch({executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless: true, args: ['--no-first-run', '--disable-gpu']});
    const page = await browser.newPage(), errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.setViewport({width: 1280, height: 820});
    await page.goto('http://127.0.0.1:' + server.address().port, {waitUntil: 'networkidle2'});
    const button = '.linger-ui-composer__send-inline', feedback = '.linger-ui-composer__stop-feedback';
    await page.waitForSelector(button + '[title="中断"]');
    await page.evaluate(() => {
      window.__feedbackFrames = [];
      new MutationObserver(() => {
        const el = document.querySelector('.linger-ui-composer__send-inline');
        if (el) __feedbackFrames.push({title:el.title, check:!!el.querySelector('.bx-check'), text:document.querySelector('.linger-ui-composer__stop-feedback')?.textContent});
      }).observe(document.querySelector('.linger-ui-composer__input-wrap'), {subtree:true, childList:true, attributes:true, characterData:true});
      const invoke = window.__TAURI_INTERNALS__.invoke;
      window.__TAURI_INTERNALS__.invoke = (cmd, args) => {
        if (cmd !== 'stop_session') return invoke(cmd, args);
        window.__calls.push([cmd, args]);
        return new Promise((resolve, reject) => {window.__finishStop = fail => {
          if (fail) reject(new Error('fixture stop failure'));
          else {window.__responses.get_state.waitSnapshot.sessionRuntimeStatuses = {}; window.__emitState(); resolve(null);}
        };});
      };
    });
    await page.click(button);
    await page.waitForSelector(button + '[title="正在中断…"][aria-busy="true"]');
    assert.equal(await page.$eval(button, el => el.disabled), false, 'Feedback preserves the original enabled state');
    assert.equal(await page.$eval(feedback, el => el.textContent), '正在中断…');
    await page.$eval(button, el => {el.click(); el.click();});
    assert.equal(await page.evaluate(() => __calls.filter(([cmd]) => cmd === 'stop_session').length), 1, 'Repeated clicks cannot submit another stop');
    await page.screenshot({path: path.join(output, 'pending.png')});
    await page.evaluate(() => window.__finishStop(false));
    await page.waitForFunction(() => __feedbackFrames.some(frame => frame.title === '已中断' && frame.check && frame.text === '已中断'));
    assert.ok(await page.evaluate(() => {
      const stop = __calls.findIndex(([cmd]) => cmd === 'stop_session');
      return __calls.slice(stop + 1).some(([cmd]) => cmd === 'get_state');
    }), 'Stop still refreshes the state through the original path');
    await page.screenshot({path: path.join(output, 'done.png')});
    await page.type('.linger-ui-composer__editable', 'send immediately');
    await page.waitForSelector(button + '[aria-label="发送"]:not(:disabled)');
    assert.equal(await page.$eval(button + ' .bx-arrow-to-top', el => !!el), true, 'Completion feedback never blocks the next draft');
    await page.$eval('.linger-ui-composer__editable', el => {el.textContent = ''; el.dispatchEvent(new InputEvent('input', {bubbles:true}));});
    await page.waitForFunction(sel => !document.querySelector(sel).textContent, {}, feedback);
    // Waiting with an empty draft uses the same stop path; a failure allows retry.
    await page.evaluate(() => {__responses.get_state.waitSnapshot.sessionRuntimeStatuses = {'chatgpt-scroll': {status: 'waitingUser'}}; __emitState();});
    await page.waitForSelector(button + '[title="中断"]:not(:disabled)');
    await page.click(button);
    await page.waitForSelector(button + '[title="正在中断…"]');
    await page.evaluate(() => __finishStop(true));
    await page.waitForSelector(button + '[title="中断"]:not(:disabled)');
    assert.equal(await page.$eval(feedback, el => el.textContent), '');
    await page.waitForSelector('.linger-notice[data-tone="error"]',{visible:true});
    assert.ok(await page.$eval('.linger-notice',el=>el.innerText.includes('fixture stop failure')), 'Failures automatically show a popup with their full reason');
    await page.click('.linger-notice-close');await page.waitForFunction(()=>!document.querySelector('.linger-notice'));
    await page.click(button);
    await page.waitForSelector(button + '[title="正在中断…"]');
    // In-flight feedback belongs to the session that requested the stop.
    await page.$eval('.linger-ui-sidebar__status-filter [role="radio"]', el => el.click());
    await page.evaluate(() => {
      __responses.get_state.sessions.push({id:'chatgpt-other', platform:'chatgpt', title:'Other', workspace:'C:/projects/scroll', workspace_source:'authoritative', messages:[{id:'other-message',role:'user',body:'Other conversation',ts:Date.now()}]});
      __responses.get_state.waitSnapshot.sessionRuntimeStatuses['chatgpt-other']={status:'waitingUser'};
      __emitState();
    });
    await page.waitForSelector('.linger-ui-sidebar__item[data-session-id="chatgpt-other"]', {timeout:5000});
    await page.click('.linger-ui-sidebar__item[data-session-id="chatgpt-other"]');
    await page.waitForFunction(sel => !document.querySelector(sel).textContent, {}, feedback);
    await page.evaluate(() => __finishStop(false));
    assert.equal(await page.$eval(feedback, el => el.textContent), '');
    await page.$eval('.linger-ui-sidebar__status-filter [role="radio"]', el => el.click());
    await page.click('.linger-ui-sidebar__item[data-session-id="chatgpt-scroll"]');
    await page.waitForFunction(sel => !document.querySelector(sel).textContent, {}, feedback);
    const editor = '.linger-ui-composer__editable';
    await page.type(editor, 'draft survives feedback');
    await page.waitForSelector(button + ':not(:disabled)');
    assert.equal(await page.$eval(editor, el => el.textContent), 'draft survives feedback');
    assert.deepEqual(errors, []);
    console.log('PASS: visual feedback, original stop/refresh path and click guard, immediate next draft, retry, session isolation and reset');
    console.log('Screenshots: ' + output);
  } catch(error) {
    if(browser){const pages=await browser.pages();const page=pages.at(-1);if(page)console.error('Stop feedback diagnostics',await page.evaluate(async()=>{const {t}=await import('/assets/sessionStore-CmvC1bsE.js?v=auto-reply-human-20261013');return{rows:[...document.querySelectorAll('[data-session-id]')].map(n=>[n.className,n.dataset.sessionId]),store:t().sessions.map(s=>({id:s.id,platform:s.platform,workspace:s.workspace})),sidebar:document.querySelector('.linger-ui-sidebar')?.innerText};}));}
    throw error;
  } finally {if (browser) await browser.close(); await new Promise(resolve => server.close(resolve));}
})().catch(error => {console.error(error); process.exitCode = 1;});
