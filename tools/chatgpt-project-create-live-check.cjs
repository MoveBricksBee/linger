// Verify real group creation without sending prompts or navigating ChatGPT.
'use strict';
const assert = require('node:assert/strict');
const path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const { evaluate } = require('./chatgpt-desktop-probe.cjs');
const selectedExpression = `Array.from(document.querySelectorAll("[data-app-action-sidebar-thread-selected='true']"))
  .filter(node => node.getBoundingClientRect().width > 0)
  .map(node => node.getAttribute('data-app-action-sidebar-thread-id'))`;

(async () => {
  const browser = await puppeteer.connect({ browserURL: 'http://127.0.0.1:' + (process.argv[2] || '9336'), defaultViewport: null });
  const created = new Set();
  let page, before, previousFilter;
  const invoke = (cmd, payload = {}) => page.evaluate(({ cmd, payload }) => window.__TAURI_INTERNALS__.invoke(cmd, payload), { cmd, payload });
  try {
    page = (await browser.pages()).find(page => /^(http:\/\/tauri\.localhost|tauri:\/\/localhost)\/$/.test(page.url()));
    assert.ok(page, 'Running Linger main window');
    await page.waitForSelector('.linger-ui-sidebar__status-chip', { timeout: 30000 });
    previousFilter = await page.evaluate(() => {
      const chips = Array.from(document.querySelectorAll('.linger-ui-sidebar__status-chip'));
      const label = node => node?.querySelector('.linger-ui-sidebar__status-chip-label')?.textContent;
      const selected = label(chips.find(node => node.getAttribute('aria-checked') === 'true'));
      chips.find(node => label(node) === '全部').click();
      return selected;
    });
    await page.waitForSelector('.linger-ui-sidebar__group-head .linger-ui-sidebar__group-more', { timeout: 30000 });
    before = await invoke('get_state');
    assert.equal(await page.evaluate(() => localStorage.getItem('linger:client-engine')), 'chatgpt');
    const officialSelection = await evaluate(selectedExpression);
    const group = await page.$eval('.linger-ui-sidebar__group-head:has(.linger-ui-sidebar__group-more)', el => ({
      key: el.dataset.groupKey, label: el.querySelector('.linger-ui-sidebar__group-toggle').textContent,
    }));
    await page.evaluate(key => Array.from(document.querySelectorAll('.linger-ui-sidebar__group-head'))
      .find(el => el.dataset.groupKey === key).querySelector('.linger-ui-sidebar__group-more').click(), group.key);
    await page.waitForSelector('.linger-ui-sidebar-group-menu .linger-ui-sidebar__group-add', { visible: true });
    await page.$eval('.linger-ui-sidebar-group-menu .linger-ui-sidebar__group-add', button => button.click());
    const oldIds = before.sessions.map(row => row.id);
    await page.waitForFunction(async ids => {
      const state = await window.__TAURI_INTERNALS__.invoke('get_state');
      return state.sessions.some(row => !ids.includes(row.id) && row.id.startsWith('chatgpt-draft-'));
    }, { timeout: 15000 }, oldIds);
    const state = await invoke('get_state');
    const first = state.sessions.find(row => !oldIds.includes(row.id) && row.id.startsWith('chatgpt-draft-'));
    created.add(first.id);
    assert.equal(first.platform, 'chatgpt');
    assert.equal(first.draft, true);
    assert.equal(first.pageThreadId, '');
    assert.equal(first.workspace_source, 'authoritative');
    assert.equal(first.workspace.replace(/\\/g, '/').toLowerCase(), group.key);
    await page.waitForFunction(id => document.querySelector('.linger-ui-composer') &&
      window.__TAURI_INTERNALS__.invoke('get_state').then(state => state.activeSessionId === id), {}, first.id);
    await page.waitForSelector('.linger-ui-composer__editable[contenteditable="true"]');
    const parallel = await Promise.all([1, 2].map(() => invoke('linger_create_chatgpt_desktop_session', { cwd: first.workspace })));
    for (const result of parallel) {
      created.add(result.sessionId);
      assert.equal(result.ok, true);
      assert.equal(result.draft, true);
      assert.equal(result.threadId, '');
    }
    assert.equal(created.size, 3, 'Independent rapid creates');
    assert.deepEqual(await evaluate(selectedExpression), officialSelection, 'Creation preserves the official active thread');
    console.log(JSON.stringify({ ok: true, project: first.workspace, draftsCreated: created.size,
      officialThreadPreserved: true, promptsSent: 0 }));
  } finally {
    if (page && before) {
      for (const id of created) await invoke('delete_session', { id });
      if (before.activeSessionId !== undefined) await invoke('set_active_session', { id: before.activeSessionId });
    }
    if (page && previousFilter) await page.evaluate(label => Array.from(document.querySelectorAll('.linger-ui-sidebar__status-chip'))
      .find(node => node.querySelector('.linger-ui-sidebar__status-chip-label')?.textContent === label)?.click(), previousFilter);
    browser.disconnect();
  }
})().catch(error => { console.error(error.stack); process.exitCode = 1; });
