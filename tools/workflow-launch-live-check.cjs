// Inspect the native viewport without emulation. Opens the workflow UI only;
// does not save templates, start workflows, or send chat messages.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
(async () => {
  const browser = await puppeteer.connect({browserURL: 'http://127.0.0.1:' + (process.argv[2] || '9336'), defaultViewport: null});
  try {
    const page = (await browser.pages()).find(p => /^http:\/\/tauri\.localhost\/(?:index.html)?$/.test(p.url()));
    assert.ok(page, 'Linger main WebView');
    await page.waitForSelector('.linger-ui-titlebar__actions #workflow-launch');
    const layout = await page.evaluate(() => {
      const launcher = document.getElementById('workflow-launch');
      const rect = launcher.getBoundingClientRect();
      const hit = n => {
        const r = n.getBoundingClientRect();
        return n.contains(document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2));
      };
      const siblings = [...launcher.parentElement.children].filter(n => n !== launcher && n.getBoundingClientRect().width > 0);
      const overlaps = siblings.some(n => {
        const r = n.getBoundingClientRect();
        return rect.left < r.right && rect.right > r.left && rect.top < r.bottom && rect.bottom > r.top;
      });
      return {count: document.querySelectorAll('#workflow-launch').length, position: getComputedStyle(launcher).position,
        next: launcher.nextElementSibling?.getAttribute('aria-label'), overlaps, clickable: hit(launcher),
        chatActionsClickable: [...document.querySelectorAll('.linger-ui-main__toolbar button')].filter(n => n.getBoundingClientRect().width > 0).every(hit),
        fits: rect.left >= 0 && rect.right <= innerWidth, icon: !!launcher.querySelector('.bx-git-branch')};
    });
    assert.equal(layout.count, 1);
    assert.equal(layout.position, 'static');
    assert.equal(layout.next, '设置');
    for (const key of ['clickable', 'chatActionsClickable', 'fits', 'icon']) assert.equal(layout[key], true, key);
    assert.equal(layout.overlaps, false);
    assert.equal(await page.evaluate(() => lingerWorkflows.state.open), false, 'Workflow dialog starts closed');
    await page.click('#workflow-launch');
    await page.waitForSelector('#linger-workflows:not([hidden]) [data-wf-close]');
    await page.waitForFunction(() => !lingerWorkflows.state.busy);
    await page.click('[data-wf-close]');
    await page.waitForFunction(() => !lingerWorkflows.state.open);
    assert.equal(await page.evaluate(() => document.activeElement.id), 'workflow-launch', 'Closing restores launcher focus');
    const output = path.resolve(__dirname, '../.linger-recon');
    fs.mkdirSync(output, {recursive: true});
    await page.screenshot({path: path.join(output, 'workflow-launch-live.png')});
    fs.writeFileSync(path.join(output, 'workflow-launch-live.json'), JSON.stringify({ok: true, layout, promptsSent: 0}, null, 2));
    console.log(JSON.stringify({ok: true, layout, promptsSent: 0}));
  } finally { browser.disconnect(); }
})().catch(error => { console.error(error); process.exitCode = 1; });
