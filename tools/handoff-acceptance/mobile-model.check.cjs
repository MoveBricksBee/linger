'use strict';
const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const { setTimeout: delay } = require('node:timers/promises');
const { launch, service, chat, startPhoneServer } = require('./browser-fixture.cjs');

let browser, server;
before(async () => {
  browser = await launch();
  server = await startPhoneServer();
});
after(async () => {
  try { await browser?.close(); } finally { await server?.close(); }
});

async function openModel(t, api = service(), width = 390, height = 844) {
  const page = await chat(t, browser, server, api, width, height);
  await page.waitForSelector('#model-peek', { visible: true });
  await page.tap('#model-peek');
  await page.waitForSelector('#session-model-sheet', { visible: true });
  await delay(250);
  return page;
}

const state = page => page.evaluate(() => ({
  source: window.lingerAutonomousContext()?.sessionId || '',
  chat: !document.querySelector('#chat-screen').hidden,
  sheet: !document.querySelector('#session-model-sheet').hidden,
}));

for (const method of ['Escape', 'Back', 'close']) {
  test('model picker ' + method + ' closes just the picker and leaves no phantom history', async t => {
    const page = await openModel(t);
    assert.deepEqual(await state(page), { source: 's3', chat: true, sheet: true });
    if (method === 'Escape') await page.keyboard.press('Escape');
    else if (method === 'close') await page.tap('#session-model-close');
    else await page.evaluate(() => history.back());
    await delay(350);
    assert.deepEqual(await state(page), { source: 's3', chat: true, sheet: false });
    if (method === 'Escape') assert.equal(await page.evaluate(() => document.activeElement.id), 'model-peek');
    await page.evaluate(() => history.back());
    await delay(350);
    assert.deepEqual(await state(page), { source: '', chat: false, sheet: false });
  });
}

test('narrow phone model, Max and effort controls stay operable and indicate selection', async t => {
  const page = await openModel(t, service(), 320, 568);
  await page.waitForSelector('#session-model-body [data-param]');
  const layout = await page.$eval('#session-model-body', body => ({
    overflow: body.scrollWidth - body.clientWidth,
    controls: [...body.querySelectorAll('button')].map(el => ({
      height: el.getBoundingClientRect().height, pressed: el.getAttribute('aria-pressed'),
    })),
  }));
  assert.ok(layout.controls.length >= 4);
  assert.ok(layout.overflow <= 1 && layout.controls.every(btn => btn.height >= 40), JSON.stringify(layout));
  assert.ok(layout.controls.every(btn => ['true', 'false'].includes(btn.pressed)), JSON.stringify(layout));
  await page.tap('#session-model-body [data-param][data-value="low"]');
  await page.waitForSelector('#session-model-body [data-param][data-value="low"][aria-pressed=true]');
  assert.equal(await page.$eval('#session-model-body [data-value="high"]', btn => btn.getAttribute('aria-pressed')), 'false');
});

test('after a model read failure, retry refreshes options inside the same chat without writing settings', async t => {
  const api = service();
  let writes = 0;
  api.model = req => {
    if (req.method() !== 'GET') writes++;
    return { ok: false, error: '模型连接失败' };
  };
  const page = await openModel(t, api);
  await page.waitForFunction(() => /没读到|失败|重试/.test(document.querySelector('#session-model-body').innerText));
  const button = await page.evaluateHandle(() => [...document.querySelectorAll('#session-model-sheet button')].find(
    el => !el.disabled && /重试|重新读取|重新加载/.test(el.textContent)));
  assert.ok(button.asElement(), 'No retry after a failed model read');
  api.model = undefined;
  await button.asElement().tap();
  await page.waitForSelector('#session-model-body [data-model="gpt-5"]');
  assert.deepEqual(await state(page), { source: 's3', chat: true, sheet: true });
  assert.equal(writes, 0);
  assert.deepEqual(api.errors, []);
});
