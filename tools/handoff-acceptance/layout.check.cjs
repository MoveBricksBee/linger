'use strict';
const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const { launch, service, task, desktop, startPhoneServer, phone, settle, submit, overlay, first, second } = require('./browser-fixture.cjs');
let browser, server;
before(async () => {
  browser = await launch();
  server = await startPhoneServer();
});
after(async () => {
  try { await browser?.close(); } finally { await server?.close(); }
});

// Scroll as a user can, verify the actual hit point, then dispatch real pointer
// events. A programmatic .click() would pass even when the list is 0px high.
async function activate(page, mobile, selector) {
  await page.$eval(selector, node => node.scrollIntoView({ block: 'center', behavior: 'instant' }));
  await settle(page);
  const pos = await page.$eval(selector, node => {
    const rect = node.getBoundingClientRect();
    const x = rect.x + rect.width / 2, y = rect.y + rect.height / 2;
    return { x, y, hit: node.contains(document.elementFromPoint(x, y)) };
  });
  assert.ok(pos.hit, selector + ' is clipped or obscured at ' + JSON.stringify(pos));
  if (mobile) await page.touchscreen.tap(pos.x, pos.y);
  else await page.mouse.click(pos.x, pos.y);
}

async function checkGeometry(page) {
  const sizes = await page.evaluate(() => {
    const box = selector => document.querySelector(selector);
    const items = ['.lsh-dialog', '.lsh-body', '.lsh-groups', '.lsh-footer'].map(box);
    const footer = items.at(-1).getBoundingClientRect();
    return { listHeight: items[2].clientHeight, footerTop: footer.top,
      bottom: footer.bottom - innerHeight, right: footer.right - innerWidth,
      overflow: items.map(el => el.scrollWidth - el.clientWidth) };
  });
  assert.ok(sizes.listHeight >= 130, 'existing targets need usable space: ' + JSON.stringify(sizes));
  assert.ok(sizes.footerTop >= 0 && sizes.bottom <= 1 && sizes.right <= 1);
  assert.ok(sizes.overflow.every(n => n <= 1), JSON.stringify(sizes));
}

for (const [mobile, width, height] of [
  [true, 320, 568], [true, 390, 844], [true, 844, 390],
  [false, 1000, 700], [false, 1366, 768],
]) {
  test((mobile ? 'phone ' : 'desktop ') + width + 'x' + height + ' can select and replace targets with a long preview', async t => {
    const api = service();
    const page = mobile ? await phone(t, browser, server, api, width, height, width !== 320)
      : await desktop(t, browser, api, width, height);
    assert.equal(await page.$eval(submit, button => button.disabled), true);
    await checkGeometry(page);
    for (const [selector, id] of [[first, 't1'], [second, 't2']]) {
      await activate(page, mobile, selector);
      await page.waitForFunction(target => document.querySelector('.lsh-preview__box')?.value.includes(target), {}, id);
      await checkGeometry(page);
      assert.equal(await page.$eval(selector, el => el.getAttribute('aria-checked')), 'true');
      assert.equal(await page.$eval(submit, button => button.disabled), false);
    }
    assert.deepEqual(api.errors, []);
    assert.equal(api.calls.filter(x => x.op === 'start').length, 0);
  });
}

test('dark phone target switch is legible, selected state is exposed and repair is a separate touch action', async t => {
  const page = await phone(t, browser, server, service(), 375, 667);
  const metrics = await page.evaluate(() => {
    const ctx = document.createElement('canvas').getContext('2d', { willReadFrequently: true });
    function luminance(css) {
      ctx.fillStyle = css;
      ctx.fillRect(0, 0, 1, 1);
      const [r, g, b] = Array.from(ctx.getImageData(0, 0, 1, 1).data, v =>
        v <= 10 ? v / 3294.6 : ((v / 255 + .055) / 1.055) ** 2.4);
      return .2126 * r + .7152 * g + .0722 * b;
    }
    const on = document.querySelector('[data-target-mode=existing]');
    const off = document.querySelector('[data-target-mode=create_new]');
    const fix = [...document.querySelectorAll('.lsh-groups button')].find(b => b.textContent.includes('写入规则'));
    const style = getComputedStyle(on);
    const bg = luminance(style.backgroundColor), fg = luminance(style.color);
    return { contrast: (Math.max(bg, fg) + .05) / (Math.min(bg, fg) + .05),
      heights: [on, off, fix].map(n => n?.getBoundingClientRect().height || 0),
      selected: [on, off].map(n => n.getAttribute('aria-selected') || n.getAttribute('aria-pressed')),
      fixEnabled: !!fix && !fix.disabled && !fix.closest('[aria-disabled=true]') };
  });
  assert.ok(metrics.contrast >= 4.5, JSON.stringify(metrics));
  assert.ok(metrics.heights.every(value => value >= 40), JSON.stringify(metrics));
  assert.deepEqual(metrics.selected, ['true', 'false']);
  assert.ok(metrics.fixEnabled);
});

async function back(page) {
  await page.evaluate(() => new Promise(resolve => {
    window.addEventListener('popstate', () => resolve(true), { once: true });
    history.back();
  }));
  await settle(page);
}

async function layers(page) {
  return page.evaluate(sel => ({
    modal: !!document.querySelector(sel), picker: !!document.querySelector('.lsh-picker-panel'),
    session: window.lingerAutonomousContext()?.sessionId || '', chat: !document.querySelector('#chat-screen').hidden,
  }), overlay);
}

test('phone Back dismisses the workspace picker then the transfer then the chat', async t => {
  const api = service();
  const page = await phone(t, browser, server, api, 390, 844);
  await activate(page, true, '[data-target-mode=create_new]');
  const workspace = '[data-role=target-workspace]';
  await page.waitForSelector(workspace);
  await activate(page, true, workspace);
  await page.waitForSelector('.lsh-picker-panel');
  await back(page);
  assert.deepEqual(await layers(page), { modal: true, picker: false, session: 's3', chat: true });
  await back(page);
  assert.deepEqual(await layers(page), { modal: false, picker: false, session: 's3', chat: true });
  await back(page);
  assert.deepEqual(await layers(page), { modal: false, picker: false, session: '', chat: false });
  assert.equal(api.calls.some(r => r.op === 'start'), false);
  assert.deepEqual(api.errors, []);
});

test('normal phone dismissal leaves one Back to the conversation list', async t => {
  const page = await phone(t, browser, server, service(), 390, 844);
  await page.tap('.lsh-header .lsh-close');
  await page.waitForFunction(() => history.state?.view === 's3' && !document.querySelector('.lsh-overlay:not([hidden])'));
  await new Promise(resolve => setTimeout(resolve, 140));
  await back(page);
  assert.deepEqual(await layers(page), { modal: false, picker: false, session: '', chat: false });
});

test('unknown delivery still shows the route and all actions inside a narrow chat', async t => {
  const api = service();
  api.rows = [task('delivery_unknown')];
  const page = await phone(t, browser, server, api, 320, 568);
  await page.tap('.lsh-header .lsh-close');
  await page.waitForSelector('.lsh-banner:not([hidden])');
  const metrics = await page.$eval('.lsh-banner', banner => ({
    route: banner.querySelector('.lsh-banner__title').clientWidth,
    actions: [...banner.querySelectorAll('button')].map(el => {
      const rect = el.getBoundingClientRect();
      return rect.left >= 0 && rect.right <= innerWidth + 1 && rect.height >= 40;
    }), overflow: banner.scrollWidth - banner.clientWidth,
  }));
  assert.ok(metrics.route >= 100 && metrics.overflow <= 1, JSON.stringify(metrics));
  assert.equal(metrics.actions.length, 4);
  assert.ok(metrics.actions.every(Boolean), JSON.stringify(metrics));
});
