'use strict';
const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const { launch, service, preview, task, desktop, settle, submit, overlay, first, second, historyTab } = require('./browser-fixture.cjs');
let browser;
before(async () => { browser = await launch(); });
after(async () => browser?.close());

// Isolate command/event races from geometry (layout.check.cjs uses real taps).
async function press(page, selector) {
  await page.$eval(selector, button => button.click());
  await settle(page);
}
async function ready(page) {
  await press(page, first);
  await page.waitForSelector('.lsh-preview__box');
  await settle(page);
}
const starts = api => api.calls.filter(r => r.op === 'start');
async function retry(page) {
  const button = await page.evaluateHandle(() => [...document.querySelectorAll('.lsh-dialog button')].find(
    node => !node.disabled && /重试|重新加载|重新获取/.test(node.textContent)));
  assert.ok(button.asElement(), 'A failed read must offer a retry action');
  await button.asElement().click();
  await settle(page);
}

test('initial preview failure offers recovery without reopening the modal', async t => {
  const api = service();
  api.preview = () => { throw new Error('读取会话失败'); };
  const page = await desktop(t, browser, api);
  assert.match(await page.$eval(overlay, el => el.innerText), /读取会话失败/);
  assert.doesNotMatch(await page.$eval('.lsh-header', el => el.innerText), /正在加载/);
  api.preview = preview;
  await retry(page);
  await page.waitForSelector(first);
  assert.equal(await page.$eval(submit, el => el.disabled), true);
  assert.equal(starts(api).length, 0);
});

test('failed target change hides the old message and cannot start until retry validates the new target', async t => {
  const api = service();
  const page = await desktop(t, browser, api);
  await ready(page);
  assert.match(await page.$eval('.lsh-preview__box', el => el.value), /交接给 t1/);
  api.preview = () => { throw new Error('目标预览失败'); };
  await press(page, second);
  await page.waitForFunction(() => document.body.innerText.includes('目标预览失败'));
  assert.equal(await page.$$eval('.lsh-preview__box', nodes => nodes.some(n => n.value.includes('交接给 t1'))), false);
  assert.equal(await page.$eval(submit, el => el.disabled), true);
  await press(page, submit);
  assert.equal(starts(api).length, 0);
  api.preview = preview;
  await retry(page);
  await page.waitForFunction(() => document.querySelector('.lsh-preview__box')?.value.includes('交接给 t2'));
  await press(page, submit);
  assert.deepEqual(starts(api).map(r => r.targetId), ['t2']);
  assert.deepEqual(api.jumps, ['t2']);
  assert.deepEqual(api.errors, []);
});

test('mode flags block submission even when a stale sourceAvailable flag is true', async t => {
  const api = service();
  api.preview = request => {
    const result = preview(request);
    result.modes.forEach(m => { m.available = false; m.reason = '没有可整理的对话'; });
    result.selectedTargetId = 't1';
    return result;
  };
  const page = await desktop(t, browser, api);
  const disabled = await page.$eval(submit, node => node.disabled);
  await press(page, submit);
  assert.deepEqual({ disabled, requests: starts(api).length }, { disabled: true, requests: 0 });
});

test('submitting locks the selected payload, does not advertise a fake cancellation and only dispatches once', async t => {
  const api = service();
  let finish;
  api.start = () => new Promise(resolve => { finish = resolve; });
  const page = await desktop(t, browser, api);
  await ready(page);
  await press(page, submit);
  const mode = '[data-role=handoff-compose-mode-context_file]';
  try {
    assert.equal(starts(api).length, 1);
    await press(page, submit);
    if (await page.$(mode)) await press(page, mode);
    assert.equal(api.calls.filter(r => r.op === 'preview').at(-1).mode, 'native_archive');
    assert.doesNotMatch(await page.$eval('.lsh-footer', el => el.innerText), /取消/);
    assert.equal(starts(api).length, 1);
  } finally {
    finish?.({ handoff: task('completed') });
    await settle(page);
  }
  assert.deepEqual(api.jumps, ['t1']);
});

for (const [phase, expectedKind] of [['failed', 'error'], ['delivery_unknown', 'warning']]) {
  test(phase + ' is never reported as a successful start', async t => {
    const api = service();
    api.start = () => {
      api.rows = [task(phase)];
      return { handoff: api.rows[0] };
    };
    const page = await desktop(t, browser, api);
    await ready(page);
    await press(page, submit);
    await page.waitForSelector('.lsh-history-card');
    assert.deepEqual(api.toasts.map(t => t.kind), [expectedKind]);
    assert.deepEqual(api.jumps, []);
    assert.match(await page.$eval('.lsh-history-card', el => el.innerText), new RegExp(phase));
  });
}

test('receipt reconciliation announces completion once and opens only the current target', async t => {
  const api = service();
  api.rows = [task('delivery_unknown')];
  api.reconcile = () => {
    api.rows = [task('completed', 2)];
    return { handoff: api.rows[0], detail: '已送达' };
  };
  const page = await desktop(t, browser, api);
  await press(page, historyTab);
  await press(page, '.lsh-history-card [data-lsh-action="核对回执"]');
  await page.evaluate(() => window.lingerSessionHandoff.refresh());
  assert.deepEqual(api.toasts.map(t => t.kind), ['success']);
  assert.deepEqual(api.jumps, ['t1']);
  assert.equal(await page.$(overlay), null);
});

test('closing the source session invalidates the open transfer without opening another conversation', async t => {
  const api = service();
  const page = await desktop(t, browser, api);
  await ready(page);
  await page.evaluate(() => window.lingerSessionHandoff.setActiveSession('other'));
  assert.equal(await page.$(overlay), null);
  assert.deepEqual(api.jumps, []);
  assert.equal(starts(api).length, 0);
});

test('unchanged polling preserves the preview selection and reading position', async t => {
  const api = service();
  const page = await desktop(t, browser, api);
  await ready(page);
  const result = await page.evaluate(async () => {
    const box = document.querySelector('.lsh-preview__box');
    box.focus();
    box.setSelectionRange(25, 61);
    box.scrollTop = 120;
    const read = n => [n.selectionStart, n.selectionEnd, n.scrollTop, n === document.activeElement];
    const initial = read(box);
    await window.lingerSessionHandoff.refresh();
    return { initial, after: read(document.querySelector('.lsh-preview__box')) };
  });
  assert.ok(result.initial[2] > 0);
  assert.deepEqual(result.after, result.initial);
});

test('late status snapshots and older events cannot erase or roll back a new live task', async t => {
  const api = service();
  const page = await desktop(t, browser, api);
  let release, observed;
  const requested = new Promise(resolve => { observed = resolve; });
  api.status = () => new Promise(resolve => { release = resolve; observed(); });
  const pending = page.evaluate(() => window.lingerSessionHandoff.refresh());
  await requested;
  await page.evaluate(row => window.emitTask(row), task('waiting_target', 5));
  release({ handoffs: [] });
  await pending;
  const current = () => page.evaluate(() => document.querySelector('.lsh-banner:not([hidden])')?.innerText || '');
  assert.match(await current(), /waiting_target/);
  await page.evaluate(row => window.emitTask(row), task('delivery_unknown', 3));
  assert.match(await current(), /waiting_target/);
  await page.evaluate(row => window.emitTask(row), task('completed', 6));
  await page.evaluate(row => window.emitTask(row), task('waiting_target', 5));
  assert.equal(await current(), '');
  assert.deepEqual(api.jumps, ['t1']);
});

test('history fetch failure cannot masquerade as empty history and is retryable', async t => {
  const api = service();
  api.status = () => { throw new Error('状态服务暂时离线'); };
  const page = await desktop(t, browser, api);
  await press(page, historyTab);
  const body = await page.$eval('.lsh-body', el => el.innerText);
  assert.doesNotMatch(body, /暂无会话转移记录/);
  assert.match(body, /离线|失败|无法|重试/);
  api.status = () => ({ handoffs: [task('waiting_target')] });
  await retry(page);
  await page.waitForSelector('.lsh-history-card');
  assert.match(await page.$eval('.lsh-history-card', el => el.innerText), /waiting_target/);
});

test('an in-flight delivery does not offer a cancel action and queued work still does', async t => {
  const api = service();
  api.rows = [task('delivering')];
  const page = await desktop(t, browser, api);
  await press(page, historyTab);
  const hasCancel = () => page.$$eval('.lsh-history-card button', nodes =>
    nodes.some(el => !el.disabled && el.textContent.includes('取消')));
  assert.equal(await hasCancel(), false);
  api.rows = [task('waiting_target', 2)];
  await page.evaluate(() => window.lingerSessionHandoff.refresh());
  assert.equal(await hasCancel(), true);
});

test('Escape restores the invoking control without sending a transfer', async t => {
  const api = service();
  const page = await desktop(t, browser, api);
  await ready(page);
  await page.keyboard.press('Escape');
  assert.equal(await page.$(overlay), null);
  assert.equal(await page.evaluate(() => document.activeElement.id), 'open');
  assert.equal(starts(api).length, 0);
});
