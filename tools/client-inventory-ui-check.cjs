// Run in the shipped settings fixture with node tools/settings-smoke.cjs --client-inventory.
'use strict';
const assert = require('node:assert/strict');
const path = require('node:path');
const catalog = require('../src-tauri/src/client_catalog.json');

module.exports = async function checkInventory(page, screenshotDir) {
  const search = '.client-inventory input[type="search"]';
  const row = '.client-inventory__product';
  const refresh = '.client-inventory__refresh';
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.waitForSelector('.linger-client-picker__trigger');
  await page.evaluate(catalog => {
    for (const product of catalog.products) {
      for (const variant of product.variants) {
        const detected = ['cursor-cli', 'codex-cli'].includes(variant.id);
        variant.installation = detected ? {status:'detected', path:'/fixture/bin/' + variant.commands[0]} : {status:'notDetected'};
      }
    }
    window.inventoryProbe = {catalog, calls:0, fail:false, checks:0, updates:[]};
    const invoke = window.__TAURI_INTERNALS__.invoke;
    window.__TAURI_INTERNALS__.invoke = async function(command, args) {
      if (command === 'check_client_versions') {
        window.inventoryProbe.checks++;
        const checked = structuredClone(catalog);
        const kiro = checked.products.find(p => p.id === 'kiro').variants.find(v => v.id === 'kiro-cli');
        kiro.installation = {status:'detected', path:'/fixture/.local/bin/kiro-cli'};
        kiro.versionCheck = {status:'available', currentVersion:'3.8.1', latestVersion:'3.8.2',
          checkedAt:1234, canUpdate:true, channel:'Kiro 用户安装'};
        const claude = checked.products.find(p => p.id === 'claude').variants[0];
        claude.installation = {status:'detected', path:'/fixture/.local/bin/claude'};
        claude.versionCheck = {status:'available', currentVersion:'2.1.328', latestVersion:'2.1.332',
          checkedAt:1235, canUpdate:true, channel:'Claude Code 用户安装', updateLabel:'运行官方更新'};
        const desktop = checked.products.find(p => p.id === 'chatgpt').variants.find(v => v.kind === 'desktop');
        desktop.versionCheck = {status:'available', currentVersion:'26.1130.5006', latestVersion:'26.1201.41126',
          checkedAt:1236, canUpdate:true, updateLabel:'打开客户端更新'};
        return checked;
      }
      if (command === 'update_client_installation') {
        window.inventoryProbe.updates.push(args);
        return new Promise(resolve => { window.inventoryProbe.finish = resolve; });
      }
      if (command !== 'get_client_inventory') return invoke(command, args);
      window.inventoryProbe.calls++;
      if (window.inventoryProbe.fail) throw Error('测试读取失败');
      return structuredClone(window.inventoryProbe.catalog);
    };
  }, catalog);
  await page.click('.linger-client-picker__trigger');
  const pickerOptions = await page.$$eval('.linger-client-picker__item', nodes => nodes.map(n => n.dataset.value));
  assert.ok(pickerOptions.includes('chatgpt') && !pickerOptions.includes('codex'));
  const storedEngine = await page.evaluate(() => localStorage.getItem('linger:client-engine'));
  assert.equal(await page.evaluate(() => window.inventoryProbe.calls), 0);
  await page.keyboard.press('Tab');
  assert.equal(await page.$eval('.linger-client-picker__manage', n => document.activeElement === n), true);
  await page.keyboard.press('Enter');
  await page.waitForSelector(row);
  assert.equal(await page.$eval('.settings-drawer .base-tabs__item.active', n => n.textContent.trim()), '客户端管理');
  assert.equal(await page.$eval('.settings-drawer .linger-ui-drawer__footer', n => n.getClientRects().length), 0);
  assert.equal(await page.evaluate(() => localStorage.getItem('linger:client-engine')), storedEngine);
  assert.equal(await page.evaluate(() => window.inventoryProbe.calls), 1);
  const ids = await page.$$eval(row, nodes => nodes.map(n => n.dataset.product));
  assert.deepEqual(ids.slice(0, 2), ['chatgpt', 'cursor']);
  assert.equal(ids.includes('codex'), false);
  assert.equal(ids.length, catalog.products.length);
  assert.equal(new Set(ids).size, ids.length);
  assert.match(await page.$eval('.client-inventory__total', n => n.textContent), /本机已检测到 2 个/);
  assert.ok(await page.$('[data-variant="chatgpt-desktop"] [data-integrated="true"]'));
  assert.ok(await page.$('[data-variant="chatgpt-desktop"] [data-status="notDetected"]'));
  assert.ok(await page.$('[data-variant="codex-cli"] [data-integrated="false"]'));
  assert.ok(await page.$('[data-variant="codex-cli"] [data-status="detected"]'));
  assert.deepEqual(await page.$$eval('[data-product="chatgpt"] summary [data-variant] > span:first-child',
    nodes => nodes.map(node => node.innerText)), ['ChatGPT 桌面版', 'Codex CLI']);
  assert.ok(await page.$('[data-variant="cursor-cli"] [data-integrated="false"]'));
  assert.ok(await page.$('[data-variant="cursor-desktop"] [data-status="notDetected"]'));
  await page.click('[data-product="cursor"] > summary');
  assert.match(await page.$eval('[data-product="cursor"]', n => n.innerText), /\/fixture\/bin\/cursor-agent/);
  const sourcesIn = product => page.$$eval('[data-product="' + product + '"] .client-inventory__details > div',
    rows => Object.fromEntries(rows.map(row => [row.querySelector('strong').textContent,
      [...row.querySelectorAll('p')].find(p => p.textContent.startsWith('目录来源')).innerText])));
  assert.deepEqual(await sourcesIn('cursor'), {Cursor:'目录来源 · Linger', 'Cursor CLI':'目录来源 · Orca'});
  await page.$eval('[data-product="cursor"]', async el => {
    await new Promise(requestAnimationFrame);
    await Promise.allSettled(el.getAnimations().map(a => a.finished));
  });
  await page.screenshot({path:path.join(screenshotDir, 'client-inventory-wide.png')});

  async function filter(value) {
    await page.$eval(search, (input, value) => {
      input.value = value;
      input.dispatchEvent(new Event('input', {bubbles:true}));
    }, value);
  }
  for (const term of ['ChatGPT', 'Codex']) {
    await filter(term);
    await page.waitForFunction(() => document.querySelectorAll('.client-inventory__product').length === 1);
    assert.ok(await page.$('[data-product="chatgpt"]'));
  }
  await filter('CLAUDE AGENT TEAMS');
  await page.waitForFunction(() => document.querySelectorAll('.client-inventory__product').length === 1);
  assert.ok(await page.$('[data-product="claude"]'));
  await page.click('[data-product="claude"] > summary');
  assert.deepEqual(await sourcesIn('claude'), {'Claude Code':'目录来源 · Orca、Linger'});
  assert.match(await page.$eval('[data-product="claude"]', n => n.innerText), /Orca 启动预设 · Claude Agent Teams/);
  assert.equal(await page.$$eval('[data-product="claude"] [data-variant]', nodes => nodes.length), 1);
  await filter('no-match-in-fixture');
  await page.waitForSelector('.client-inventory__empty');
  assert.equal(await page.evaluate(() => window.inventoryProbe.calls), 1);
  await filter('cursor-agent');
  await page.waitForSelector('[data-product="cursor"]');
  await page.evaluate(() => { window.inventoryProbe.fail = true; });
  await page.click(refresh);
  await page.waitForSelector('.client-inventory [role="alert"]');
  assert.equal(await page.$eval(search, n => n.value), 'cursor-agent');
  assert.ok(await page.$('[data-variant="cursor-cli"] [data-status="detected"]'));
  await page.evaluate(() => {
    window.inventoryProbe.fail = false;
    const products = window.inventoryProbe.catalog.products;
    const item = products.find(p => p.id === 'cursor').variants.find(v => v.kind === 'cli');
    item.installation = {status:'notDetected'};
    const desktop = products.find(p => p.id === 'chatgpt').variants.find(v => v.kind === 'desktop');
    desktop.installation = {status:'detected', path:'/fixture/apps/ChatGPT'};
  });
  await page.click(refresh);
  await page.waitForSelector('[data-variant="cursor-cli"] [data-status="notDetected"]');
  assert.equal(await page.$('.client-inventory [role="alert"]'), null);
  await filter('');
  await page.waitForSelector('[data-variant="chatgpt-desktop"] [data-status="detected"]');
  assert.ok(await page.$('[data-variant="codex-cli"] [data-status="detected"]'));
  assert.match(await page.$eval('.client-inventory__total', n => n.textContent), /本机已检测到 1 个/);
  await page.setViewport({width:600, height:650});
  await page.waitForFunction(() => [...document.querySelectorAll('.client-inventory summary')].every(el => el.scrollWidth <= el.clientWidth));
  await page.screenshot({path:path.join(screenshotDir, 'client-inventory-narrow.png')});
  async function tab(name) {
    await page.$$eval('.settings-drawer .base-tabs__item', (tabs, name) => tabs.find(n => n.textContent.trim() === name).click(), name);
  }
  await tab('会话设置');
  await page.waitForSelector('.client-inventory', {hidden:true});
  assert.equal(await page.evaluate(() => window.inventoryProbe.calls), 3);
  await tab('客户端管理');
  await page.waitForSelector(row);
  assert.equal(await page.evaluate(() => window.inventoryProbe.calls), 4);
  await page.click('.client-inventory__check');
  await page.waitForSelector('[data-product="kiro"] .client-inventory__version-label');
  assert.equal(await page.evaluate(() => window.inventoryProbe.checks), 1);
  assert.deepEqual(await page.evaluate(() => window.inventoryProbe.updates), []);
  const claudeUpdate = '[data-product="claude"] .client-inventory__update';
  await page.click('[data-product="claude"] > summary');
  await page.waitForSelector(claudeUpdate, {visible:true});
  assert.equal(await page.$eval(claudeUpdate, n => n.textContent), '运行官方更新');
  await page.$eval(claudeUpdate, node => node.click());
  await page.waitForFunction(() => window.inventoryProbe.updates.length === 1);
  await page.evaluate(() => window.inventoryProbe.finish({status:'updated', currentVersion:'2.1.332'}));
  await page.waitForSelector('[data-product="claude"] [data-version-status="updated"]');
  assert.match(await page.$eval('.client-inventory__feedback', n => n.textContent), /Claude Code 已更新至 2\.1\.332/);
  assert.deepEqual(await page.evaluate(() => window.inventoryProbe.updates), [{variantId:'claude-cli', checkedAt:1235}]);
  await page.click('[data-product="kiro"] > summary');
  const kiroUpdate = '[data-product="kiro"] .client-inventory__update';
  await page.waitForSelector(kiroUpdate, {visible:true});
  await page.$eval('[data-product="kiro"]', async el => {
    await new Promise(requestAnimationFrame);
    await Promise.allSettled(el.getAnimations().map(animation => animation.finished));
  });
  assert.equal(await page.$eval(kiroUpdate, n => n.textContent), '更新到 3.8.2');
  await page.click(kiroUpdate);
  await page.waitForSelector(kiroUpdate + ':disabled');
  assert.deepEqual(await page.evaluate(() => window.inventoryProbe.updates), [
    {variantId:'claude-cli', checkedAt:1235}, {variantId:'kiro-cli', checkedAt:1234},
  ]);
  await page.evaluate(() => window.inventoryProbe.finish({status:'failed', detail:'网络连接中断', currentVersion:'3.8.1'}));
  await page.waitForSelector('.client-inventory [role="alert"]');
  assert.ok(await page.$('[data-version-status="failed"]'));
  await page.click('.client-inventory__check');
  await page.waitForSelector(kiroUpdate + ':not([disabled])', {visible:true});
  await page.click(kiroUpdate);
  await page.waitForFunction(() => window.inventoryProbe.updates.length === 3);
  await page.evaluate(() => window.inventoryProbe.finish({status:'updated', currentVersion:'3.8.2'}));
  await page.waitForSelector('[data-product="kiro"] [data-version-status="updated"]');
  assert.match(await page.$eval('.client-inventory__feedback', n => n.textContent), /已更新至 3\.8\.2/);
  await page.click('[data-product="chatgpt"] > summary');
  const desktopUpdate = '[data-product="chatgpt"] .client-inventory__update';
  await page.waitForSelector(desktopUpdate, {visible:true});
  await page.$eval(desktopUpdate, node => node.click());
  await page.waitForFunction(() => window.inventoryProbe.updates.length === 4);
  assert.deepEqual(await page.evaluate(() => window.inventoryProbe.updates[3]), {variantId:'chatgpt-desktop', checkedAt:1236});
  await page.evaluate(() => window.inventoryProbe.finish({status:'delegated', detail:'在客户端确认更新'}));
  await page.waitForFunction(() => document.querySelector('.client-inventory__feedback')?.textContent.includes('更新入口已打开'));
  assert.ok(await page.$('[data-product="chatgpt"] [data-version-status="available"]'));
  assert.equal(await page.$('[data-product="chatgpt"] [data-version-status="updated"]'), null);
  assert.deepEqual(errors, []);
};
