// Drive the shipped context menu in a separate browser with a controllable clipboard.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const runtime = require('./decision-test-runtime.cjs');
const frontend = path.resolve(__dirname, '../frontend');
const editor = '.linger-ui-composer__editable';
const menu = '.linger-ui-input-ctx-menu';

async function openFixture(page) {
  const settings = fs.readFileSync(path.join(__dirname, 'settings-smoke.cjs'), 'utf8');
  const responses = new Function(settings.slice(settings.indexOf('const settingsJson ='), settings.indexOf('const stubJs =')) + '\nreturn responses;')();
  const ids = ['clipboard-a', 'clipboard-b'];
  Object.assign(responses.get_state, {
    bridgeConnected: true, activeSessionId: ids[0],
    sessions: ids.map(id => ({id, title: id, platform: 'chatgpt', workspace: 'C:/fixture', workspace_source: 'authoritative', messages: []})),
  });
  responses.get_state.waitSnapshot.sessionRuntimeStatuses = Object.fromEntries(ids.map(id => [id, {status: 'waitingUser'}]));
  const origin = 'http://clipboard.localhost';
  await page.setRequestInterception(true);
  page.on('request', async request => {
    const url = new URL(request.url());
    if (url.origin !== origin) return request.abort();
    const file = path.resolve(frontend, url.pathname === '/' ? 'index.html' : url.pathname.slice(1));
    if (!file.startsWith(frontend + path.sep) || !fs.existsSync(file)) return request.respond({status: 404});
    const mime = {'.js': 'text/javascript', '.css': 'text/css', '.html': 'text/html', '.svg': 'image/svg+xml'};
    await request.respond({contentType: mime[path.extname(file)] || 'application/octet-stream', body: fs.readFileSync(file)});
  });
  await page.evaluateOnNewDocument(responses => {
    localStorage.setItem('linger:client-engine', 'chatgpt');
    let nextId = 0;
    const listeners = new Map();
    window.__TAURI_INTERNALS__ = {
      async invoke(command, args) {
        if (command === 'plugin:event|listen') { listeners.set(++nextId, args); return nextId; }
        if (command === 'plugin:event|unlisten') { listeners.delete(args.eventId); return; }
        if (command === 'set_active_session') {
          responses.get_state.activeSessionId = args.id;
          for (const [id, row] of listeners) if (row.event === 'linger:state') {
            window['_cb' + row.handler]({event: row.event, id, payload: structuredClone(responses.get_state)});
          }
        }
        return structuredClone(responses[command] ?? null);
      },
      transformCallback(fn) { window['_cb' + ++nextId] = fn; return nextId; },
      metadata: {currentWindow: {label: 'linger-authorized-main'}, currentWebview: {label: 'linger-authorized-main'}},
      plugins: {path: {sep: '\\', delimiter: ';'}},
    };
    const deferred = () => new Promise((resolve, reject) => { window.finishClipboard = ok => ok ? resolve('OLD') : reject(Error('fixture clipboard denied')); });
    Object.defineProperty(navigator, 'clipboard', {value: {
      readText: deferred, writeText(text) { window.writtenText = text; return deferred(); },
    }});
    const nativeExec = document.execCommand.bind(document);
    document.execCommand = (cmd, ...args) => {
      window.commands?.push(cmd);
      // Keep the browser's legacy clipboard commands off the host clipboard too.
      if (cmd === 'copy') return true;
      if (cmd === 'cut') return nativeExec('delete');
      if (cmd === 'paste') return nativeExec('insertText', false, 'OLD');
      return nativeExec(cmd, ...args);
    };
  }, responses);
  await page.goto(origin);
  await page.waitForSelector(editor, {visible: true});
}

async function exercise(page, action, change, ok) {
  await page.$eval('.linger-ui-sidebar__item[data-session-id="clipboard-a"]', el => el.click());
  await page.$eval(editor, el => {
    el.focus();
    el.textContent = 'abc';
    el.dispatchEvent(new InputEvent('input', {bubbles: true}));
    const range = document.createRange();
    range.setStart(el.firstChild, 1);
    range.setEnd(el.firstChild, 2);
    const sel = getSelection();
    sel.removeAllRanges(); sel.addRange(range);
    window.finishClipboard = null; window.commands = []; window.writtenText = null;
    el.dispatchEvent(new MouseEvent('contextmenu', {bubbles: true, cancelable: true}));
  });
  await page.waitForSelector(menu);
  await page.$eval(menu + ' .bx-' + action, icon => icon.parentElement.click());
  await page.waitForFunction(() => !!window.finishClipboard);
  if (action !== 'paste') assert.equal(await page.evaluate(() => window.writtenText), 'b');
  if (change === 'typing') await page.keyboard.type('X');
  if (change === 'caret') await page.keyboard.press('ArrowRight');
  if (change === 'composition') await page.$eval(editor, el => el.dispatchEvent(new CompositionEvent('compositionstart', {bubbles: true})));
  if (change === 'switch') {
    await page.$eval('.linger-ui-sidebar__item[data-session-id="clipboard-b"]', el => el.click());
    await page.waitForFunction(editor => document.querySelector(editor).textContent !== 'abc', {}, editor);
    await page.$eval(editor, el => {
      el.focus(); el.textContent = 'next';
      el.dispatchEvent(new InputEvent('input', {bubbles: true}));
      const range = document.createRange(); range.selectNodeContents(el);
      getSelection().removeAllRanges(); getSelection().addRange(range);
    });
  }
  const before = await page.$eval(editor, el => el.textContent);
  await page.evaluate(async ok => {
    window.commands = [];
    window.finishClipboard(ok);
    await new Promise(resolve => setTimeout(resolve, 0));
  }, ok);
  const after = await page.$eval(editor, el => el.textContent);
  const commands = await page.evaluate(() => window.commands);
  if (change === 'composition') await page.$eval(editor, el => el.dispatchEvent(new CompositionEvent('compositionend', {bubbles: true})));
  const label = [action, change, ok ? 'resolved' : 'denied'].join(' / ');
  const unchangedTarget = {paste: 'aOLDc', cut: 'ac', copy: 'abc'};
  assert.equal(after, change === 'none' ? unchangedTarget[action] : before, label);
  if (change !== 'none') assert.deepEqual(commands, [], label + ' must not act on another selection');
  else if (!ok) assert.deepEqual(commands, [action], label + ' should use the native fallback');
}

(async () => {
  const browser = await runtime.puppeteer().launch({executablePath: runtime.browserPath(), headless: true, args: ['--no-first-run']});
  try {
    const page = await browser.newPage();
    page.setDefaultTimeout(8000);
    await openFixture(page);
    const failures = [];
    let count = 0;
    for (const action of ['paste', 'cut', 'copy']) {
      for (const change of ['none', 'typing', 'caret', 'composition', 'switch']) {
        for (const ok of [true, false]) {
          count++;
          try { await exercise(page, action, change, ok); }
          catch (error) { if (!(error instanceof assert.AssertionError)) throw error; failures.push(error.message); }
        }
      }
    }
    if (failures.length) throw Error(failures.join('\n'));
    console.log('PASS: ' + count + ' desktop context-menu clipboard cases');
  } finally { await browser.close(); }
})().catch(error => { console.error(error); process.exitCode = 1; });
