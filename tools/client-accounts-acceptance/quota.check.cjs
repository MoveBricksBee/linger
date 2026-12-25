'use strict';

const assert = require('node:assert/strict');
const { test } = require('node:test');
const { openFixture, openPicker, current, click, ready } = require('./browser-fixture.cjs');

const button = id => '[data-quota-account-id="' + id + '"]';
const quota = (page, id) => page.$eval(button(id), el => el.closest('.linger-account-quota').innerText);
const reads = fixture => fixture.requests.filter(r => r.command.action === 'refreshQuota').map(r => r.command.id);
const updated = (page, id, text = '63%') => page.waitForFunction((selector, expected) => {
  const refresh = document.querySelector(selector);
  return refresh?.getAttribute('aria-busy') === 'false' &&
    refresh.closest('.linger-account-quota').innerText.includes(expected);
}, {}, button(id), text);

test('missing and expired quotas load serially without blocking account controls or changing selection', async () => {
  let release;
  const delayed = new Promise(resolve => { release = resolve; });
  const quotaDelays = new Map([['B', delayed], ['C', delayed]]);
  const fixture = await openFixture({ quotaFixture: true, deferPhone: true, quotaDelays });
  const { desktop, phone, requests, states, reject } = fixture;
  const state = states.get('chatgpt');
  try {
    await desktop.waitForSelector('[data-quota-account-id][aria-busy=true]');
    assert.match(await quota(desktop, 'A'), /100%/);
    assert.match(await quota(desktop, 'A'), /额度受限/);
    assert.match(await quota(desktop, 'C'), /历史数据/);
    await click(desktop, '.linger-account-refresh');
    await click(desktop, '[data-remove-account-id=A]');
    assert.equal(reads(fixture).length, 1, 'the native host accepts one quota probe at a time');
    release();
    await Promise.all(['B', 'C'].map(id => updated(desktop, id)));
    assert.equal(await desktop.$eval('[data-cancel-remove-id=A]', el => document.activeElement === el), true);
    await desktop.keyboard.press('Escape');
    await click(desktop, '.linger-account-refresh');
    assert.deepEqual(reads(fixture).sort(), ['B', 'C'], 'fresh snapshots are reused');

    const columns = await desktop.$eval(button('B'), el =>
      [...el.closest('.linger-account-quota').querySelectorAll('.linger-account-quota-window')]
        .map(cell => cell.getBoundingClientRect().top));
    assert.equal(columns.length, 2);
    assert.equal(columns[0], columns[1], 'the two quota windows share a row');

    reject.add('chatgpt');
    await desktop.focus(button('B'));
    await desktop.keyboard.press('Enter');
    await updated(desktop, 'B', '暂时无法核验');
    assert.match(await quota(desktop, 'B'), /历史数据/);
    assert.match(await quota(desktop, 'B'), /63%/);
    assert.match(await quota(desktop, 'A'), /100%/);
    reject.delete('chatgpt');
    await click(desktop, button('B'));
    await desktop.waitForFunction(selector => !document.querySelector(selector)
      .closest('.linger-account-quota').innerText.includes('暂时无法核验'), {}, button('B'));
    await updated(desktop, 'B');
    assert.equal(reads(fixture).length, 4);

    // Load the paired phone only after desktop reads settle, with one new cache miss.
    state.accounts[2].quota = { status: 'unknown' };
    state.accounts[2].label = 'a.very.long.account.name.for.the.narrow.screen@example.invalid';
    await fixture.openPhone();
    await updated(phone, 'C');
    await click(phone, button('A'));
    await updated(phone, 'A');
    assert.deepEqual(requests.filter(r => r.surface === 'phone' && r.command.action === 'refreshQuota')
      .map(r => r.command.id), ['C', 'A']);
    assert.equal(state.revision, 1);
    assert.equal(state.activeId, 'A');
    assert.ok(!requests.some(r => ['select', 'auto', 'reorder', 'alignDesktop', 'remove'].includes(r.command.action)));

    for (const dark of [false, true]) {
      await phone.evaluate(dark => {
        document.documentElement.style.setProperty('--linger-ui-surface-elevated', dark ? '#231a29' : '#ffffff');
        document.documentElement.style.setProperty('--linger-ui-text', dark ? '#f5e9f5' : '#1d2638');
        document.documentElement.style.setProperty('--linger-ui-text-secondary', dark ? '#c7b1cb' : '#566174');
        document.documentElement.style.setProperty('--linger-ui-danger-text', dark ? '#ff8582' : '#a42823');
      }, dark);
      for (const width of [320, 390, 430]) {
        await phone.setViewport({ width, height: 820, isMobile: true, hasTouch: true });
        await ready(phone);
        const result = await phone.evaluate(() => ({
          overflow: document.documentElement.scrollWidth > innerWidth,
          cards: [...document.querySelectorAll('.linger-account-quota')].map(el => ({
            overflow: el.scrollWidth > el.clientWidth + 1,
            touch: el.querySelector('[data-quota-account-id]').getBoundingClientRect().height,
          })),
        }));
        assert.equal(result.overflow, false, 'page overflow ' + width);
        assert.equal(result.cards.length, 3);
        assert.ok(result.cards.every(c => !c.overflow && c.touch >= 44), JSON.stringify({ width, dark, ...result }));
      }
    }
  } finally {
    release();
    await fixture.close();
  }
});

test('newly detected accounts get quota and stale replies cannot replace a new revision or client', async () => {
  const quotaDelays = new Map();
  const fixture = await openFixture({ quotaFixture: true, discoverCurrent: true, deferPhone: true, quotaDelays });
  const { desktop, states } = fixture;
  try {
    await Promise.all(['B', 'C', 'D'].map(id => updated(desktop, id)));
    const before = reads(fixture);
    await desktop.evaluate(() => [...document.querySelectorAll('.linger-account-list-actions button')]
      .find(b => b.textContent.trim() === '重新检测').click());
    await desktop.waitForFunction(() => document.querySelector('.linger-account-detection').textContent.includes('已登记'));
    assert.deepEqual(reads(fixture), before, 're-detection coalesces recent successful reads');

    for (const change of ['revision', 'client']) {
      let release;
      quotaDelays.set('C', new Promise(resolve => { release = resolve; }));
      const isProbe = request => request.url().includes('/accounts?') &&
        JSON.parse(request.postData()).action === 'refreshQuota';
      const started = desktop.waitForRequest(isProbe);
      const reply = desktop.waitForResponse(response => isProbe(response.request()));
      try {
        await click(desktop, button('C'));
        await started;
        if (change === 'revision') {
          const state = states.get('chatgpt');
          state.revision++;
          state.accounts[2].quota.primary.remainingPercent = 36;
          state.accounts[2].quota.checkedAt = Date.now();
          await click(desktop, '.linger-account-refresh');
          assert.match(await quota(desktop, 'C'), /36%/);
        } else {
          const item = await openPicker(desktop, 'Claude Code');
          await item.element.click();
          await ready(desktop);
        }
      } finally {
        release();
      }
      await (await reply).json();
      await desktop.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
      if (change === 'revision') {
        assert.match(await quota(desktop, 'C'), /36%/);
      } else {
        assert.equal(await current(desktop), 'claude fixture A');
        assert.equal(await desktop.$('[data-quota-account-id]'), null);
      }
    }
  } finally {
    await fixture.close();
  }
});

test('independent model pools only mute their own exhausted pool and report partial restriction', async () => {
  const fixture = await openFixture({ providerQuotaFixture: true, deferPhone: true });
  const { desktop, states } = fixture;
  try {
    const state = states.get('antigravity');
    const now = Date.now();
    const future = Math.floor(now / 1000) + 7200;
    state.accounts[0].quota = {
      status: 'observed', checkedAt: now,
      windows: [
        { label: 'Gemini Models · 周额度', pool: 'Gemini Models', remainingPercent: 96.7, resetsAt: future },
        { label: 'Gemini Models · 5 小时额度', pool: 'Gemini Models', remainingPercent: 87.8, resetsAt: future },
        { label: 'Claude and GPT models · 周额度', pool: 'Claude and GPT models', remainingPercent: 0, resetsAt: future },
      ],
    };
    state.accounts[1].quota = {
      status: 'observed', checkedAt: now,
      windows: [
        { label: 'Gemini Models · 周额度', pool: 'Gemini Models', remainingPercent: 0, resetsAt: future },
        { label: 'Gemini Models · 5 小时额度', pool: 'Gemini Models', remainingPercent: 87.8, resetsAt: future },
        { label: 'Claude and GPT models · 周额度', pool: 'Claude and GPT models', remainingPercent: 100, resetsAt: future },
      ],
    };
    state.accounts[2].quota = {
      status: 'observed', checkedAt: now,
      windows: [
        { label: 'Gemini Models · 周额度', pool: 'Gemini Models', remainingPercent: 0, resetsAt: future },
        { label: 'Gemini Models · 5 小时额度', pool: 'Gemini Models', remainingPercent: 87.8, resetsAt: future },
        { label: 'Claude and GPT models · 周额度', pool: 'Claude and GPT models', remainingPercent: 0, resetsAt: future },
      ],
    };

    const item = await openPicker(desktop, 'Antigravity');
    assert.ok(item);
    await item.element.click();
    await ready(desktop);

    const inspect = id => desktop.$eval(button(id), el => {
      const card = el.closest('.linger-account-quota');
      const warning = card.querySelector('.linger-account-quota-warning');
      return {
        warningText: warning?.textContent || '',
        warningTone: warning?.dataset.tone || '',
        windows: [...card.querySelectorAll('.linger-account-quota-window')].map(cell => ({
          label: cell.querySelector('.linger-account-quota-value span')?.textContent || '',
          muted: cell.dataset.muted === 'true',
          exhausted: cell.dataset.exhausted === 'true',
        })),
      };
    });

    const a = await inspect('A');
    assert.equal(a.warningText, '部分模型受限');
    assert.equal(a.warningTone, 'partial');
    assert.deepEqual(a.windows, [
      { label: 'Gemini Models · 周额度', muted: false, exhausted: false },
      { label: 'Gemini Models · 5 小时额度', muted: false, exhausted: false },
      { label: 'Claude and GPT models · 周额度', muted: false, exhausted: true },
    ]);

    const b = await inspect('B');
    assert.equal(b.warningText, '部分模型受限');
    assert.equal(b.warningTone, 'partial');
    assert.deepEqual(b.windows, [
      { label: 'Gemini Models · 周额度', muted: false, exhausted: true },
      { label: 'Gemini Models · 5 小时额度', muted: true, exhausted: false },
      { label: 'Claude and GPT models · 周额度', muted: false, exhausted: false },
    ]);

    const c = await inspect('C');
    assert.equal(c.warningText, '额度受限');
    assert.equal(c.warningTone, '');
    assert.deepEqual(c.windows, [
      { label: 'Gemini Models · 周额度', muted: false, exhausted: true },
      { label: 'Gemini Models · 5 小时额度', muted: true, exhausted: false },
      { label: 'Claude and GPT models · 周额度', muted: false, exhausted: true },
    ]);
  } finally {
    await fixture.close();
  }
});
