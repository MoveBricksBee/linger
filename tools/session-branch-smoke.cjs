// Real desktop rendering with IPC fixtures; no live sessions are changed.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const root = path.join(__dirname, '../frontend');
const settings = fs.readFileSync(path.join(__dirname, 'settings-smoke.cjs'), 'utf8');
const responses = new Function(settings.slice(settings.indexOf('const settingsJson ='), settings.indexOf('const stubJs =')) + '\nreturn responses;')();
const session = (id, workspace, source = 'authoritative') => ({ id, platform: 'chatgpt',
  title: id + ' 测试会话', workspace, workspace_source: source, messages: [] });
responses.get_state.sessions = [session('chatgpt-a', 'C:\\projects\\alpha\\'),
  session('chatgpt-b', 'C:/worktrees/beta'), session('chatgpt-none', 'C:/plain'),
  session('chatgpt-reported', 'C:/untrusted', 'reported')];
responses.get_state.activeSessionId = 'chatgpt-a';
responses.get_state.bridgeCwd = 'C:/wrong-process-cwd';
const stub = `
localStorage.clear(); localStorage.setItem('linger:client-engine', 'chatgpt');
window.__responses = ${JSON.stringify(responses)};
window.__branches = {'c:/projects/alpha':'main', 'c:/worktrees/beta':'feat/beta'};
window.__calls = []; window.__held = [];
const listeners = new Map(); let counter = 1;
window.__emitState = () => { for (const [id, row] of listeners) if (row.event === 'linger:state')
  window['_cb' + row.handler]({event: row.event, id, payload: structuredClone(window.__responses.get_state)}); };
window.__select = id => { window.__responses.get_state.activeSessionId = id; window.__emitState(); };
window.__TAURI_INTERNALS__ = {
  invoke: async (cmd, payload) => {
    window.__calls.push([cmd, payload]);
    if (cmd === 'plugin:event|listen') { const id = counter++; listeners.set(id, payload); return id; }
    if (cmd === 'plugin:event|unlisten') { listeners.delete(payload.eventId); return null; }
    if (cmd === 'set_active_session') { window.__select(payload.id); return null; }
    if (cmd === 'linger_workspace_branches') {
      const value = structuredClone(window.__branches);
      if (window.__hold) return new Promise(resolve => window.__held.push(() => resolve(value)));
      if (window.__fail) throw Error('branch lookup failed');
      return value;
    }
    return structuredClone(window.__responses[cmd] ?? null);
  },
  transformCallback: cb => { const id = counter++; window['_cb' + id] = cb; return id; },
  metadata: {currentWindow:{label:'linger-authorized-main'},currentWebview:{label:'linger-authorized-main'}},
  plugins: {path:{sep:'\\\\',delimiter:';'}}
};`;
const server = http.createServer((req, res) => {
  const name = new URL(req.url, 'http://localhost').pathname;
  if (name === '/fixture.js') { res.setHeader('content-type', 'text/javascript'); return res.end(stub); }
  const file = path.join(root, name === '/' ? 'index.html' : name.slice(1));
  if (!file.startsWith(root + path.sep) || !fs.existsSync(file)) { res.statusCode = 404; return res.end(); }
  res.setHeader('content-type', file.endsWith('.js') ? 'text/javascript' : file.endsWith('.css') ? 'text/css' : 'text/html');
  let content = fs.readFileSync(file);
  if (name === '/') content = content.toString().replace('<head>', '<head><script src="/fixture.js"></script>');
  res.end(content);
});
(async () => {
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
    headless: true, args: ['--no-first-run', '--disable-gpu'] });
  try {
    const page = await browser.newPage(), errors = [];
    page.on('pageerror', e => errors.push(e.message));
    page.setDefaultTimeout(12000);
    await page.setViewport({width:1280,height:820});
    await page.goto('http://127.0.0.1:' + server.address().port, {waitUntil:'networkidle2'});
    const badge = '.linger-ui-main__session-branch';
    const waitBranch = name => page.waitForFunction((selector, name) =>
      document.querySelector(selector)?.textContent === name, {}, badge, name);
    const select = id => page.$eval('.linger-ui-sidebar__item[data-session-id="' + id + '"]', el => el.click());
    const refresh = () => page.evaluate(() => window.dispatchEvent(new Event('focus')));
    const absent = () => page.waitForFunction(selector => !document.querySelector(selector), {}, badge);
    await waitBranch('main');
    assert.match(await page.$eval(badge, el => el.title), /C:\\projects\\alpha\\\n当前分支：main/);
    assert.equal(await page.$eval(badge, el => el.getAttribute('aria-label')), '当前分支：main');
    assert.deepEqual(await page.evaluate(() => window.__calls.filter(c => c[0] === 'linger_workspace_branches')[0][1].paths), ['C:\\projects\\alpha\\']);
    await select('chatgpt-b'); await waitBranch('feat/beta');
    // Ordinary state updates must not clear/refetch a stable workspace badge.
    const stableCalls = await page.evaluate(() => window.__calls.filter(c => c[0] === 'linger_workspace_branches').length);
    await page.evaluate(() => {
      window.__responses.get_state.sessions[1].title = '重命名后的会话'; window.__emitState();
    });
    await page.waitForFunction(() => document.querySelector('.linger-ui-main__session-title')?.textContent === '重命名后的会话');
    await waitBranch('feat/beta');
    assert.equal(await page.evaluate(() => window.__calls.filter(c => c[0] === 'linger_workspace_branches').length), stableCalls);
    // A checkout change refreshes without any new session state frame.
    await page.evaluate(() => { window.__branches['c:/worktrees/beta'] = 'fix/polled'; });
    await waitBranch('fix/polled');
    // Late response from the previous session must not paint on the next one.
    await page.evaluate(() => { window.__hold = true; });
    await refresh();
    await page.waitForFunction(() => window.__held.length > 0);
    await page.evaluate(() => { window.__hold = false; });
    await select('chatgpt-a'); await waitBranch('main');
    await page.evaluate(() => window.__held.shift()());
    await waitBranch('main');
    await select('chatgpt-none'); await absent();
    const before = await page.evaluate(() => window.__calls.filter(c => c[0] === 'linger_workspace_branches').length);
    await select('chatgpt-reported'); await absent();
    assert.equal(await page.evaluate(() => window.__calls.filter(c => c[0] === 'linger_workspace_branches').length), before);
    await select('chatgpt-a'); await waitBranch('main');
    // Workspace rebinding for the same conversation must invalidate the badge.
    await page.evaluate(() => {
      window.__responses.get_state.sessions[0].workspace = 'C:/worktrees/beta'; window.__emitState();
    });
    await waitBranch('fix/polled');
    for (const value of ['bad\nname', 'x'.repeat(241)]) {
      await page.evaluate(value => { window.__branches['c:/worktrees/beta'] = value; }, value);
      await refresh(); await absent();
    }
    const long = 'feat/<b>安全文本</b>/' + 'long-branch-'.repeat(14);
    await page.evaluate(value => { window.__branches['c:/worktrees/beta'] = value; }, long);
    await refresh(); await waitBranch(long);
    assert.equal(await page.$eval(badge, el => el.querySelector('b')), null, 'Branch is text, never HTML');
    for (const width of [1280, 800]) {
      await page.setViewport({width,height:820});
      const layout = await page.$eval('.linger-ui-main__header', header => {
        const badge = header.querySelector('.linger-ui-main__session-branch').getBoundingClientRect();
        const toolbar = header.querySelector('.linger-ui-main__toolbar').getBoundingClientRect();
        const name = header.querySelector('.linger-ui-main__branch-name');
        return {width:badge.width, right:badge.right, toolbar:toolbar.left,
          ellipsis:getComputedStyle(name).textOverflow, overflow:name.scrollWidth > name.clientWidth};
      });
      assert(layout.width > 30 && layout.width <= 261);
      assert(layout.right <= layout.toolbar, 'Branch must not cover toolbar');
      assert.equal(layout.ellipsis, 'ellipsis'); assert(layout.overflow);
    }
    await page.screenshot({path:path.join(process.env.TEMP, 'linger-session-branch.png')});
    await page.evaluate(() => { window.__fail = true; }); await refresh(); await absent();
    await page.evaluate(() => { window.__fail = false; window.__branches['c:/worktrees/beta'] = '0123456'; });
    await refresh(); await waitBranch('0123456');
    await page.evaluate(() => { window.__responses.get_state.sessions = []; window.__select(null); });
    await absent();
    assert.deepEqual(errors, []);
    console.log('PASS session branch: selected workspace, checkout refresh, stale response, non-repo/reported paths, rebinding, validation, escaping, overflow, error recovery, empty selection');
  } finally { await browser.close(); await new Promise(resolve => server.close(resolve)); }
})().catch(error => { console.error(error); process.exitCode = 1; });
