// Actual shipped controls in isolated desktop/phone browsers; no native sessions.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path');
const {spawn} = require('node:child_process');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const fixture = fs.readFileSync(path.join(__dirname, 'chatgpt-scroll-smoke.cjs'), 'utf8');
const {server} = new Function('require', '__dirname', fixture.slice(0, fixture.indexOf('(async () =>')) + '\nreturn {server};')(require, __dirname);
const output = path.resolve(__dirname, '../output/action-feedback-20261116');
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
async function shot(page, name) { const buffer=await page.screenshot();fs.mkdirSync(output,{recursive:true});fs.writeFileSync(path.join(output,name),buffer); }
const browserOptions = {executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true,args:['--no-first-run']};
async function clipboard(page) {
  await page.evaluate(() => {
    window.copyWrites = [];
    Object.defineProperty(navigator, 'clipboard', {configurable:true, value:{writeText: text => {
      copyWrites.push(text); return new Promise(resolve => { window.finishCopy = resolve; });
    }}});
  });
}
(async () => {
  fs.mkdirSync(output, {recursive:true});
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  let browser, mock;
  const errors = [], report = [];
  try {
    browser = await puppeteer.launch(browserOptions);
    const pc = await browser.newPage(); pc.on('pageerror', e => errors.push(e.message));
    await pc.setViewport({width:1280,height:900});
    await pc.goto('http://127.0.0.1:' + server.address().port, {waitUntil:'networkidle2'});
    await pc.waitForSelector('.linger-ui-bubble-body');
    await pc.evaluate(() => {
      const code = lingerFormat.codeBlock('const message = "Smooth, local feedback";', 'javascript');
      code.id = 'feedback-copy';
      const button = code.querySelector('button'); button.title = '复制代码';
      [...document.querySelectorAll('.linger-ui-bubble-body')].at(-1).append(code);
      code.scrollIntoView({block:'center'});
    });
    await clipboard(pc);
    const copy = '#feedback-copy button';
    const original = await pc.$eval(copy, el => ({width:el.offsetWidth,height:el.offsetHeight,text:el.textContent}));
    await pc.hover(copy);
    await pc.waitForSelector('.linger-tip--show', {visible:true});
    await pc.click(copy);
    await pc.waitForFunction(() => document.querySelector('#feedback-copy button').dataset.lingerFeedback === 'pending');
    assert.equal(await pc.$('.linger-tip--show'), null, 'Click dismisses the hover explanation');
    await pc.$eval(copy, el => {el.click();el.click();});
    assert.equal(await pc.evaluate(() => copyWrites.length), 1, 'A pending clipboard operation cannot be submitted again');
    await pc.evaluate(() => finishCopy());
    await pc.waitForFunction(() => document.querySelector('#feedback-copy button').dataset.lingerFeedback === 'success');
    const complete = await pc.$eval(copy, el => ({width:el.offsetWidth,height:el.offsetHeight,text:el.childNodes[0].textContent,icon:!!el.querySelector('.linger-feedback-mark svg')}));
    assert.deepEqual({width:complete.width,height:complete.height,text:complete.text}, original, 'Feedback preserves the action label and button geometry');
    assert.equal(complete.icon, true);
    await sleep(260);
    await shot(pc,'desktop-copy.png');
    assert.equal(await pc.$('.linger-tip--show'), null, 'A clicked control does not immediately reopen its tooltip');
    await pc.waitForFunction(() => !document.querySelector('#feedback-copy button').dataset.lingerFeedback);
    assert.equal(await pc.$eval(copy, el => el.textContent), original.text, 'The original action returns');
    // Keyboard discovery remains available after mouse dismissal.
    await pc.mouse.move(0,0);
    await pc.evaluate(() => {
      const button = document.querySelector('#feedback-copy button');
      const before = document.createElement('button'); before.id = 'before-copy'; before.textContent = '键盘导航';
      button.before(before); before.focus();
    });
    await pc.keyboard.press('Tab');
    await pc.waitForSelector('.linger-tip--show');
    await pc.keyboard.press('Escape');
    assert.equal(await pc.$('.linger-tip--show'), null);
    await pc.keyboard.down('Shift'); await pc.keyboard.press('Tab'); await pc.keyboard.up('Shift'); await pc.keyboard.press('Tab');
    await pc.waitForSelector('.linger-tip--show');
    await pc.keyboard.press('Escape');
    await pc.$eval('#before-copy', el => el.remove());
    // The exported notifier is the real desktop entry used by settings/actions.
    await pc.evaluate(async () => {
      const {t: notify} = await import('/assets/useChatManager-q6NxuCFM.js');
      notify('回归：设置已保存', 'success');
    });
    assert.equal(await pc.$('.linger-feedback-signal[data-tone="success"]') !== null, true);
    await pc.evaluate(async () => {
      const {t: notify} = await import('/assets/useChatManager-q6NxuCFM.js');
      notify('回归：连接中断，可以重试', 'error');
    });
    const details = '.linger-notice[data-tone="error"]';
    await pc.waitForSelector(details,{visible:true});
    assert.match(await pc.$eval(details,el=>el.innerText),/连接中断/,'Errors display their reason automatically');
    await shot(pc,'desktop-error-details.png');
    await pc.keyboard.press('Escape');
    await pc.waitForFunction(()=>!document.querySelector('.linger-notice'));
    await pc.evaluate(()=>lingerInteractions.notify('回归：连接中断，可以重试','error'));
    await pc.waitForSelector(details,{visible:true});await pc.click('.linger-notice-close');
    await pc.waitForFunction(()=>!document.querySelector('.linger-notice'));
    assert.equal(await pc.$(details), null);
    const motion = await pc.createCDPSession();
    await motion.send('Animation.enable'); await motion.send('Animation.setPlaybackRate',{playbackRate:0.1});
    await pc.evaluate(() => lingerInteractions.feedback(document.querySelector('#feedback-copy button'),'success'));
    await sleep(300);
    const slowed = await pc.$eval(copy + ' .linger-feedback-mark', el => ({opacity:parseFloat(getComputedStyle(el).opacity),animations:el.getAnimations().length}));
    assert.ok(slowed.opacity>0&&slowed.opacity<1&&slowed.animations>0,'The icon interpolates at 10% playback speed');
    await shot(pc,'desktop-slow-motion.png');
    await motion.send('Animation.setPlaybackRate',{playbackRate:1});await motion.detach();
    // Old result timers cannot clear a newer pending operation.
    await pc.evaluate(() => {
      const button = document.querySelector('#feedback-copy button');
      lingerInteractions.feedback(button,'success');
      window.cancelLatest = lingerInteractions.feedback(button,'pending');
    });
    await sleep(1500);
    assert.equal(await pc.$eval(copy, el => el.dataset.lingerFeedback), 'pending');
    await pc.evaluate(() => cancelLatest());
    await pc.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'reduce'}]);
    await pc.evaluate(() => lingerInteractions.feedback(document.querySelector('#feedback-copy button'),'success'));
    assert.equal(await pc.$eval(copy + ' .linger-feedback-mark', el => getComputedStyle(el).animationName), 'none');
    report.push('desktop: real copy/duplicate guard/stable geometry/reset, click tooltip dismissal, keyboard tooltip, exported notifier, automatic error popup/dismissal, stale timer, 10% motion playback, reduced motion');

    mock = spawn(process.execPath,[path.join(__dirname,'mobile-ui-mock.cjs')],{env:{...process.env,LINGER_MOBILE_MOCK_PORT:'0'},windowsHide:true,stdio:['ignore','pipe','pipe']});
    const origin = await new Promise((resolve,reject) => {
      let log = ''; const timer = setTimeout(() => reject(Error(log || 'Phone mock did not start')),10000);
      mock.once('error', error => {clearTimeout(timer);reject(error);});
      mock.stdout.on('data', chunk => {log += chunk; const match = log.match(/http:\/\/127\.0\.0\.1:\d+/); if(match){clearTimeout(timer);resolve(match[0]);}});
    });
    const phone = await browser.newPage(); phone.on('pageerror', e => errors.push(e.message));
    await phone.setViewport({width:390,height:844,isMobile:true,hasTouch:true});
    await phone.goto(origin + '/#k=mock',{waitUntil:'networkidle2'});
    await phone.waitForSelector('.session-item[data-session-id="s1"]');
    await phone.click('.session-item[data-session-id="s1"]');
    await phone.waitForSelector('.msg-user .msg-copy');
    await clipboard(phone);
    await phone.$eval('.msg-user .msg-copy', el => el.scrollIntoView({block:'center'}));
    await phone.tap('.msg-user .msg-copy');
    await phone.waitForFunction(() => copyWrites.length === 1);
    await phone.evaluate(() => finishCopy());
    await phone.waitForSelector('.msg-copy[data-linger-feedback="success"]');
    assert.equal(await phone.$eval('#toast', el => el.hidden), true, 'Phone copy has no text toast');
    await shot(phone,'phone-copy.png');
    for (const [width,height] of [[320,844],[390,844],[430,844],[844,390]]) {
      await phone.setViewport({width,height,isMobile:true,hasTouch:true});
      await phone.evaluate(() => lingerInteractions.notify('连接中断，请重试。'+(innerHeight<500?'长异常详情，草稿和附件已保留。'.repeat(80):''),'error'));
      await phone.waitForSelector('.linger-notice[data-state="open"]',{visible:true});
      const fit = await phone.$eval('.linger-notice', el => {
        const r = el.getBoundingClientRect(),close = el.querySelector('.linger-notice-close').getBoundingClientRect();
        return {inside:r.left>=0&&r.right<=innerWidth+1&&r.top>=0&&r.bottom<=innerHeight,hit:close.width>=44&&close.height>=44,overflow:document.documentElement.scrollWidth>innerWidth};
      });
      assert.deepEqual(fit,{inside:true,hit:true,overflow:false},'Error details fit a '+width+'px phone');
      await shot(phone,'phone-error-'+width+'.png');
      await phone.click('.linger-notice-close');await phone.waitForFunction(()=>!document.querySelector('.linger-notice'));
    }
    await phone.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'reduce'}]);
    await phone.evaluate(() => lingerInteractions.feedback(document.querySelector('.msg-copy'),'success'));
    assert.equal(await phone.$eval('.msg-copy .linger-feedback-mark', el => getComputedStyle(el).animationName), 'none');
    report.push('phone: actual message copy without toast, automatic error popup/dismissal at 320/390/430px and landscape/long details, touch hit area, reduced motion');
    assert.deepEqual(errors,[]);
    fs.writeFileSync(path.join(output,'report.json'),JSON.stringify({ok:true,checks:report},null,2));
    console.log('PASS '+report.join('\nPASS ')+'\nScreenshots: '+output);
  } finally {
    if(browser) await browser.close();
    if(mock && mock.exitCode === null){mock.kill();await Promise.race([new Promise(resolve => mock.once('exit',resolve)),sleep(3000)]);}
    await new Promise(resolve => server.close(resolve));
  }
})().catch(error => {console.error(error);process.exitCode=1;});
