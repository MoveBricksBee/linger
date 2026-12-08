// Real desktop UI with deferred stop and delete IPC; no live sessions touched.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const puppeteer = require(path.join(require('node:os').tmpdir(), 'linger-mobile-probe/node_modules/puppeteer-core'));
const root = path.join(__dirname, '../frontend');
const settings = fs.readFileSync(path.join(__dirname, 'settings-smoke.cjs'), 'utf8');
const responses = new Function(settings.slice(settings.indexOf('const settingsJson ='), settings.indexOf('const stubJs =')) + '\nreturn responses;')();
responses.get_state.sessions = ['a', 'b'].map(id => ({ id: 'cursor-' + id, platform: 'cursor',
  title: 'Session ' + id, workspace: 'C:/projects/demo', messages: [] }));
responses.get_state.activeSessionId = 'cursor-a';
responses.get_state.bridgeConnected = true;
responses.get_state.waitSnapshot.sessionRuntimeStatuses = {
  'cursor-a': { status: 'waitingUser' }, 'cursor-b': { status: 'waitingUser' },
};
responses.get_state.waitSnapshot.sessionQueueCounts = { 'cursor-a': 1, 'cursor-b': 1 };
const batchSessions = Array.from({ length: 77 }, (_, index) => ({
  id: 'chatgpt-batch-' + index, platform: 'chatgpt', title: '会话 ' + (index + 1),
  workspace: 'C:/projects/linger', workspace_source: 'authoritative', messages: [],
}));
const keptSession = { ...batchSessions[0], id: 'chatgpt-keep', title: '保留的会话', workspace: 'C:/projects/keep' };
const stub = `
const batch = new URLSearchParams(location.search).has('batch');
localStorage.clear(); localStorage.setItem('linger:client-engine', batch ? 'chatgpt' : 'cursor');
window.__responses=${JSON.stringify(responses)}; window.__stops=[];
if (batch) {
  const state = window.__responses.get_state;
  state.sessions = ${JSON.stringify([...batchSessions, keptSession])};
  state.activeSessionId = '${batchSessions[0].id}';
  state.bridgeCwd = '${batchSessions[0].workspace}';
  state.waitSnapshot.sessionRuntimeStatuses = {};
  state.waitSnapshot.sessionQueueCounts = {};
  state.settings.colorTheme = window.__responses.get_local_settings.colorTheme = 'indigoCyan';
}
window.__deletes=[];
const deleteGate = new Promise(resolve => { window.__finishDelete = resolve; });
const listeners=new Map(); let counter=1;
window.__emitState=()=>{for(const [id,row] of listeners) if(row.event==='linger:state')
  window['_cb'+row.handler]({event:row.event,id,payload:structuredClone(window.__responses.get_state)});};
window.__TAURI_INTERNALS__={
  invoke:async(cmd,payload)=>{
    if(cmd==='plugin:event|listen'){const id=counter++;listeners.set(id,payload);return id;}
    if(cmd==='plugin:event|unlisten'){listeners.delete(payload.eventId);return null;}
    if(cmd==='stop_session'){
      window.__stops.push(payload);
      return new Promise((resolve,reject)=>{window.__finishStop=ok=>ok?resolve(null):reject('fixture stop failed');});
    }
    if(cmd==='delete_session' && batch){
      window.__deletes.push(payload.id);
      await deleteGate;
      window.__responses.get_state.sessions = window.__responses.get_state.sessions.filter(row => row.id !== payload.id);
      if (window.__deletes.length === ${batchSessions.length}) window.__emitState();
      return true;
    }
    if(cmd==='set_active_session'){
      window.__responses.get_state.activeSessionId=payload.id;window.__emitState();return null;
    }
    return structuredClone(window.__responses[cmd]??null);
  },
  transformCallback:cb=>{const id=counter++;window['_cb'+id]=cb;return id;},
  metadata:{currentWindow:{label:'linger-authorized-main'},currentWebview:{label:'linger-authorized-main'}},
  plugins:{path:{sep:'\\\\',delimiter:';'}}
};`;
const server = http.createServer((req, res) => {
  const pathname = new URL(req.url, 'http://localhost').pathname;
  if (pathname === '/fixture.js') { res.setHeader('content-type', 'text/javascript; charset=utf-8'); return res.end(stub); }
  const file = path.join(root, pathname === '/' ? 'index.html' : pathname.slice(1));
  if (!file.startsWith(root + path.sep) || !fs.existsSync(file)) { res.statusCode = 404; return res.end(); }
  res.setHeader('content-type', file.endsWith('.js') ? 'text/javascript; charset=utf-8' : file.endsWith('.css') ? 'text/css; charset=utf-8' : file.endsWith('.html') ? 'text/html; charset=utf-8' : 'application/octet-stream');
  let content = fs.readFileSync(file);
  if (pathname === '/') content = content.toString().replace('<head>', '<head><script src="/fixture.js"></script>');
  res.end(content);
});

async function checkBatchDeletion(page, url) {
  const list = '.linger-ui-sidebar__list';
  const rows = `${list} .linger-ui-sidebar__item`;
  const confirm = '.linger-ui-session-confirm-overlay .linger-ui-btn-pri';
  await page.goto(url + '?batch', { waitUntil: 'networkidle2' });
  await page.waitForSelector(`${rows}[data-session-id^="chatgpt-batch-"]`);
  await page.click('.linger-ui-sidebar__batch-manage');
  await page.click('[data-group-key="c:/projects/linger"] .linger-ui-sidebar__group-check');
  await page.evaluate(() => [...document.querySelectorAll('.linger-ui-sidebar__batch-btn')]
    .find(button => button.textContent.includes('删除所选')).click());
  await page.waitForSelector(confirm, { visible: true });
  await page.$eval(list, el => { el.scrollTop = 420; });
  await page.click(confirm);
  await page.waitForFunction(() => window.__deletes.length === 1);
  await page.waitForSelector('.linger-ui-session-confirm-overlay', { hidden: true });

  for (const scrollTop of [420, 1200]) {
    const layout = await page.$eval(list, async (el, scrollTop) => {
      el.scrollTop = scrollTop;
      await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
      const bounds = el.getBoundingClientRect();
      const pending = [...el.querySelectorAll('.linger-ui-sidebar__item[data-deleting="1"]')];
      const visible = pending.find(row => {
        const rect = row.getBoundingClientRect();
        return rect.top > bounds.top + 40 && rect.bottom < bounds.bottom;
      });
      const spinner = visible && getComputedStyle(visible, '::after');
      const stickyHead = el.querySelector('.linger-ui-sidebar__group-head');
      return {
        offscreen: pending.some(row => row.getBoundingClientRect().bottom < bounds.top),
        pending: pending.length,
        visible: !!visible,
        clipped: getComputedStyle(el).overflowY === 'auto',
        rowSpinner: !!spinner && spinner.content === '""' && spinner.position === 'absolute',
        belowStickyHead: !!spinner && Number(spinner.zIndex) < Number(getComputedStyle(stickyHead).zIndex),
        escaped: [...document.querySelectorAll('body > [data-linger-row-spin]')].some(spin => {
          const rect = spin.getBoundingClientRect();
          return rect.height > 0 && rect.bottom > 0 && rect.top < innerHeight &&
            (rect.top < bounds.top || rect.bottom > bounds.bottom);
        }),
      };
    }, scrollTop);
    assert.equal(layout.escaped, false, 'Pending spinners must not cover the sidebar header or footer');
    assert.deepEqual(layout, { offscreen: true, pending: batchSessions.length, visible: true, clipped: true,
      rowSpinner: true, belowStickyHead: true, escaped: false });
  }
  const screenshotPath = process.argv[2];
  if (screenshotPath) await page.screenshot({ path: screenshotPath });
  await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
  assert.equal(await page.$eval(`${rows}[data-deleting="1"]`, row => getComputedStyle(row, '::after').animationName), 'none');
  await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'no-preference' }]);

  await page.evaluate(() => window.__finishDelete());
  await page.waitForFunction(() => !document.querySelector('.linger-ui-session-confirm-overlay, [data-deleting="1"]'));
  assert.deepEqual(await page.$$eval(rows, elements => elements.map(row => row.dataset.sessionId)), [keptSession.id]);
  assert.deepEqual(await page.evaluate(() => window.__deletes.toSorted()), batchSessions.map(row => row.id).sort());
}

(async () => {
  let browser;
  try {
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    browser = await puppeteer.launch({ executablePath: process.env.CHROME_PATH || 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
      headless: true, windowsHide: true, args: ['--no-first-run', '--disable-gpu'] });
    const page = await browser.newPage(), errors = [];
    page.on('pageerror', error => errors.push(error.message));
    page.setDefaultTimeout(10000);
    await page.setViewport({ width: 1280, height: 820 });
    const url = 'http://127.0.0.1:' + server.address().port;
    await checkBatchDeletion(page, url);
    await page.goto(url, { waitUntil: 'networkidle2' });
    const stop = '.linger-ui-main__tool-btn--stop';
    const loading = () => page.$$eval('[data-deleting="1"][data-session-id]', rows => rows.map(row => row.dataset.sessionId));
    await page.waitForSelector(stop);
    await page.click(stop);
    assert.deepEqual(await loading(), [], 'Arming confirmation does not show loading');
    assert.equal(await page.evaluate(() => window.__stops.length), 0);
    await page.click(stop);
    await page.waitForFunction(() => document.querySelector('[data-session-id="cursor-a"][data-deleting="1"]'));
    assert.deepEqual(await loading(), ['cursor-a'], 'Only the interrupted session shows loading');
    assert.equal(await page.$eval(stop, el => el.disabled), true, 'Repeated stop disabled');
    const pendingRow = '[data-session-id="cursor-a"][data-deleting="1"]';
    const firstAngle = await page.$eval(pendingRow, el => getComputedStyle(el, '::after').transform);
    await page.waitForFunction((selector, angle) => {
      const transform = getComputedStyle(document.querySelector(selector), '::after').transform;
      return transform !== 'none' && transform !== angle;
    }, {}, pendingRow, firstAngle);
    await page.click('.linger-ui-sidebar__toggle[aria-label="收起会话侧栏"]');
    const compactRow = `.linger-ui-sidebar-mini ${pendingRow}`;
    await page.waitForSelector(compactRow);
    assert.equal(await page.$eval(compactRow, row => getComputedStyle(row, '::after').width), '10px');
    await page.click('.linger-ui-sidebar__toggle[aria-label="展开会话侧栏"]');
    await page.waitForSelector(`.linger-ui-sidebar__list ${pendingRow}`);
    await page.click('.linger-ui-sidebar__item[data-session-id="cursor-b"]');
    await page.waitForFunction(() => window.__responses.get_state.activeSessionId === 'cursor-b');
    assert.deepEqual(await loading(), ['cursor-a'], 'Switching sessions keeps loading on original row');
    assert.equal(await page.evaluate(() => window.__stops.length), 1);
    // Delayed backend state: a successful IPC must not clear the still-visible row.
    await page.$eval('[data-filter="waitingUser"]', chip => {
      if (chip.getAttribute('aria-checked') !== 'true') chip.click();
    });
    await page.waitForSelector('[data-filter="waitingUser"][aria-checked="true"]');
    await page.evaluate(() => window.__finishStop(true));
    await page.evaluate(() => new Promise(resolve => setTimeout(resolve, 8200)));
    assert.deepEqual(await loading(), ['cursor-a'], 'Loading survives command completion and delays beyond eight seconds');
    await page.evaluate(() => {
      const row = document.querySelector('[data-session-id="cursor-a"]');
      window.__removedWhileLoading = false;
      window.__rowObserver = new MutationObserver(() => {
        if (!row.isConnected) {
          window.__removedWhileLoading = row.getAttribute('data-deleting') === '1';
          window.__rowObserver.disconnect();
        }
      });
      window.__rowObserver.observe(document.querySelector('.linger-ui-sidebar__list'), { childList: true, subtree: true });
      delete window.__responses.get_state.waitSnapshot.sessionRuntimeStatuses['cursor-a'];
      delete window.__responses.get_state.waitSnapshot.sessionQueueCounts['cursor-a'];
      window.__emitState();
    });
    await page.waitForFunction(() => !document.querySelector('[data-session-id="cursor-a"]'));
    assert.equal(await page.evaluate(() => window.__removedWhileLoading), true, 'Loading lasts until the row is actually removed');
    await page.waitForFunction(() => !document.querySelector('[data-deleting="1"]'));
    assert.equal(await page.$('[data-linger-row-spin]'), null);
    await page.click(stop); await page.click(stop);
    await page.waitForFunction(() => document.querySelector('[data-session-id="cursor-b"][data-deleting="1"]'));
    await page.evaluate(() => window.__finishStop(false));
    await page.waitForFunction(() => !document.querySelector('[data-deleting="1"]'));
    assert.equal(await page.$eval(stop, el => el.disabled), false, 'Failure clears pending state');
    await page.evaluate(() => Array.from(document.querySelectorAll('.linger-ui-sidebar__status-chip'))
      .find(el => el.querySelector('.linger-ui-sidebar__status-chip-label').textContent === '全部').click());
    assert.equal(await page.$$eval('[data-session-id]', rows => rows.filter(el => /^cursor-[ab]$/.test(el.dataset.sessionId)).length), 2,
      'Interrupt loading does not delete sessions');
    await page.click(stop); await page.click(stop);
    await page.waitForFunction(() => document.querySelector('[data-session-id="cursor-b"][data-deleting="1"]'));
    await page.evaluate(() => {
      window.__finishStop(true);
      delete window.__responses.get_state.waitSnapshot.sessionRuntimeStatuses['cursor-b'];
      delete window.__responses.get_state.waitSnapshot.sessionQueueCounts['cursor-b'];
      window.__emitState();
    });
    await page.waitForFunction(() => !document.querySelector('[data-deleting="1"]'));
    assert.ok(await page.$('[data-session-id="cursor-b"]'), 'All filter keeps the stopped row without leaving a permanent spinner');
    assert.deepEqual(errors, [], 'No UI runtime errors');
    console.log('Sidebar loading passed: 77 batch deletions clipped during scroll, reduced motion, stop animation, delayed state, removal and failure cleanup.');
  } finally {
    if (browser) await browser.close();
    server.close();
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
