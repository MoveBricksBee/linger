// Exercise the embedded transport with a paginated sidebar and native route
// contexts. No desktop connection, prompt submission or account is needed.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const { test } = require('node:test');
const source = fs.readFileSync(path.join(__dirname, '../src-tauri/src/platforms/chatgpt_desktop_ui.js'), 'utf8');
const target = '01a16939-aa01-7190-9d23-8f68635d9032';
const other = '01a16931-074b-70c1-916f-948cc571b72c';

function fixture(options = {}) {
  let active = options.active || other, pending = null, ticks = 0, inputEvents = 0;
  let dialogOpen = !!options.dialogOpen;
  const navigations = [], sent = [];
  const node = attributes => ({
    getAttribute: key => attributes[key] || '',
    getBoundingClientRect: () => ({ width: 100, height: 50 }),
    closest: () => null,
  });
  class Textarea {
    constructor() { this.tagName = 'TEXTAREA'; this.value = options.draft || ''; }
    get value() { return this.raw || ''; }
    set value(text) { this.raw = text; }
    getBoundingClientRect() { return { width: 100, height: 50 }; }
    getAttribute() { return ''; }
    closest(selector) {
      if (selector.startsWith('[inert]')) return null;
      if (selector.startsWith('[data-composer-placement=')) return options.home ? {} : null;
      return surface;
    }
    focus() {}
    dispatchEvent() { inputEvents++; }
    querySelectorAll() { return []; }
  }
  const box = new Textarea();
  const send = { ...node({ 'aria-label': 'Send' }), click: () => { sent.push({ id: active, text: box.value }); box.value = ''; } };
  const surface = { querySelectorAll: () => [send] };
  const turn = { querySelectorAll: () => [] };
  const user = { textContent: 'previous question', closest: () => turn };
  const main = { ...node({}), isConnected: true,
    hasAttribute: key => key === 'data-codex-history-swipe-page',
    querySelectorAll: selector => selector.includes('user-message') ? [user] : [],
  };
  const router = { navigate: route => {
    navigations.push(route);
    if (options.rejectNavigation) return Promise.reject(Error('thread missing'));
    if (options.throwNavigation) throw Error('navigation unavailable');
    pending = route.slice('/local/'.length);
  } };
  const routerFiber = { memoizedProps: { value: options.noRouter ? {} : { router } } };
  main.__reactFiberTest = { get memoizedProps() {
    return { value: { routeKind: options.home ? 'home' : 'local-thread', conversationId: active } };
  }, return: routerFiber };
  const staleRow = { ...node({ 'data-app-action-sidebar-thread-id': 'local:' + other }),
    click: () => { throw Error('Stale unrelated sidebar row was clicked'); },
  };
  const document = { querySelectorAll(selector) {
    if (selector === "[role='dialog'], [role='alertdialog']") return dialogOpen ? [{
      ...node({ role: 'dialog' }),
      click: () => { throw Error('Native confirmations require the user to choose'); },
    }] : [];
    if (selector === "[role='dialog'], [role='alertdialog']") return [];
    if (selector === '[data-codex-history-swipe-page], main') return [main];
    if (selector === '[data-codex-composer]') return options.noComposer ? [] : [box];
    if (selector.startsWith('textarea')) return [];
    if (selector.includes('sidebar-thread')) return [staleRow];
    throw Error('Unexpected selector: ' + selector);
  } };
  const context = { window: {}, document, HTMLTextAreaElement: Textarea, HTMLInputElement: Textarea,
    Event: class {}, Date: class extends Date { static now() { return ticks * 100; } },
    setTimeout: callback => {
      ticks++;
      if (options.dialogAfterTicks && ticks >= options.dialogAfterTicks) dialogOpen = true;
      if (pending && !options.stalePage && ticks >= (options.mountAfterTicks || 3)) {
        active = options.wrongThread ? other : pending;
        pending = null;
      }
      if (options.drift && ticks === options.drift) active = other;
      callback();
    },
  };
  return { ui: vm.runInNewContext(source, context), box, main,
    stats: () => ({ active, inputEvents, navigations, sent }) };
}

test('desktop and phone resume an old thread absent from the visible sidebar', async () => {
  for (const phone of [false, true]) {
    const f = fixture({ draft: 'keep desktop draft', mountAfterTicks: 15 });
    const result = await f.ui.send({ threadId: target, text: '手机端如何使用', focus: 'thread', phone });
    assert.equal(result.ok, true);
    assert.equal(result.threadId, target);
    assert.deepEqual(f.stats().navigations, ['/local/' + target]);
    assert.deepEqual(f.stats().sent, [{ id: target, text: '手机端如何使用' }]);
    assert.equal(f.box.value, 'keep desktop draft');
  }
});

test('the already open native page takes precedence over an unrelated sidebar highlight', async () => {
  const f = fixture({ active: target });
  assert.equal((await f.ui.send({ threadId: target, text: 'followup', focus: 'thread', phone: true })).ok, true);
  assert.deepEqual(f.stats().navigations, []);
  assert.equal(f.stats().sent[0].id, target);
  assert.equal(f.ui.resolveThread({ threadId: target }).threadId, target);
  assert.equal(f.ui.resolveThread({ threadId: other }).ok, false);
});

test('recovery and model-change preparation open the same exact older thread', async () => {
  for (const method of ['recover', 'prepareModelChange']) {
    const f = fixture();
    const result = await f.ui[method]({ threadId: target, text: 'previous question' });
    assert.equal(result.ok, true, method);
    assert.deepEqual(f.stats().navigations, ['/local/' + target]);
    assert.equal(f.stats().inputEvents, 0);
    assert.deepEqual(f.stats().sent, []);
  }
});

test('navigation failures, stale pages and missing editors never write or submit', async () => {
  for (const options of [{ noRouter: true }, { rejectNavigation: true }, { throwNavigation: true },
    { stalePage: true }, { wrongThread: true }, { noComposer: true }, { home: true }, { drift: 3 }]) {
    const f = fixture({ ...options, draft: 'untouched' });
    const result = await f.ui.send({ threadId: target, text: 'must not send', focus: 'thread', phone: true });
    assert.equal(result.ok, false, JSON.stringify(options));
    assert.equal(f.stats().inputEvents, 0, JSON.stringify(options));
    assert.equal(f.box.value, 'untouched');
    assert.deepEqual(f.stats().sent, []);
  }
});

test('native confirmations are reported before and during exact-thread navigation', async () => {
  for (const options of [{ dialogOpen: true }, { dialogAfterTicks: 2 }]) {
    for (const action of [ui => ui.openThread(target),
      ui => ui.send({ threadId: target, text: 'unsent', focus: 'thread', phone: true }),
      ui => ui.send({ threadId: target, text: 'unsent', focus: 'thread', phone: false }),
      ui => ui.prepareModelChange({ threadId: target }),
      ui => ui.recover({ threadId: target, text: 'previous question' })]) {
      const f = fixture({ ...options, draft: 'untouched' });
      assert.equal((await action(f.ui)).reason, 'native-dialog-open');
      assert.equal(f.stats().inputEvents, 0);
      assert.equal(f.box.value, 'untouched');
      assert.deepEqual(f.stats().sent, []);
      if (options.dialogOpen) assert.deepEqual(f.stats().navigations, []);
    }
  }
});

test('unbound IDs and arbitrary route strings are never used as destinations', async () => {
  for (const id of ['mcp-123-1', 'draft-123', 'title of old chat', '../other', target + '?other=1']) {
    const f = fixture();
    assert.equal((await f.ui.send({ threadId: id, text: 'must not send', focus: 'thread', phone: true })).ok, false);
    assert.deepEqual(f.stats().navigations, []);
    assert.equal(f.stats().inputEvents, 0);
  }
});
