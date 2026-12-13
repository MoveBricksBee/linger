// Exercise the production preview with delayed local stubs, without a server.
'use strict';
const assert = require('node:assert/strict');
const path = require('node:path');
const runtime = require('./decision-test-runtime.cjs');
(async () => {
  const browser = await runtime.puppeteer().launch({ executablePath: runtime.browserPath(), headless: true });
  try {
    const page = await browser.newPage();
    await page.setContent('<button id="open">Open</button>');
    await page.evaluate(() => {
      const schedule = window.setTimeout.bind(window);
      window.setTimeout = (fn, ms, ...args) => schedule(fn, ms === 30_000 ? 50 : ms, ...args);
      window.reads = 0;
      window.aborts = 0;
      window.lingerReadArtifact = async (_id, { signal }) => {
        const call = ++window.reads;
        if (call === 1 || call === 3) {
          signal.addEventListener('abort', () => ++window.aborts, { once: true });
          return new Promise(() => {});
        }
        return { name: 'output.txt', mime: 'text/plain', data: btoa('retry worked') };
      };
    });
    await page.addScriptTag({ path: path.resolve(__dirname, '../frontend/assets/linger-artifacts.js') });
    await page.evaluate(() => { window.openPreview = id => { void lingerArtifacts.preview({ id: id.repeat(64), name: 'output.txt' }, document.querySelector('#open')); }; });
    await page.evaluate(() => openPreview('a'));
    await page.waitForFunction(() => document.querySelector('dialog[open] .linger-artifact-error')?.textContent.includes('超时'));
    assert.equal(await page.evaluate(() => aborts), 1);
    assert.ok(!(await page.$eval('dialog[open]', el => el.textContent)).includes('正在加载'));
    await page.click('dialog[open] .linger-artifact-retry');
    await page.waitForFunction(() => document.querySelector('dialog[open]')?.textContent.includes('retry worked'));
    assert.equal(await page.evaluate(() => reads), 2, 'Retry must perform a new request');
    await page.evaluate(() => {
      document.querySelector('dialog[open]').close();
      openPreview('b');
    });
    await page.waitForFunction(() => reads === 3);
    await page.evaluate(() => lingerArtifacts.resetAccount());
    assert.equal(await page.evaluate(() => aborts), 2);
    assert.equal(await page.$('dialog[open]'), null);
    await page.evaluate(() => openPreview('b'));
    await page.waitForFunction(() => document.querySelector('dialog[open]')?.textContent.includes('retry worked'));
    assert.equal(await page.evaluate(() => reads), 4, 'Account reset discards the old in-flight read');
    const image = await page.evaluate(async () => {
      const ref = { id: 'c'.repeat(64), name: 'output.png' };
      let count = 0;
      lingerReadArtifact = async () => ({
        name: ref.name, mime: 'image/png',
        data: ++count === 1 ? btoa('invalid image') :
          'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aL1sAAAAASUVORK5CYII=',
      });
      let error;
      try { await lingerArtifacts.thumbnail(ref); } catch (e) { error = e.message; }
      const url = await lingerArtifacts.thumbnail(ref);
      return { count, error, ready: url.startsWith('blob:') };
    });
    assert.deepEqual(image, { count: 2, error: '图片内容不可用', ready: true });
    console.log('Artifact preview timeout, retry and account-reset cancellation passed');
  } finally { await browser.close(); }
})().catch(error => { console.error(error); process.exitCode = 1; });
