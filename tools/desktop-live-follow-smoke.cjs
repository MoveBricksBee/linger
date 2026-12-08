// Real desktop assets in an isolated browser. No live chats or native resizing.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const fixture = fs.readFileSync(path.join(__dirname, 'chatgpt-scroll-smoke.cjs'), 'utf8');
const { server } = new Function('require', '__dirname', fixture.slice(0, fixture.indexOf('(async () => {')) + '\nreturn {server};')(require, __dirname);
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
const output = path.resolve(__dirname, '../.linger-recon/desktop-live-follow');
(async () => {
  let browser;
  try {
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
      headless: true, args: ['--no-first-run', '--disable-gpu'] });
    const page = await browser.newPage(), errors = [], checks = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.setViewport({ width: 1280, height: 820 });
    await page.goto('http://127.0.0.1:' + server.address().port, { waitUntil: 'networkidle2' });
    await page.waitForSelector('.linger-ui-mirror-live');
    await sleep(1900); // Exercise updates after the short session-open grace period.
    const geometry = () => page.$eval('.linger-ui-msgs', el => ({ top: el.scrollTop, gap: el.scrollHeight-el.clientHeight-el.scrollTop,
      rect: el.getBoundingClientRect().toJSON() }));
    const checkBottom = async name => {
      await sleep(350);
      const value = await geometry();
      checks.push({ name, ...value });
      assert.ok(value.gap <= 2, name + ': latest output stays at bottom, gap=' + value.gap);
    };
    // A send is an explicit return to latest, even after reading older messages.
    await page.evaluate(() => {
      __responses.get_state.waitSnapshot.sessionRuntimeStatuses['chatgpt-scroll'].status = 'waitingUser';
      __responses.submit_reply = true;
      __emitState();
    });
    await sleep(100);
    const rect = (await geometry()).rect;
    await page.mouse.move(rect.x + rect.width/2, rect.y + rect.height/2);
    await page.mouse.wheel({ deltaY: -180 });
    await sleep(250);
    assert.ok((await geometry()).gap > 100, 'Reader is browsing history before sending');
    await page.focus('.linger-ui-composer__editable');
    await page.keyboard.type('Follow latest execution after PC send');
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => __calls.some(([cmd]) => cmd === 'submit_reply'));
    await checkBottom('PC send from history');
    await page.evaluate(() => {
      __responses.get_state.waitSnapshot.sessionRuntimeStatuses['chatgpt-scroll'].status = 'replying';
      __emitState();
    });
    await sleep(1900);
    await page.evaluate(() => {
      __mirror.steps[0].detail += '\nLarge first execution update.\n'.repeat(90);
      __emitMirror();
    });
    await checkBottom('Large execution-only update');
    // Delayed layout (e.g. highlighted code/media) has no state/mirror event.
    await page.$eval('.linger-ui-mirror-live', el => {
      const late = document.createElement('div');
      late.id = 'late-execution-layout'; late.style.height = '650px';
      late.textContent = 'Delayed execution output layout'; el.append(late);
    });
    await checkBottom('Delayed execution layout growth');
    await page.$eval('#late-execution-layout', el => { el.style.height = '40px'; });
    await checkBottom('Execution step collapse');
    await page.$eval('#late-execution-layout', el => { el.style.height = '900px'; });
    await checkBottom('Next execution step grows');
    const box = (await geometry()).rect;
    await page.mouse.move(box.x+box.width/2, box.y+box.height/2);
    await page.mouse.wheel({ deltaY: -120 });
    await sleep(250);
    const held = (await geometry()).top;
    await page.$eval('#late-execution-layout', el => { el.style.height = '1300px'; });
    await sleep(350);
    assert.ok(Math.abs((await geometry()).top-held) <= 2, 'Height changes preserve deliberate history reading');
    await page.mouse.wheel({ deltaY: 40 });
    const latestButton = '.linger-chat-jumps:not([inert]) [data-chat-edge="bottom"]';
    await page.waitForSelector(latestButton, { visible: true });
    await page.click(latestButton);
    await checkBottom('Return latest after history reading');
    await page.$eval('#late-execution-layout', el => { el.style.height = '1700px'; });
    await checkBottom('Following resumes for later layout growth');
    // Capture actual rendered execution text, rather than the resize spacer.
    await page.$eval('#late-execution-layout', el => el.remove());
    await page.evaluate(() => {
      __mirror.steps[0].detail += '\n最新执行过程：已检查滚动状态，正在验证后续输出。';
      __emitMirror();
    });
    await checkBottom('Latest execution text after layout settles');
    fs.mkdirSync(output, { recursive: true });
    await page.screenshot({ path: path.join(output, 'latest-execution.png') });
    fs.writeFileSync(path.join(output, 'results.json'), JSON.stringify({ checks, errors }, null, 2));
    assert.deepEqual(errors, []);
    console.log('PASS: PC send resumes latest, large execution updates, delayed layout, collapse/regrowth, history pause and latest resume.');
  } finally {
    if (browser) await browser.close();
    server.closeAllConnections();
    await new Promise(resolve => server.close(resolve));
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
