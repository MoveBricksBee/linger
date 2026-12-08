// Exercise the shipped desktop sidebar with IPC fixtures; sends no prompts.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const puppeteer = require(path.join(require('node:os').tmpdir(), 'linger-mobile-probe/node_modules/puppeteer-core'));
const root = process.env.LINGER_SIDEBAR_FIXTURE_ROOT ? path.resolve(process.env.LINGER_SIDEBAR_FIXTURE_ROOT) : path.join(__dirname, '../frontend');
const output = process.argv[2] ? path.resolve(process.argv[2]) : null;
if (output) fs.mkdirSync(output, { recursive: true });
const sidebarSource = fs.readFileSync(path.join(root, 'assets/AppShell-BD2qs8dX.js'), 'utf8');
const compactSource = sidebarSource.match(/function lingerSidebarCompactCount\(value\) \{[\s\S]*?\n\}/);
assert.ok(compactSource, 'Compact counter helper exists in the shipped source');
const compactCounter = new Function('return ' + compactSource[0])();
assert.deepEqual([-1, 0, 99, 100, 99999].map(compactCounter), ['0', '0', '99', '99+', '99+']);
const settings = fs.readFileSync(path.join(__dirname, 'settings-smoke.cjs'), 'utf8');
const responses = new Function(settings.slice(settings.indexOf('const settingsJson ='), settings.indexOf('const stubJs =')) + '\nreturn responses;')();
responses.read_dir_tree = [];
responses.mirror_subscribe = { seq: 0, order: [], blocks: {} };
responses.check_mcp_installed = { installed: true };
responses.install_mcp = { mcpPath: 'fixture', installed: true };
responses.linger_account_quota = { percent: 99, chatgpt: { plan: 'pro', primary: {
  usedPercent: 23, windowDurationMins: 10080, resetsAt: 1793513443 }, updatedAt: Date.now() } };
const makeSession = (id, project, platform = 'chatgpt') => ({ id, platform, title: project + ' chat',
  workspace: 'C:/projects/' + project, workspace_source: 'authoritative',
  messages: [{ id: 'base-' + id, role: 'assistant', body: 'Earlier fixture answer', ts: 1 }] });
responses.get_state.sessions = [makeSession('chatgpt-a', 'alpha'), makeSession('chatgpt-b', 'beta'),
  makeSession('chatgpt-z', 'zeta'), makeSession('cursor-d', 'delta', 'cursor')];
responses.get_state.activeSessionId = 'chatgpt-a';
responses.get_state.bridgeConnected = true;
responses.get_state.bridgeCwd = 'C:/projects/zeta';
responses.get_state.waitSnapshot.sessionRuntimeStatuses = {
  'chatgpt-a': { status: 'replying', label: '回复中' },
  'chatgpt-z': { status: 'replying', label: '回复中' },
};
const key = 'linger.sidebar.groupOrder.chatgpt.v1';
const legacyKey = 'linger.sidebar.groupOrder.v1';
const groupKey = name => 'c:/projects/' + name;
const legacy = ['zeta', 'beta', 'alpha', 'delta'].map(groupKey);
if (process.env.LINGER_SIDEBAR_MARK_ALL_READ_ONLY === '1') {
  responses.get_state.settings.mobileAccountEmail = 'fixture@example.test';
  responses.get_local_settings.mobileAccountEmail = 'fixture@example.test';
  responses.mobile_account_list = { ok:true, revision:1, activeAccountId:'fixture', accounts:[
    { id:'fixture', userId:'fixture-user', email:'fixture@example.test', active:true, status:'saved', lastUsedAt:2 },
    { id:'other', userId:'other-user', email:'other@example.test', active:false, status:'saved', lastUsedAt:1 }
  ] };
}
if (process.env.LINGER_SIDEBAR_WORKFLOW_ONLY === '1') {
  const runsDir = 'c:/fixture/linger/workflow-runs';
  responses.get_state.workflowProjectGroups = {dataDirs: ['c:/fixture/linger'],
    projects: {'workspace-1': 'C:/projects/alpha', 'workspace-2': 'C:/projects/beta'}};
  for (const [id, cwd] of [['chatgpt-review', 'workspace-1/evidence/step-review'], ['chatgpt-repair', 'workspace-2/repair']]) {
    responses.get_state.sessions.push({...makeSession(id, 'workflow'), workspace: runsDir + '/' + cwd});
  }
}
const stub = `
if (!sessionStorage.seeded) {
  localStorage.clear(); sessionStorage.seeded = '1';
  localStorage.setItem('linger:client-engine','chatgpt');
  localStorage.setItem('linger.sidebar.unread.v1', JSON.stringify(['chatgpt-b', 'cursor-d']));
  localStorage.setItem('${legacyKey}',${JSON.stringify(JSON.stringify(legacy))});
  if (${process.env.LINGER_SIDEBAR_WORKFLOW_ONLY === '1'}) {
    localStorage.setItem('linger.sidebar.workspaceStamp.v1', JSON.stringify({
      'chatgpt-archived': {path:'C:/fixture/linger/workflow-runs/workspace-2/review', source:'authoritative'}
    }));
  }
}
window.__responses=${JSON.stringify(responses)};
const savedReplies=JSON.parse(sessionStorage.getItem('unreadFixtureReplies')||'{}');
for(const row of window.__responses.get_state.sessions) {
  if(savedReplies[row.id]) row.messages=savedReplies[row.id];
}
window.__calls=[];
const listeners=new Map(); let counter=1;
window.__emitState=()=>{for(const [id,row] of listeners) if(row.event==='linger:state')
  window['_cb'+row.handler]({event:row.event,id,payload:structuredClone(window.__responses.get_state)});};
window.__emitReply=(payload, { persist = true } = {})=>{
  const session=window.__responses.get_state.sessions.find(row=>row.id===payload.sessionId);
  if(persist&&session&&payload.messageId&&!session.messages.some(row=>row.id===payload.messageId)) {
    session.messages.push({id:payload.messageId,role:'assistant',body:'New fixture answer',ts:Date.now()});
    savedReplies[session.id]=session.messages;
    sessionStorage.setItem('unreadFixtureReplies',JSON.stringify(savedReplies));
    window.__emitState();
  }
  for(const [id,row] of listeners) if(row.event==='linger:reply')
    window['_cb'+row.handler]({event:row.event,id,payload});
};
window.__TAURI_INTERNALS__={
  invoke:async(cmd,payload)=>{
    window.__calls.push([cmd,payload]);
    if(cmd==='plugin:event|listen'){ const id=counter++; listeners.set(id,payload); return id; }
    if(cmd==='plugin:event|unlisten'){listeners.delete(payload.eventId);return null;}
    if(cmd==='set_active_session'){
      window.__responses.get_state.activeSessionId=payload.id;window.__emitState();return null;
    }
    if(cmd==='linger_create_chatgpt_desktop_session'){
      const session={id:'chatgpt-draft-fixture-'+counter++,platform:'chatgpt',title:'New draft',
        workspace:payload.cwd,workspace_source:'authoritative',draft:true,pageThreadId:'',messages:[]};
      window.__responses.get_state.sessions.push(session);window.__emitState();
      return {ok:true,engine:'chatgpt',sessionId:session.id,draft:true,threadId:''};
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

(async () => {
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const browser = await puppeteer.launch({ executablePath: process.env.CHROME_PATH || 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
    windowsHide: true, headless: true, args: ['--no-first-run', '--disable-gpu'] });
  const page = await browser.newPage(), errors = [];
  page.on('pageerror', error => errors.push(error.message));
  page.on('console', async msg => {
    if (!['error', 'warn'].includes(msg.type())) return;
    for (const arg of msg.args()) {
      const detail = await arg.evaluate(value => value instanceof Error ? value.stack : String(value)).catch(() => '');
      if (/TypeError|ReferenceError|Unhandled error|not iterable/.test(detail)) errors.push(detail);
    }
  });
  page.setDefaultTimeout(10000);
  await page.setViewport({ width: 1280, height: 820 });
  const groups = () => page.$$eval('.linger-ui-sidebar__group-head', rows => rows.map(row => row.dataset.groupKey));
  const saved = () => page.evaluate(key => JSON.parse(localStorage.getItem(key)), key);
  const waitGroups = expected => page.waitForFunction(expected =>
    JSON.stringify(Array.from(document.querySelectorAll('.linger-ui-sidebar__group-head'), row => row.dataset.groupKey)) === JSON.stringify(expected), {}, expected);
  const drag = async (from, over) => {
    const selector = name => '.linger-ui-sidebar__group-head[data-group-key="' + groupKey(name) + '"]';
    const a = await page.$eval(selector(from), el => { const r = el.getBoundingClientRect(); return { x: r.x + 65, y: r.y + r.height / 2 }; });
    const b = await page.$eval(selector(over), el => { const r = el.getBoundingClientRect(); return { x: r.x + 65, y: r.y + 3 }; });
    await page.mouse.move(a.x, a.y); await page.mouse.down();
    await page.mouse.move(a.x + 10, a.y); await page.mouse.move(b.x, b.y, { steps: 8 }); await page.mouse.up();
  };
  const filter = value => page.evaluate(label => Array.from(document.querySelectorAll('.linger-ui-sidebar__status-chip'))
    .find(el => el.querySelector('.linger-ui-sidebar__status-chip-label').textContent === label).click(),
    { all: '全部', unread: '未读', waitingUser: '等你', replying: '回复中' }[value]);
  const switchClient = async value => {
    await page.evaluate(value => {
      const trigger = Array.from(document.querySelectorAll('.base-select')).find(el => /ChatGPT|Cursor/.test(el.textContent));
      if (!trigger) throw Error('Client selector unavailable');
      (trigger.querySelector('.base-select__trigger') || trigger).click();
    }, value);
    await page.waitForSelector('.linger-client-picker__item[data-value="' + value + '"]');
    await page.click('.linger-client-picker__item[data-value="' + value + '"]');
  };
  try {
    await page.goto('http://127.0.0.1:' + server.address().port, { waitUntil: 'networkidle2' });
    // Startup locates the active conversation in its real runtime status.
    await page.waitForSelector('.linger-ui-sidebar__status-chip[aria-checked="true"]');
    if (await page.$eval('.linger-ui-sidebar__status-chip[aria-checked="true"]', el => el.dataset.filter) !== 'all') {
      await filter('all');
    }
    await waitGroups(legacy);
    if (process.env.LINGER_SIDEBAR_MARK_ALL_READ_ONLY === '1') {
      const trigger = '#linger-account-entry';
      const branch = '[data-account-submenu-trigger]';
      const selectedAccount = '[data-account-select="fixture"]';
      const action = '.linger-accounts__row:has(' + selectedAccount + ') .account-row-actions button';
      const openAccounts = async () => {
        await page.focus(trigger);
        await page.keyboard.press('Enter');
        await page.waitForSelector('.linger-accounts[open] ' + branch);
        await page.focus(branch);
        await page.keyboard.press('ArrowRight');
        await page.waitForSelector(selectedAccount + ':focus');
      };
      await page.evaluate(() => {
        localStorage.setItem('linger.account.unread.other', JSON.stringify({ count:7 }));
        window.__emitReply({ sessionId: 'cursor-d', messageId: 'pending-cursor-d' }, { persist: false });
      });
      await page.waitForFunction(() => window.lingerAccountUnread?.count() === 2);
      await filter('unread');
      await page.waitForSelector('.linger-ui-sidebar__item-unread');
      await openAccounts();
      assert.equal(await page.$eval('[data-account-unread="fixture"]', el => el.textContent), '2 未读');
      assert.equal(await page.$eval('[data-account-unread="other"]', el => el.textContent), '上次 7 未读');
      await page.keyboard.press('ArrowDown');
      await page.waitForSelector(action + ':focus');
      assert.equal(await page.$eval(action, el => el.textContent), '全部标为已读');
      assert.match(await page.$eval(action, el => el.getAttribute('aria-description')), /当前账号所有客户端/);
      if (output) {
        await page.screenshot({ path: path.join(output, 'mark-all-read-account.png') });
      }
      await page.keyboard.press('Enter');
      await page.waitForSelector(action, { hidden:true });
      await page.waitForSelector(selectedAccount + ':focus');
      assert.equal(await page.$eval('[data-account-unread="fixture"]', el => el.textContent), '0 未读');
      assert.equal(await page.$eval('[data-account-unread="other"]', el => el.textContent), '上次 7 未读');
      await page.waitForSelector('[data-filter="all"][aria-checked="true"]');
      const state = await page.evaluate(() => ({
        unread: JSON.parse(localStorage.getItem('linger.sidebar.unread.v1')),
        replies: JSON.parse(localStorage.getItem('linger.sidebar.readReplies.v1')),
        accountUnread: window.lingerAccountUnread.count(),
        active: window.__responses.get_state.activeSessionId,
        mutations: window.__calls.filter(([cmd]) => /set_active_session|submit|send_reply|delete_session|stop_session/.test(cmd))
      }));
      assert.deepEqual(state.unread, [], 'Clears unread across clients, including hidden rows');
      assert.ok(state.replies['chatgpt-b'].includes('base-chatgpt-b'));
      assert.ok(state.replies['cursor-d'].includes('base-cursor-d'));
      assert.ok(state.replies['cursor-d'].includes('pending-cursor-d'), 'Also remembers replies whose state frame has not arrived');
      assert.equal(state.accountUnread, 0, 'The account count follows the cleared list');
      assert.equal(state.active, 'chatgpt-a');
      assert.deepEqual(state.mutations, [], 'Reading does not activate or modify a session');
      assert.equal(await page.$eval('[data-filter="offline"] .linger-ui-sidebar__status-chip-count', el => el.textContent), '1');
      assert.equal(await page.$('.linger-ui-sidebar__item-unread'), null);
      await page.keyboard.press('Escape');
      await page.waitForSelector(branch + ':focus');
      await page.keyboard.press('Escape');
      await page.waitForSelector(trigger + ':focus');
      await page.reload({ waitUntil: 'networkidle2' });
      await page.waitForSelector('[data-filter="unread"]:disabled');
      await openAccounts();
      assert.equal(await page.$(action), null);
      await page.evaluate(() => {
        window.__emitReply({ sessionId: 'chatgpt-b', messageId: 'base-chatgpt-b' });
        window.__emitReply({ sessionId: 'cursor-d', messageId: 'base-cursor-d' });
        window.__emitReply({ sessionId: 'cursor-d', messageId: 'pending-cursor-d' });
      });
      assert.deepEqual(await page.evaluate(() => JSON.parse(localStorage.getItem('linger.sidebar.unread.v1'))), []);
      await page.evaluate(() => window.__emitReply({ sessionId: 'chatgpt-b', messageId: 'after-mark-all-read' }));
      await page.waitForSelector('[data-filter="unread"]:not(:disabled)');
      await page.waitForSelector(action + ':enabled');
      assert.deepEqual(errors, []);
      console.log('Desktop mark all read passed: account submenu, keyboard and focus, cross-client unread, account count, storage, replay and fresh replies.');
      return;
    }
    if (process.env.LINGER_SIDEBAR_WORKFLOW_ONLY === '1') {
      const projectOf = id => page.$eval('[data-session-id="' + id + '"]', row => {
        let head = row.previousElementSibling;
        while (head && !head.dataset.groupKey) head = head.previousElementSibling;
        return head?.dataset.groupKey;
      });
      assert.equal(await projectOf('chatgpt-review'), groupKey('alpha'));
      assert.equal(await projectOf('chatgpt-repair'), groupKey('beta'));
      // The disk stamps survive reload with their real cwd. They must resolve
      // to the same two projects when the sidebar hydrates its cache again.
      await page.reload({waitUntil:'networkidle2'});
      await filter('all');
      await waitGroups(legacy);
      assert.equal(await projectOf('chatgpt-review'), groupKey('alpha'));
      assert.equal(await projectOf('chatgpt-repair'), groupKey('beta'));
      await page.evaluate(() => Object.assign(window.__responses, {
        workflow_list: [], workflow_runs: [], workflow_catalog: {templates: []}
      }));
      await filter('unread');
      await page.click('.linger-ui-sidebar__new-session');
      await page.click('#linger-desktop-create-menu [data-create-mode="workflow"]');
      await page.waitForFunction(() => lingerWorkflows.state.open && !lingerWorkflows.state.loading);
      await page.click('.wf-new-template');
      await page.click('.wf-project-field > button');
      const paths = await page.$$eval('.wf-project-field .wf-option small', rows => rows.map(row => row.textContent));
      assert.deepEqual(paths.map(p => p.toLowerCase()), legacy, 'workflow includes the ordered project groups even while sidebar is filtered');
      await page.click('.wf-project-field .wf-option:last-child');
      assert.equal(await page.evaluate(() => lingerWorkflows.state.definition.workspace), paths.at(-1));
      assert.deepEqual(errors, []);
      console.log('PASS: desktop workflow selects the sidebar project directory, including empty groups and filtered-out projects.');
      return;
    }
    if (process.env.LINGER_SIDEBAR_SORT_ONLY === '1') {
      await page.evaluate(() => {
        const state = window.__responses.get_state;
        state.activeSessionId = null;
        state.sessions = ['waitingUser', 'replying', 'offline'].flatMap((status, kind) =>
          [10, 90, 40].map(ts => ({ id: status + '-' + ts, title: 'Order fixture ' + status + ' ' + ts,
            platform: 'chatgpt', workspace: 'C:/projects/alpha', workspace_source: 'authoritative',
            messages: [{ id: status + '-' + ts + '-m', role: 'assistant', body: 'Order fixture', ts: ts + kind }] })));
        state.waitSnapshot.sessionRuntimeStatuses = Object.fromEntries(state.sessions.map(row =>
          [row.id, { status: row.id.split('-')[0], label: row.id.split('-')[0] }]));
        window.__emitState();
      });
      const rows = () => page.$$eval('.linger-ui-sidebar__item', els => els.map(el => el.dataset.sessionId));
      const expectRows = expected => page.waitForFunction(expected => JSON.stringify(
        [...document.querySelectorAll('.linger-ui-sidebar__item')].map(el => el.dataset.sessionId)) === JSON.stringify(expected), {}, expected);
      const all = [90, 40, 10].flatMap(ts => ['offline', 'replying', 'waitingUser'].map(status => status + '-' + ts));
      await expectRows(all);
      for (const status of ['waitingUser', 'replying', 'offline']) {
        await page.$eval('[data-filter="' + status + '"]', el => el.click());
        await expectRows([90, 40, 10].map(ts => status + '-' + ts));
        await page.$eval('[data-filter="all"]', el => el.click());
        await expectRows(all);
      }
      // A state-only transition must not promote an older conversation.
      await page.evaluate(() => {
        window.__responses.get_state.waitSnapshot.sessionRuntimeStatuses['waitingUser-10'].status = 'replying';
        window.__responses.get_state.sessions.reverse(); window.__emitState();
      });
      await expectRows(all);
      // A new message must promote its conversation on the live state event.
      await page.evaluate(() => {
        window.__responses.get_state.sessions.find(row => row.id === 'waitingUser-10').messages.push(
          { id: 'new-message', role: 'assistant', body: 'Newest reply', ts: 1000 });
        window.__emitState();
      });
      const updated = ['waitingUser-10', ...all.filter(id => id !== 'waitingUser-10')];
      await expectRows(updated);
      await page.$eval('.linger-ui-sidebar__search-input', el => { el.value = 'Order fixture'; el.dispatchEvent(new Event('input', { bubbles: true })); });
      await expectRows(updated);
      await page.click('.linger-ui-sidebar__toggle[aria-label="收起会话侧栏"]');
      await page.waitForFunction(expected => JSON.stringify([...document.querySelectorAll('.linger-ui-mini-avatar')]
        .map(el => el.dataset.sessionId)) === JSON.stringify(expected), {}, updated);
      assert.deepEqual(errors, []);
      console.log('Desktop recent order passed: all statuses, filters, reversed snapshots, live new message, search, collapsed rail; no prompts.');
      return;
    }
    assert.deepEqual(await page.$$eval('.linger-ui-sidebar__status-chip-label', rows => rows.map(row => row.textContent)), ['全部', '未读', '等你', '回复中', '离线']);
    await page.hover('.linger-quota__btn');
    assert.match(await page.$eval('.linger-quota__pop', node => node.textContent), /每周已用23%/);
    assert.ok(!(await page.$eval('.linger-quota__pop', node => node.textContent)).includes('99%'));
    await page.mouse.move(800, 400);
    assert.deepEqual(await saved(), legacy, 'Legacy custom order migrates to the ChatGPT key');
    // Title query is visible immediately and shares the current client/status filters.
    const search = '.linger-ui-sidebar__search-input';
    const query = async value => {
      await page.$eval(search, (input, value) => {
        input.value = value; input.dispatchEvent(new Event('input', { bubbles: true }));
      }, value);
    };
    const waitRows = ids => page.waitForFunction(ids =>
      JSON.stringify(Array.from(document.querySelectorAll('.linger-ui-sidebar__item'), row => row.dataset.sessionId).sort()) === JSON.stringify(ids.slice().sort()), {}, ids);
    // New navigation must preserve unread identity and activate through real keyboard input.
    const info = id => '.linger-ui-sidebar__item[data-session-id="' + id + '"] .linger-ui-sidebar__item-info';
    const unreadCount = () => page.$$eval('.linger-ui-sidebar__status-chip', rows =>
      rows.find(row => row.querySelector('.linger-ui-sidebar__status-chip-label').textContent === '未读')
        .querySelector('.linger-ui-sidebar__status-chip-count').textContent);
    assert.equal(await unreadCount(), '1', 'Unread count is scoped to the current client');
    // 首次升级：旧缓存没给已读消息建台账。重放旧等待不能把这些会话全部点亮。
    await page.evaluate(() => window.__emitReply({ sessionId: 'chatgpt-z', messageId: 'base-chatgpt-z' }));
    assert.equal(await unreadCount(), '1', 'Legacy read sessions are migrated before old waits replay');
    assert.equal(await page.evaluate(() => JSON.parse(localStorage.getItem('linger.sidebar.readReplies.v1'))['chatgpt-z'].includes('base-chatgpt-z')), true);
    assert.equal(await page.$eval('.linger-ui-sidebar__new-session', el =>
      el.getBoundingClientRect().bottom < document.querySelector('.linger-ui-sidebar__search-bar').getBoundingClientRect().top), true);
    assert.equal(await page.$('.linger-ui-sidebar__footer-icon-btn'), null, 'No duplicate search shortcut');
    assert.equal(await page.$eval('.linger-ui-sidebar__search-close', el => el.disabled), true);
    const list = '.linger-ui-sidebar__list';
    const listSlideX = () => page.$eval(list, el => {
      const motion = el.getAnimations().find(animation => animation.id === 'linger-view');
      return motion ? new DOMMatrix(getComputedStyle(el).transform).m41 : 0;
    });
    const settleListSlide = () => page.$eval(list, el =>
      Promise.allSettled(el.getAnimations().filter(animation => animation.id === 'linger-view').map(animation => animation.finished)));
    await settleListSlide();
    await filter('waitingUser'); await waitRows([]);
    assert.ok(await listSlideX() > 1, 'The empty result slides in from the right for a later status');
    await settleListSlide();
    await page.focus('[data-filter="waitingUser"]'); await page.keyboard.press('Home');
    await waitRows(['chatgpt-a', 'chatgpt-b', 'chatgpt-z']);
    assert.ok(await listSlideX() < -1, 'The conversation rows slide back in from the left');
    await settleListSlide();
    await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
    await filter('waitingUser'); await waitRows([]);
    assert.equal(await listSlideX(), 0, 'Reduced motion changes the actual result immediately');
    await page.emulateMediaFeatures([]);
    if (process.env.LINGER_SIDEBAR_STATUS_MOTION_ONLY === '1') {
      assert.deepEqual(errors, []);
      console.log('Desktop session list passed: rightward status ordering, reverse keyboard navigation, empty results and reduced motion.');
      return;
    }
    await filter('unread'); await waitRows(['chatgpt-b']);
    assert.deepEqual(await groups(), [groupKey('beta')], 'Unread view has no unrelated empty groups');
    assert.equal(await page.$eval('.linger-ui-sidebar__header-title .linger-ui-sidebar__count', el => el.textContent), '(1 / 3)');
    assert.equal(await page.$('.linger-ui-sidebar__filter-summary'), null, 'No extra summary row below the status filters');
    assert.equal(await page.$('.linger-ui-sidebar__clear-filters'), null);
    await query('alpha'); await waitRows([]);
    assert.equal(await page.$eval('.linger-ui-sidebar__header-title .linger-ui-sidebar__count', el => el.textContent), '(0 / 3)');
    assert.equal(await page.$('.linger-ui-sidebar__filter-summary'), null, 'Search does not restore the removed summary row');
    await page.click('.linger-ui-sidebar__search-close'); await waitRows(['chatgpt-b']);
    await filter('all'); await waitGroups(legacy);
    assert.equal(await page.$('.linger-ui-sidebar__filter-summary'), null);
    await filter('unread'); await waitRows(['chatgpt-b']);
    await page.focus(info('chatgpt-b')); await page.keyboard.press('Enter');
    await waitRows(['chatgpt-b']);
    assert.equal(await unreadCount(), '0', 'Opening an unread session updates the count');
    await page.waitForFunction(() => {
      const btn = document.querySelector('[data-filter="unread"]');
      return btn.disabled && btn.getAttribute('aria-hidden') === 'true' && btn.getBoundingClientRect().width < 1 && getComputedStyle(btn).visibility === 'hidden';
    });
    assert.equal(await page.$eval('.linger-ui-sidebar__status-chip[aria-checked="true"]', el => el.dataset.filter), 'offline', 'Opening the last offline unread selects offline');
    assert.equal(await page.evaluate(() => localStorage.getItem('linger.sidebar.statusFilter.v1')), 'offline');
    await filter('all'); await waitGroups(legacy);
    await page.click('.linger-ui-sidebar__group-head[data-group-key="' + groupKey('beta') + '"] .linger-ui-sidebar__group-toggle');
    await filter('replying'); await query('alpha'); await waitRows(['chatgpt-a']);
    await page.click('.linger-ui-sidebar__locate'); await waitGroups(legacy);
    await waitRows(['chatgpt-a', 'chatgpt-b', 'chatgpt-z']);
    assert.equal(await page.$eval(search, el => el.value), '', 'Locate clears the query');
    assert.equal(await page.$eval(info('chatgpt-b'), el => el.getAttribute('aria-current')), 'true');
    assert.equal(await page.$('.linger-ui-sidebar__filter-summary'), null, 'Locate clears the status filter and unfolds the current group');
    await page.focus(info('chatgpt-a')); await page.keyboard.press('Space');
    await page.waitForFunction(() => window.__responses.get_state.activeSessionId === 'chatgpt-a');
    assert.equal(await page.$eval(info('chatgpt-a'), el => el.getAttribute('aria-current')), 'true');
    await page.focus(info('chatgpt-b')); await page.keyboard.press('F2');
    await page.waitForSelector('.linger-ui-sidebar__rename-input:focus');
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => !document.querySelector('.linger-ui-sidebar__rename-input'));
    await page.focus(info('chatgpt-b')); await page.keyboard.down('Shift');
    await page.keyboard.press('F10'); await page.keyboard.up('Shift');
    await page.waitForSelector('.linger-ui-session-ctx-menu button:focus');
    await page.keyboard.press('ArrowDown');
    assert.equal(await page.$eval('.linger-ui-session-ctx-menu__item--rename', el => el === document.activeElement), true);
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => !document.querySelector('.linger-ui-session-ctx-menu'));
    assert.equal(await page.$eval(info('chatgpt-b'), el => el === document.activeElement), true);
    const more = '.linger-ui-sidebar__item[data-session-id="chatgpt-b"] .linger-ui-sidebar__session-more';
    await page.click(more); await page.waitForSelector('.linger-ui-session-ctx-menu');
    assert.equal(await page.evaluate(() => window.__responses.get_state.activeSessionId), 'chatgpt-a', 'Menu does not open or mark the conversation read');
    await page.keyboard.press('Escape');
    assert.equal(await page.$eval(more, el => el === document.activeElement), true);
    await page.focus('.linger-ui-sidebar__status-chip[aria-checked="true"]');
    await page.keyboard.press('ArrowRight'); await waitRows([]);
    assert.equal(await page.$eval('.linger-ui-sidebar__status-chip[aria-checked="true"]', el => el.textContent), '等你0', 'Keyboard skips hidden unread');
    await page.keyboard.press('Home'); await waitGroups(legacy);
    await page.keyboard.press('End');
    assert.equal(await page.$eval('.linger-ui-sidebar__status-chip[aria-checked="true"]', el => el.textContent), '离线1');
    await page.keyboard.press('End');
    assert.equal(await page.$eval('.linger-ui-sidebar__status-chip[aria-checked="true"]', el => el.textContent), '离线1', 'Repeated End must not reset the filter');
    await page.keyboard.press('Home'); await page.keyboard.press('Home'); await waitGroups(legacy);
    const motionClient = await page.createCDPSession();
    await motionClient.send('Animation.enable');
    await motionClient.send('Animation.setPlaybackRate', { playbackRate: 0.1 });
    await page.evaluate(() => window.__emitReply({ sessionId: 'chatgpt-b', messageId: 'fixture-reply-1' }));
    await page.waitForFunction(() => document.querySelector('.linger-ui-sidebar__item[data-session-id="chatgpt-b"]').classList.contains('linger-ui-sidebar__item--unread'));
    assert.equal(await unreadCount(), '1', 'A fresh reply updates the unread filter reactively');
    await new Promise(resolve => setTimeout(resolve, 300));
    const reveal = await page.$eval('[data-filter="unread"]', el => ({
      opacity: Number(getComputedStyle(el).opacity), width: el.getBoundingClientRect().width,
      blur: getComputedStyle(el).filter, moving: el.getAnimations().length, disabled: el.disabled,
    }));
    assert.ok(!reveal.disabled && reveal.moving > 0 && reveal.opacity > 0 && reveal.opacity < 1 && reveal.width > 0, 'Unread animates into the strip at 10% speed: ' + JSON.stringify(reveal));
    if (output) await (await page.$('.linger-ui-sidebar')).screenshot({ path: path.join(output, 'unread-enter-slow.png') });
    await motionClient.send('Animation.setPlaybackRate', { playbackRate: 1 });
    await page.waitForFunction(() => Number(getComputedStyle(document.querySelector('[data-filter="unread"]')).opacity) === 1);
    await motionClient.detach();
    await filter('unread'); await page.reload({ waitUntil: 'networkidle2' });
    await waitRows(['chatgpt-b']);
    assert.equal(await page.evaluate(() => localStorage.getItem('linger.sidebar.statusFilter.v1')), 'unread');
    await page.click(info('chatgpt-b')); await waitRows(['chatgpt-b']);
    await page.reload({ waitUntil: 'networkidle2' });
    await waitRows(['chatgpt-b']);
    assert.equal(await page.$eval('.linger-ui-sidebar__status-chip[aria-checked="true"]', el => el.dataset.filter), 'offline', 'Last unread destination survives reload');
    await filter('all');
    await waitRows(['chatgpt-a', 'chatgpt-b', 'chatgpt-z']);
    await page.evaluate(() => {
      window.__emitReply({ sessionId: 'chatgpt-b', messageId: 'fixture-reply-1' });
      window.__emitReply({ sessionId: 'chatgpt-z', messageId: 'base-chatgpt-z' });
    });
    assert.equal(await unreadCount(), '0', 'Reload plus old-wait replay preserves the read state');
    // 模拟两份缓存不同步：启动必须按具体消息已读台账校正旧的会话未读位。
    await page.evaluate(() => localStorage.setItem('linger.sidebar.unread.v1', JSON.stringify(['chatgpt-b','cursor-d'])));
    await page.reload({ waitUntil: 'networkidle2' });
    await waitRows(['chatgpt-a', 'chatgpt-b', 'chatgpt-z']);
    assert.equal(await unreadCount(), '0', 'A stale unread cache cannot resurrect an already read answer at startup');
    await filter('waitingUser'); await waitRows([]);
    await page.evaluate(() => {
      window.__responses.get_state.waitSnapshot.sessionRuntimeStatuses['chatgpt-b'] = { status: 'waitingUser', label: '等待回复' };
      window.__emitState();
    });
    await waitRows(['chatgpt-b']);
    await filter('all');
    await page.click(info('chatgpt-a'));
    await page.evaluate(() => window.__emitReply({ sessionId: 'chatgpt-b', messageId: 'fixture-waiting-unread' }));
    await filter('unread'); await waitRows(['chatgpt-b']);
    await page.click(info('chatgpt-b')); await waitRows(['chatgpt-b']);
    assert.equal(await page.$eval('.linger-ui-sidebar__status-chip[aria-checked="true"]', el => el.dataset.filter), 'waitingUser', 'Opening the last waiting unread selects waiting');
    assert.equal(await page.evaluate(() => localStorage.getItem('linger.sidebar.statusFilter.v1')), 'waitingUser');
    assert.equal(await unreadCount(), '0', 'Reading a waiting reply clears only unread');
    assert.equal(await page.$eval('[data-filter="waitingUser"]', button => button.textContent), '等你1', 'Reading does not remove a real wait');
    await page.evaluate(() => {
      delete window.__responses.get_state.waitSnapshot.sessionRuntimeStatuses['chatgpt-b'];
      window.__emitState();
    });
    await waitRows([]);
    await filter('all'); await waitGroups(legacy);
    // Check the shipped tokens and CSS at narrow/default/wide sidebar widths.
    await page.evaluate(() => {
      window.__responses.get_state.sessions.find(row => row.id === 'chatgpt-b').title = '长标题回归：会话列表布局与多项目交互优化 Long conversation title';
      window.__emitState();
    });
    const themes = await page.evaluate(async () => (await import('/assets/colorTheme-CIeXqpaX.js')).t.map(theme => theme.id));
    for (const theme of themes) for (const width of [128, 220, 328]) {
      await page.evaluate(theme => {
        window.__responses.get_state.settings.colorTheme = theme;
        window.__responses.get_local_settings.colorTheme = theme;
        window.__emitState();
      }, theme);
      const resize = await page.$eval('.linger-ui-sidebar__resizer', el => {
        const rect = el.getBoundingClientRect();
        return { x: rect.x + rect.width / 2, y: rect.y + rect.height / 2,
          width: el.closest('.linger-ui-sidebar').getBoundingClientRect().width };
      });
      await page.mouse.move(resize.x, resize.y); await page.mouse.down();
      await page.mouse.move(resize.x + width - resize.width, resize.y, { steps: 3 });
      await page.mouse.up();
      await page.waitForFunction(width => Math.abs(document.querySelector('.linger-ui-sidebar').getBoundingClientRect().width - width) < 1, {}, width);
      await page.waitForFunction(() => getComputedStyle(document.querySelector('.linger-ui-sidebar__item:not(.active) .linger-ui-sidebar__item-title')).color === getComputedStyle(document.querySelector('.linger-ui-sidebar__group-head')).color);
      const layout = await page.$eval('.linger-ui-sidebar', aside => {
        const box = aside.getBoundingClientRect();
        const search = aside.querySelector('.linger-ui-sidebar__search-bar').getBoundingClientRect();
        const offline = aside.querySelector('.linger-ui-sidebar__item--offline');
        const title = offline.querySelector('.linger-ui-sidebar__item-title');
        const chip = aside.querySelector('[aria-checked="true"]');
        const chipStyle = getComputedStyle(chip);
        const label = chip.querySelector('.linger-ui-sidebar__status-chip-label');
        const markerStyle = getComputedStyle(aside.querySelector('.linger-filter-indicator'), '::after');
        const strip = chip.parentElement;
        return { fits: aside.scrollWidth <= aside.clientWidth + 1 && search.right <= box.right,
          scrolls: strip.scrollWidth > strip.clientWidth,
          filterRows: new Set([...aside.querySelectorAll('.linger-ui-sidebar__status-chip:not(:disabled)')].map(el => Math.round(el.getBoundingClientRect().top))).size,
          opacity: getComputedStyle(offline).opacity, title: parseFloat(getComputedStyle(title).fontSize),
          status: parseFloat(getComputedStyle(offline.querySelector('.linger-ui-sidebar__item-id')).fontSize),
          titleColor: getComputedStyle(aside.querySelector('.linger-ui-sidebar__item:not(.active) .linger-ui-sidebar__item-title')).color,
          textColor: getComputedStyle(aside.querySelector('.linger-ui-sidebar__group-head')).color,
          selected: markerStyle.height === '2px' && markerStyle.backgroundColor === chipStyle.color
            && chipStyle.color !== getComputedStyle(aside.querySelector('[aria-checked="false"]')).color,
          compact: label.getBoundingClientRect().width > 0 && parseFloat(getComputedStyle(label).fontSize) > 0
            && chipStyle.borderWidth === '0px' && chipStyle.backgroundColor === 'rgba(0, 0, 0, 0)' };
      });
      assert.ok(layout.fits && layout.selected, 'Sidebar fits and selected filter is visible: ' + theme + '/' + width + ' ' + JSON.stringify(layout));
      assert.ok(layout.compact, 'Status filters show a short label and count without a frame');
      assert.equal(layout.scrolls, width === 128, 'Compact status filters only need scrolling at the narrowest width');
      assert.equal(layout.opacity, '1'); assert.ok(layout.title >= 13 && layout.status >= 11);
      assert.equal(layout.filterRows, 1, 'Filters stay on one line at every sidebar width');
      assert.equal(layout.titleColor, layout.textColor, 'Inactive titles use the theme text color: ' + theme);
      // Selection stays visible through pointer changes, keyboard navigation and resizing.
      for (const value of ['offline', 'unread', 'waitingUser', 'replying', 'all']) {
        if (value === 'unread') {
          assert.equal(await page.$eval('[data-filter="unread"]', el => el.disabled && el.tabIndex === -1), true);
          continue;
        }
        await page.$eval('[data-filter="' + value + '"]', button => button.click());
        await page.waitForFunction(() => {
          const selected = document.querySelector('.linger-ui-sidebar__status-chip[aria-checked="true"]');
          const filter = selected.parentElement, box = filter.getBoundingClientRect(), chip = selected.getBoundingClientRect();
          return chip.left >= box.left - 1 && chip.right <= box.right + 1
            && chip.top >= box.top && chip.bottom <= box.bottom
            && Math.abs(selected.offsetLeft - parseFloat(new DOMMatrix(getComputedStyle(filter.querySelector('.linger-filter-indicator')).transform).m41)) < 1;
        });
      }
      if (width === 128) {
        const strip = '.linger-ui-sidebar__status-filter';
        const start = await page.$eval(strip, el => el.scrollLeft);
        await page.hover(strip); await page.mouse.wheel({ deltaY: 100 });
        await page.waitForFunction(start => document.querySelector('.linger-ui-sidebar__status-filter').scrollLeft > start, {}, start);
        const manual = await page.$eval(strip, el => el.scrollLeft);
        await page.evaluate(() => window.__emitState());
        assert.equal(await page.$eval(strip, el => el.scrollLeft), manual, 'Background state updates preserve manual browsing');
        await page.focus('.linger-ui-sidebar__status-chip[aria-checked="true"]');
        await page.keyboard.press('End');
        await page.waitForFunction(() => {
          const selected = document.querySelector('.linger-ui-sidebar__status-chip[aria-checked="true"]');
          const chip = selected.getBoundingClientRect(), box = selected.parentElement.getBoundingClientRect();
          return selected.textContent.startsWith('离线') && chip.left >= box.left && chip.right <= box.right;
        });
        await page.keyboard.press('Home');
      }
      await page.hover('.linger-ui-sidebar__item.active');
      await page.waitForFunction(() => {
        const row = document.querySelector('.linger-ui-sidebar__item.active');
        return getComputedStyle(row).backgroundColor === getComputedStyle(row.querySelector('.linger-ui-sidebar__item-actions')).backgroundColor;
      });
      if (output && width === 220) {
        await page.mouse.move(800, 100);
        await (await page.$('.linger-ui-sidebar')).screenshot({ path: path.join(output, 'sidebar-' + theme + '.png') });
      }
      if (output && [328, 450].includes(width) && ['indigoCyan', 'daylight'].includes(theme)) {
        await page.mouse.move(800, 100);
        await (await page.$('.linger-ui-sidebar')).screenshot({ path: path.join(output, 'sidebar-' + width + '-' + theme + '.png') });
      }
    }
    if (process.env.LINGER_SIDEBAR_FILTERS_ONLY === '1') {
      await page.evaluate(() => {
        window.__responses.get_state.settings.colorTheme = 'indigoCyan';
        window.__responses.get_local_settings.colorTheme = 'indigoCyan';
        window.__emitState();
      });
      await page.click(info('chatgpt-a'));
      await page.evaluate(() => window.__emitReply({ sessionId: 'chatgpt-b', messageId: 'motion-interrupt-1' }));
      await new Promise(resolve => setTimeout(resolve, 40));
      await page.click(info('chatgpt-b'));
      await new Promise(resolve => setTimeout(resolve, 30));
      await page.click(info('chatgpt-a'));
      await page.evaluate(() => window.__emitReply({ sessionId: 'chatgpt-b', messageId: 'motion-interrupt-2' }));
      await page.waitForFunction(() => {
        const btn = document.querySelector('[data-filter="unread"]');
        return !btn.disabled && Number(getComputedStyle(btn).opacity) === 1 && btn.getBoundingClientRect().width > 20;
      });
      await page.mouse.move(800, 100);
      if (output) await (await page.$('.linger-ui-sidebar')).screenshot({ path: path.join(output, 'unread-visible.png') });
      await page.click(info('chatgpt-b'));
      await page.waitForFunction(() => document.querySelector('[data-filter="unread"]').getBoundingClientRect().width < 1);
      await page.mouse.move(800, 100);
      if (output) await (await page.$('.linger-ui-sidebar')).screenshot({ path: path.join(output, 'unread-hidden.png') });
      await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
      await page.click(info('chatgpt-a'));
      await page.evaluate(() => window.__emitReply({ sessionId: 'chatgpt-b', messageId: 'motion-reduced' }));
      await page.waitForFunction(() => !document.querySelector('[data-filter="unread"]').disabled);
      assert.deepEqual(await page.$eval('[data-filter="unread"]', btn => [Number(getComputedStyle(btn).opacity), btn.getAnimations().length]), [1, 0], 'Reduced motion reveals immediately without spatial animation');
      await page.click(info('chatgpt-b'));
      await page.waitForFunction(() => document.querySelector('[data-filter="unread"]').disabled);
      assert.equal(await page.$eval('[data-filter="unread"]', btn => btn.getAnimations().length), 0);
      assert.deepEqual(errors, [], 'No page errors during sidebar filter checks');
      console.log('Sidebar filters passed: unread hide/reveal, 10% motion playback, interruption, reduced motion, single row, unread/read/waiting/offline, search, persistence, keyboard, 7 themes x 3 widths; no prompts.');
      return;
    }
    await page.evaluate(() => {
      window.__responses.get_state.sessions.find(row => row.id === 'chatgpt-b').title = 'beta chat';
      window.__emitState();
    });
    // Menu entry points remain safe in both normal and batch modes.
    const groupMore = '.linger-ui-sidebar__group-head[data-group-key="' + groupKey('beta') + '"] .linger-ui-sidebar__group-more';
    await page.click(groupMore); await page.waitForSelector('.linger-ui-sidebar-group-menu button:focus');
    await page.keyboard.press('Escape');
    assert.equal(await page.$eval(groupMore, el => el === document.activeElement), true);
    await page.click(groupMore); await page.click('.linger-ui-sidebar-group-menu .linger-ui-sidebar__group-del');
    await page.waitForSelector('.linger-ui-session-confirm-overlay');
    await page.click('.linger-ui-session-confirm-overlay .linger-ui-btn-sec');
    await page.waitForFunction(() => !document.querySelector('.linger-ui-session-confirm-overlay'));
    await page.click('.linger-ui-sidebar__toggle[aria-label="更多会话操作"]');
    await page.waitForSelector('.linger-ui-sidebar-more-menu__item--archive:focus');
    await page.keyboard.press('Escape');
    assert.equal(await page.$eval('.linger-ui-sidebar__toggle[aria-label="更多会话操作"]', el => el === document.activeElement), true);
    await page.click('.linger-ui-sidebar__batch-manage');
    await page.waitForSelector('.linger-ui-sidebar__batch-bar');
    assert.equal(await page.$('.linger-ui-sidebar__new-session'), null);
    await page.focus(info('chatgpt-a')); await page.keyboard.press('Space');
    assert.equal(await page.$eval('.linger-ui-sidebar__item[data-session-id="chatgpt-a"]', el => el.classList.contains('linger-ui-sidebar__item--selected')), true);
    await page.click('.linger-ui-sidebar__group-head[data-group-key="' + groupKey('beta') + '"] .linger-ui-sidebar__group-check');
    assert.equal(await page.$eval('.linger-ui-sidebar__item[data-session-id="chatgpt-b"]', el => el.classList.contains('linger-ui-sidebar__item--selected')), true, 'Group selection uses the sidebar state');
    await page.click('.linger-ui-sidebar__toggle[aria-label="退出批量管理"]');
    await page.waitForSelector('.linger-ui-sidebar__new-session');
    await page.waitForSelector(search, { visible: true });
    assert.equal(await page.$eval(search, input => input.getAttribute('aria-label')), '搜索会话或任务');
    await page.click('.linger-ui-sidebar__groups-toggle');
    await waitRows([]);
    await query('  ALPHA CHAT  ');
    await waitRows(['chatgpt-a']);
    assert.equal(await page.$eval(search, input => input.value), '  ALPHA CHAT  ');
    await query('chat');
    await waitRows(['chatgpt-a', 'chatgpt-b', 'chatgpt-z']);
    await filter('replying');
    await waitRows(['chatgpt-a', 'chatgpt-z']);
    await query('beta chat');
    await waitRows([]);
    assert.match(await page.$eval('.linger-ui-sidebar__empty', el => el.textContent), /无匹配会话/);
    await filter('all');
    await waitRows(['chatgpt-b']);
    await query('chatgpt-z');
    await waitRows(['chatgpt-z']);
    await query('不存在的会话标题');
    await waitRows([]);
    await page.click('.linger-ui-sidebar__search-close');
    await waitGroups(legacy);
    await waitRows([]); // Clearing restores the saved collapsed groups.
    assert.equal(await page.$eval(search, input => input.value), '');
    await page.click('.linger-ui-sidebar__groups-toggle');
    await waitRows(['chatgpt-a', 'chatgpt-b', 'chatgpt-z']);
    await query('alpha');
    await page.focus(search);
    await page.keyboard.press('Escape');
    await waitGroups(legacy);
    await waitRows(['chatgpt-a', 'chatgpt-b', 'chatgpt-z']);
    await page.waitForSelector(search, { visible: true });
    await page.click(search);
    assert.equal(await page.$eval(search, input => input === document.activeElement), true);
    await query('alpha');
    await page.click(search);
    assert.equal(await page.$eval(search, input => input.value), 'alpha', 'Search shortcut preserves the query');
    await page.click('.linger-ui-sidebar__search-close');
    await waitGroups(legacy);
    await page.evaluate(() => {
      window.__responses.get_state.sessions.find(row => row.id === 'chatgpt-b').title = '修复会话查询';
      window.__emitState();
    });
    await query('会话查询');
    await waitRows(['chatgpt-b']);
    await page.evaluate(() => {
      window.__responses.get_state.sessions.find(row => row.id === 'chatgpt-b').title = 'beta chat';
      window.__emitState();
    });
    await waitRows([]);
    await page.click('.linger-ui-sidebar__search-close');
    await waitGroups(legacy);
    assert.deepEqual(await saved(), legacy, 'Title queries preserve group order');
    assert.equal(await page.$('.linger-ui-composer__mode'), null, 'ChatGPT session mode hidden');
    await page.evaluate(() => {
      window.__responses.get_state.bridgeCwd = 'C:/projects/alpha';
      window.__responses.get_state.sessions.reverse(); window.__emitState();
    });
    await waitGroups(legacy);
    await filter('replying');
    await waitGroups(['zeta', 'alpha'].map(groupKey));
    await drag('alpha', 'zeta');
    await waitGroups(['alpha', 'zeta'].map(groupKey));
    const reordered = ['alpha', 'zeta', 'beta', 'delta'].map(groupKey);
    assert.deepEqual(await saved(), reordered, 'Filtered drag keeps hidden group positions');
    await filter('all'); await waitGroups(reordered);
    await page.reload({ waitUntil: 'networkidle2' }); await waitGroups(reordered);
    await switchClient('cursor');
    assert.deepEqual(await page.evaluate(key => JSON.parse(localStorage.getItem(key)), legacyKey), legacy, 'ChatGPT drag does not overwrite Cursor order');
    await page.waitForSelector('.linger-ui-composer__mode');
    await switchClient('chatgpt'); await waitGroups(reordered);
    assert.equal(await page.$('.linger-ui-composer__mode'), null, 'Mode hidden after switching back');
    await page.evaluate(session => {
      window.__responses.get_state.sessions.push(session); window.__responses.get_state.bridgeCwd = session.workspace;
      window.__emitState();
    }, makeSession('chatgpt-new', 'aardvark'));
    const appended = reordered.concat(groupKey('aardvark'));
    await waitGroups(appended);
    assert.deepEqual(await saved(), appended, 'New alphabetically earlier project appends without moving existing groups');
    await page.evaluate(({ key, legacyKey }) => {
      localStorage.removeItem(key); localStorage.removeItem(legacyKey);
    }, { key, legacyKey });
    await page.reload({ waitUntil: 'networkidle2' });
    // Known workspaces survive reload independently of the current session snapshot.
    const defaults = ['aardvark', 'alpha', 'beta', 'delta', 'zeta'].map(groupKey);
    await waitGroups(defaults);
    await page.evaluate(() => { window.__responses.get_state.bridgeCwd = 'C:/projects/beta'; window.__emitState(); });
    await waitGroups(defaults);
    // The group action must open its new project draft even while another
    // ChatGPT conversation is replying; creation must not submit a prompt.
    await page.click('.linger-ui-sidebar__group-head[data-group-key="' + groupKey('beta') + '"] .linger-ui-sidebar__group-more');
    await page.click('.linger-ui-sidebar-group-menu .linger-ui-sidebar__group-add');
    await page.waitForFunction(() => window.__responses.get_state.activeSessionId?.startsWith('chatgpt-draft-fixture-'));
    const draft = await page.evaluate(() => {
      const state = window.__responses.get_state;
      return { row: state.sessions.find(row => row.id === state.activeSessionId),
        otherReply: state.waitSnapshot.sessionRuntimeStatuses['chatgpt-a'].status,
        payload: window.__calls.find(([cmd]) => cmd === 'linger_create_chatgpt_desktop_session')[1] };
    });
    assert.equal(draft.row.workspace, 'C:/projects/beta');
    assert.equal(draft.row.draft, true);
    assert.equal(draft.row.pageThreadId, '');
    assert.equal(draft.otherReply, 'replying');
    assert.equal(draft.payload.cwd, 'C:/projects/beta');
    await waitGroups(defaults);
    await page.evaluate(() => { window.__responses.get_state.activeSessionId = null; window.__emitState(); });
    assert.equal(await page.$('.linger-ui-composer__mode'), null, 'ChatGPT mode hidden without an active conversation');
    await page.evaluate(() => {
      window.__locatorSessionBackup = window.__responses.get_state.sessions;
      window.__responses.get_state.sessions = []; window.__emitState();
    });
    await page.waitForFunction(() => document.querySelector('.linger-ui-sidebar__locate').disabled);
    await page.evaluate(() => {
      window.__responses.get_state.sessions = window.__locatorSessionBackup;
      for (let i = 0; i < 150; i++) window.__responses.get_state.sessions.push({ id: 'chatgpt-count-' + i,
        platform: 'chatgpt', title: 'Count fixture ' + i, workspace: 'C:/projects/beta', workspace_source: 'authoritative', messages: [] });
      window.__emitState();
    });
    await page.waitForFunction(() => [...document.querySelectorAll('.linger-ui-sidebar__status-chip-count')].some(el => el.textContent === '99+'));
    const compactCounts = await page.$$eval('.linger-ui-sidebar__status-chip-count', els => els.filter(el => Number(el.getAttribute('aria-label')) > 99)
      .map(el => ({ shown: el.textContent, actual: Number(el.getAttribute('aria-label')) })));
    assert.ok(compactCounts.length >= 2 && compactCounts.every(row => row.shown === '99+' && row.actual > 99), 'Compact counts retain the exact accessible number');
    await page.click(info('chatgpt-a'));
    await page.waitForSelector('.linger-ui-sidebar__item.active[data-session-id="chatgpt-a"]');
    await page.click('.linger-ui-sidebar__toggle[aria-label="收起会话侧栏"]');
    await page.waitForSelector('.linger-ui-sidebar.collapsed .linger-ui-mini-avatar');
    await page.waitForFunction(() => Math.abs(document.querySelector('.linger-ui-sidebar').getBoundingClientRect().width - 44) < 1);
    const mini = await page.$eval('.linger-ui-sidebar-mini', rail => ({
      scrolls: rail.scrollHeight > rail.clientHeight,
      heights: [...rail.children].map(el => el.getBoundingClientRect().height),
      active: rail.querySelector('[aria-current="true"]').dataset.sessionId,
      labels: [...rail.children].every(el => el.getAttribute('aria-label') && (el.title || el.dataset.lingerTitle)),
      fits: rail.scrollWidth <= rail.clientWidth,
    }));
    assert.ok(mini.scrolls && mini.fits && mini.labels && mini.heights.every(height => height === 32),
      'A long collapsed list scrolls without crushing or clipping the shortcut buttons: ' + JSON.stringify(mini));
    assert.equal(mini.active, 'chatgpt-a');
    if (output) await (await page.$('.linger-ui-sidebar')).screenshot({ path: path.join(output, 'sidebar-collapsed.png') });
    const lastShortcut = '.linger-ui-mini-avatar[data-session-id="chatgpt-count-149"]';
    await page.$eval(lastShortcut, el => el.scrollIntoView({ block: 'nearest' }));
    await page.focus(lastShortcut); await page.keyboard.press('Enter');
    await page.waitForFunction(() => document.querySelector('.linger-ui-mini-avatar[aria-current="true"]')?.dataset.sessionId === 'chatgpt-count-149');
    await page.click('.linger-ui-sidebar__toggle[aria-label="展开会话侧栏"]');
    await page.waitForSelector('.linger-ui-sidebar:not(.collapsed) .linger-ui-sidebar__status-filter');
    await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
    assert.equal(await page.$eval('.linger-ui-sidebar__status-chip', el => getComputedStyle(el).transitionDuration), '0s');
    await page.emulateMediaFeatures([]);
    assert.deepEqual(errors, []);
    assert.equal(await page.evaluate(() => window.__calls.some(([cmd]) => /submit|send_reply|set_composer_mode/.test(cmd))), false);
    console.log('ChatGPT sidebar passed: sliding indicator alignment in 7 themes x 3 widths, long collapsed list scroll/keyboard/current state, reduced motion, repeated Home/End, clear/locate, unified hover backgrounds, exact counts, unread identity, menus, batch/group actions, persistent queries/order, draft creation, no prompts or runtime errors.');
  } catch (error) {
    if (output) await page.screenshot({ path: path.join(output, 'failure.png') });
    console.error(JSON.stringify({ errors, groups: await groups(), saved: await saved(),
      sidebar: await page.evaluate(() => { const el = document.querySelector('.linger-ui-sidebar'); return el && { class: el.className, text: el.textContent.slice(0, 600), html: el.innerHTML.slice(0, 1200) }; }),
      chips: await page.$$eval('[role="radio"]', els => els.map(el => el.outerHTML)),
      calls: await page.evaluate(() => window.__calls.slice(-12)) }));
    throw error;
  } finally { await browser.close(); server.close(); }
})().catch(error => { console.error(error.stack); process.exitCode = 1; });
