// Shipped desktop quota UI in an isolated browser; no native or model calls.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
let fixture = fs.readFileSync(path.join(__dirname, 'chatgpt-scroll-smoke.cjs'), 'utf8');
fixture = fixture.replace('const stub = `', `
responses.linger_chatgpt_environment_status = {connected:true,running:true,canRepair:false};
responses.linger_account_quota = {chatgpt:{primary:{usedPercent:80,windowDurationMins:300},updatedAt:42}};
const stub = \``);
const {server} = new Function('require', '__dirname', fixture.slice(0, fixture.indexOf('(async () =>')) + '\nreturn {server};')(require, __dirname);
(async () => {
  let browser;
  try {
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    browser = await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true});
    const page = await browser.newPage(), errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.setViewport({width:1440,height:960});
    await page.goto('http://127.0.0.1:' + server.address().port, {waitUntil:'networkidle2'});
    await page.waitForFunction(() => document.querySelector('.linger-quota__summary')?.textContent === '剩余 20%');
    await page.evaluate(() => {
      window.__responses.linger_account_quota = {chatgpt:{authMode:'apiKey',updatedAt:Date.now(),error:null,
        quotaNote:'API Key 按量计费，客户端不提供余额或订阅额度；请在服务商控制台查看用量。'}};
      window.dispatchEvent(new Event('linger:quota-refresh'));
    });
    await page.waitForFunction(() => document.querySelector('.linger-quota__summary')?.textContent === 'API Key');
    await page.hover('.linger-quota__btn');
    const text = await page.$eval('.linger-quota__pop', element => element.textContent);
    assert.match(text, /ChatGPT · API Key.*按量计费.*客户端未提供/);
    assert.ok(!/未登录|上次成功|80%/.test(text));
    assert.equal(await page.$eval('.linger-quota', element => element.classList.contains('linger-quota--error')), false);
    assert.equal(await page.$eval('.linger-quota__pop', element => {
      const r = element.getBoundingClientRect();
      return r.left >= 0 && r.right <= innerWidth && r.top >= 0 && r.bottom <= innerHeight;
    }), true);
    const output = path.join(__dirname, '../.linger-recon/api-key-auth-20261104/desktop-api-key.png');
    fs.mkdirSync(path.dirname(output), {recursive:true});
    await page.screenshot({path:output});
    assert.equal(await page.evaluate(() => window.__calls.some(([cmd]) => cmd === 'linger_chatgpt_environment_repair')), false);
    await page.evaluate(() => {
      window.__responses.linger_account_quota = {chatgpt:{authMode:'chatgpt',primary:{usedPercent:0,windowDurationMins:300},updatedAt:100,error:null}};
      window.dispatchEvent(new Event('linger:quota-refresh'));
    });
    await page.waitForFunction(() => document.querySelector('.linger-quota__summary')?.textContent === '剩余 100%');
    assert.deepEqual(errors, []);
    console.log('PASS: desktop subscription/API key switching, billing note, no false login errors or restarts, popup bounds; zero model calls.');
  } finally {
    if (browser) await browser.close();
    await new Promise(resolve => server.close(resolve));
  }
})().catch(error => {console.error(error);process.exitCode=1;});
