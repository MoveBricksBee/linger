// Exercise the shipped desktop sidebar with IPC fixtures; sends no prompts.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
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
responses.mobile_account_list = { ok: true, revision: 1, activeAccountId: 'motion-fixture', recoveryRequired: false,
  accounts: [{ id: 'motion-fixture', userId: 'motion-user', email: 'motion@example.com', status: 'saved' }] };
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
const projects=['activation-code-admin','cursor-token-login','hellome','huizhi_open_ai_platform','linger','nexora','one-click-delivery','xianyu-automatic-delivery','git-manager','未分类'];
const legacy=projects.map(groupKey);
responses.get_state.sessions=projects.flatMap((project,p)=>Array.from({length:[1,1,8,1,48,1,2,11,1,3][p]},(_,i)=>({...makeSession('chatgpt-preview-'+p+'-'+i,project),title:['优化桌面会话侧栏','项目设置与交互检查','整理任务进度'][i%3]})));
responses.get_state.activeSessionId='chatgpt-preview-4-0';
responses.get_state.bridgeCwd='C:/projects/linger';
responses.get_state.waitSnapshot.sessionRuntimeStatuses={'chatgpt-preview-4-0':{status:'replying',label:'回复中'},'chatgpt-preview-2-0':{status:'waitingUser',label:'等待回复'}};
responses.get_state.settings.colorTheme='indigoCyan';responses.get_local_settings.colorTheme='indigoCyan';
const stub = `
if (!sessionStorage.seeded) {
  localStorage.clear(); sessionStorage.seeded = '1';
  localStorage.setItem('linger:client-engine','chatgpt');
  localStorage.setItem('linger.sidebar.unread.v1', JSON.stringify(['chatgpt-b', 'cursor-d']));
  localStorage.setItem('${legacyKey}',${JSON.stringify(JSON.stringify(legacy))});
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
window.__emitReply=payload=>{
  const session=window.__responses.get_state.sessions.find(row=>row.id===payload.sessionId);
  if(session&&payload.messageId&&!session.messages.some(row=>row.id===payload.messageId)) {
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



// Real desktop assets + isolated IPC sessions, including HelloMe; no native window changes.
(async () => {
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
    headless: true, args: ['--no-first-run', '--disable-gpu'] });
  const page = await browser.newPage(), errors = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.setViewport({ width: 1280, height: 820, deviceScaleFactor: 1.5 });
  page.setDefaultTimeout(10000);
  const head = '.linger-ui-sidebar__group-head[data-group-key="c:/projects/hellome"]';
  const toggle = head + ' .linger-ui-sidebar__group-toggle';
  const click = () => page.$eval(toggle, el => el.click());
  const settle = () => page.waitForFunction(() => !document.querySelector('.linger-ui-sidebar__list')
    .getAnimations({ subtree: true }).some(animation => animation.id.startsWith('linger-group-')));
  const inspect = () => page.evaluate(() => {
    const list = document.querySelector('.linger-ui-sidebar__list');
    const head = list.querySelector('[data-group-key="c:/projects/hellome"]');
    const box = head.getBoundingClientRect();
    return { top: box.top, left: box.left, width: box.width, scrollTop: list.scrollTop,
      clientWidth: list.clientWidth, anchor: getComputedStyle(list).overflowAnchor,
      gutter: getComputedStyle(list).scrollbarGutter, headAnimations: head.getAnimations().length,
      ghosts: document.querySelectorAll('.linger-group-ghost').length };
  });
  try {
    await page.goto('http://127.0.0.1:' + server.address().port, { waitUntil: 'networkidle2' });
    await page.waitForSelector(toggle).catch(async error => {
      console.log(JSON.stringify({ errors, dom: await page.evaluate(() => ({
        heads: document.querySelectorAll('.linger-ui-sidebar__group-head').length,
        body: document.body.innerText.slice(0, 300), calls: window.__calls?.slice(-5),
      })) }));
      throw error;
    });
    await page.click('.linger-ui-sidebar__groups-toggle');
    await page.waitForFunction(() => !document.querySelector('.linger-ui-sidebar__item'));
    await page.mouse.move(1000, 500);
    assert.equal(await page.$$eval('.linger-ui-sidebar__group-head', els => els.reduce((n, el) => n + el.getAnimations().length, 0)), 0,
      'Collapsed sticky heads have no FLIP transforms');
    const collapsed = await inspect();
    assert.equal(collapsed.anchor, 'none');
    assert.equal(collapsed.gutter, 'stable');
    await click();
    await page.waitForSelector('[data-session-id="chatgpt-preview-2-7"]');
    const entrance = await page.evaluate(() => {
      const rows = [...document.querySelectorAll('[data-session-id^="chatgpt-preview-2-"]')];
      return rows.map(el => {
        const animation = el.getAnimations().find(a => a.id === 'linger-group-item');
        if (!animation) return null;
        el.getAnimations().forEach(a => { a.pause(); a.currentTime = 0; });
        return { delay: animation.effect.getTiming().delay, fill: animation.effect.getTiming().fill,
          opacity: Number(getComputedStyle(el).opacity), height: el.getBoundingClientRect().height };
      });
    });
    assert.equal(entrance.length, 8);
    assert.ok(entrance.every(Boolean), 'All eight HelloMe rows have an entrance');
    assert.deepEqual(entrance.map(row => row.delay), [150, 182, 214, 246, 278, 310, 342, 342]);
    assert.ok(entrance.every(row => row.opacity === 0 && row.fill === 'both' && row.height === 0),
      'Rows start folded and invisible without a first-frame flash');
    const expanded = await inspect();
    for (const field of ['top', 'left', 'width', 'clientWidth', 'scrollTop']) {
      assert.ok(Math.abs(expanded[field] - collapsed[field]) < 1, field + ' stays stable');
    }
    assert.equal(expanded.headAnimations, 0);
    const spaceSamples = await page.evaluate(() => {
      const rows = [...document.querySelectorAll('[data-session-id^="chatgpt-preview-2-"]')];
      const nextHead = document.querySelector('[data-group-key="c:/projects/huizhi_open_ai_platform"]');
      return [0, 60, 150].map(time => {
        rows.forEach(el => el.getAnimations().forEach(a => a.currentTime = time));
        return { height: rows.reduce((sum, el) => sum + el.getBoundingClientRect().height, 0),
          nextTop: nextHead.getBoundingClientRect().top };
      });
    });
    assert.ok(spaceSamples[0].height === 0 && spaceSamples[1].height > 0 && spaceSamples[2].height > spaceSamples[1].height,
      'The list unfolds real layout space progressively');
    assert.ok(spaceSamples[1].nextTop > spaceSamples[0].nextTop && spaceSamples[2].nextTop > spaceSamples[1].nextTop,
      'Adjacent project heads move continuously with the unfolding space');
    // Inspect the sequence at 10% speed through deterministic timeline sampling.
    const samples = await page.evaluate(() => {
      const rows = [...document.querySelectorAll('[data-session-id^="chatgpt-preview-2-"]')];
      return [0, 75, 150, 214, 342, 522].map(time => {
        rows.forEach(el => el.getAnimations().forEach(a => { a.updatePlaybackRate(.1); a.currentTime = time; }));
        return rows.map(el => Number(getComputedStyle(el).opacity));
      });
    });
    for (let i = 1; i < samples.length; i++) samples[i].forEach((opacity, j) =>
      assert.ok(opacity >= samples[i - 1][j], 'Each row reveals monotonically without flashing'));
    assert.ok(samples.at(-1).every(opacity => opacity === 1));
    assert.ok(samples[2].every(opacity => opacity === 0), 'Space unfolds before the first entry appears');
    if (output) for (const time of [75, 214, 342]) {
      await page.evaluate(time => document.querySelector('.linger-ui-sidebar__list').getAnimations({ subtree: true })
        .filter(a => a.id.startsWith('linger-group-')).forEach(a => a.currentTime = time), time);
      await (await page.$('.linger-ui-sidebar')).screenshot({ path: path.join(output, 'hellome-enter-' + time + 'ms.png') });
    }
    await page.evaluate(() => document.querySelector('.linger-ui-sidebar__list').getAnimations({ subtree: true })
      .forEach(a => a.finish()));
    await settle();
    await page.mouse.move(1000, 500);
    if (output) await (await page.$('.linger-ui-sidebar')).screenshot({ path: path.join(output, 'hellome-expanded.png') });
    // Background state updates must not retrigger the entrance.
    await page.evaluate(() => window.__emitState());
    assert.equal(await page.$eval('.linger-ui-sidebar__list', el => el.getAnimations({ subtree: true }).filter(a => a.id.startsWith('linger-group-')).length), 0);
    await page.$eval('[data-session-id="chatgpt-preview-2-0"] .linger-ui-sidebar__item-info', el => el.focus());
    await click(); await settle();
    assert.equal(await page.$eval(toggle, el => el === document.activeElement), true,
      'Collapsing a focused row returns keyboard focus to its project toggle');
    await click(); await settle();
    assert.ok(await page.$$eval('[data-session-id^="chatgpt-preview-2-"]', els =>
      els.every(el => !el.inert && !el.style.length && !el.getAnimations().some(a => a.id.startsWith('linger-group-')))),
      'Completed entrance releases every temporary style, animation and inert flag');
    assert.ok(await page.$$eval('[data-session-id^="chatgpt-preview-2-"]', els => els.every(el =>
      el.querySelector('.linger-ui-sidebar__item-id').getBoundingClientRect().top >=
      el.querySelector('.linger-ui-sidebar__item-title').getBoundingClientRect().bottom)),
      'Titles and status keep the existing two-line layout through the transition slot');
    // Interrupt pending entrances repeatedly; the newest intent owns the DOM.
    await click(); await settle();
    await page.$eval(toggle, el => { el.click(); el.click(); el.click(); });
    assert.ok(await page.$$eval('[data-session-id^="chatgpt-preview-2-"]', els => els.every(el => el.getAnimations().filter(a => a.id.startsWith('linger-group-')).length <= 2)),
      'Batched toggles never stack multiple entrance sequences');
    await settle();
    // Reopening during the fold keeps the current height, including when Vue
    // replaces a leaving node with a fresh keyed node.
    await click();
    const foldingHeight = await page.evaluate(() => {
      const el = document.querySelector('[data-session-id="chatgpt-preview-2-0"]');
      el.getAnimations().forEach(a => { a.pause(); a.currentTime = 220; });
      return el.getBoundingClientRect().height;
    });
    await click();
    const reversedHeight = await page.evaluate(() => {
      const el = document.querySelector('[data-session-id="chatgpt-preview-2-0"]');
      el.getAnimations().forEach(a => { a.pause(); a.currentTime = 0; });
      return el.getBoundingClientRect().height;
    });
    assert.ok(foldingHeight > 0 && Math.abs(reversedHeight - foldingHeight) < 1,
      'Reopening continues from the current folded height: ' + foldingHeight + ' -> ' + reversedHeight);
    await page.evaluate(() => document.querySelector('.linger-ui-sidebar__list').getAnimations({ subtree: true }).forEach(a => a.finish()));
    await settle();
    for (let i = 0; i < 6; i++) {
      await click(); await settle(); await click();
      await page.evaluate(() => document.querySelector('.linger-ui-sidebar__list').getAnimations({ subtree: true })
        .forEach(a => { a.pause(); a.currentTime = 20; }));
      await click();
      assert.ok(await page.$$eval('[data-session-id^="chatgpt-preview-2-"]', els => els.every(el => el.inert)),
        'Closing rows immediately stop accepting pointer and keyboard actions');
      await settle();
      assert.equal(await page.$$eval('[data-session-id^="chatgpt-preview-2-"]', els => els.length), 0);
      assert.equal((await inspect()).ghosts, 0, 'No exit clones cover adjacent project heads');
      await click(); await settle();
    }
    // A genuinely scrolled list must retain its position when a pinned group opens.
    await page.evaluate(() => {
      const list = document.querySelector('.linger-ui-sidebar__list');
      list.querySelector('[data-group-key="c:/projects/linger"] .linger-ui-sidebar__group-toggle').click();
    });
    await settle();
    await page.$eval('.linger-ui-sidebar__list', el => el.scrollTop = 90);
    const scrolled = await inspect();
    assert.ok(scrolled.scrollTop > 0, 'Fixture exercises an actually scrolled sidebar');
    await click(); await click(); await settle();
    assert.equal((await inspect()).scrollTop, scrolled.scrollTop, 'Group toggling retains the manual scroll position');
    // Reducing motion midway must cancel existing pending entrances too.
    await click(); await click();
    await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
    await click(); await click();
    assert.equal(await page.$eval('.linger-ui-sidebar__list', el => el.getAnimations({ subtree: true }).filter(a => a.id.startsWith('linger-group-')).length), 0);
    await page.emulateMediaFeatures([]);
    await page.evaluate(() => document.documentElement.dataset.perf = 'max');
    await click(); await click();
    assert.equal(await page.$eval('.linger-ui-sidebar__list', el => el.getAnimations({ subtree: true }).filter(a => a.id.startsWith('linger-group-')).length), 0);
    assert.deepEqual(errors, []);
    assert.equal(await page.evaluate(() => window.__calls.some(([cmd]) => /submit|send_reply/.test(cmd))), false);
    console.log(JSON.stringify({ ok: true, helloMeRows: 8, entrance, samples, spaceSamples,
      stableHeader: true, interruptCycles: 6, scrollPreserved: true, reducedMotion: true, maxPerformance: true,
      errors, promptsSent: 0 }));
  } finally { await browser.close(); server.close(); }
})().catch(error => { console.error(error.stack); process.exitCode = 1; server.close(); });
