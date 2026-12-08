// Independent browser/HTTP fixtures; never attaches to the user's WebView.
'use strict';
const { revealControl, clickControl } = require('./automation-disclosure.cjs');
const assert = require('node:assert/strict');
const http = require('node:http');
const path = require('node:path');
const fs = require('node:fs');
const { pathToFileURL } = require('node:url');
const puppeteer = require(process.env.LINGER_PUPPETEER_PATH || 'puppeteer-core');
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

(async () => {
  const { loadPhoneShell } = await import(pathToFileURL(path.join(__dirname, '../relay/phone-shell.mjs')));
  const shell = loadPhoneShell(process.env.LINGER_PHONE_SHELL || path.resolve(__dirname,'../src-tauri/src/mobile/web'));
  const calls = [], streams = new Set(), receipts = new Map();
  const accounts = new Map(['a', 'b'].map(id => ['phone-' + id, { userId: 'user-' + id, email: id + '@example.com', kind: 'phone', token: 'phone-' + id }]));
  let offlineB = false, delayReplies = false;
  const legacyReceipt = process.argv.includes('--legacy-goal-receipt');
  const modeFixture=process.env.LINGER_AUTOMATION_MODE_TEST==='1';let drainReads=0,otherConfigured=false;
  const modeGoal={sessionId:'s1',goal:{id:'mode-fixture',requirement:'existing fixture goal',mode:'unattended',phase:'running',generation:1,control_revision:1,rounds_used:2,rounds_reserved:0,max_rounds:100,active_ms:1000,max_active_ms:86400000},runtime:{},outputs:[],unresolvedDeliveries:[],legacyAutoReplyReady:false};
  const fixedSettings={sessions:{s1:{enabled:true,minutes:0,untilMs:0,note:'continue fixture',maxCount:3,delayMs:2000}},sent:{s1:{used:2}},pending:[]};

  const frame = (identity, view) => {
    const sessions = ['s1', 's2'].map(id => ({ id, title: identity.email + ' · ' + id, workspace: '/fixture', workspaceSource: 'authoritative', ...(modeFixture&&identity.userId==='user-a'&&id==='s1'?{sessionAutonomyManaged:true,sessionAutonomyMode:modeGoal.goal.mode==='unattended'?'unattended':modeGoal.legacyAutoReplyReady?'auto_reply':'off'}:{}), clientId: 'cursor', pinned: false, createdAt: 1, updatedAt: 1, messageCount: 1 }));
    return { sessions, viewSessionId: view || null, activeSession: view ? { ...sessions.find(s => s.id === view), messages: [{ id: 'm1', role: 'assistant', ts: 1, body: 'Reply for ' + identity.email }] } : null,
      waitSnapshot: { bridgeConnected: true, sessionRuntimeStatuses: { s1: { status: 'waitingUser', since: 1, composerId:'fixture-s1' }, s2: { status: 'waitingUser', since: 1, composerId:'fixture-s2' } }, sessionFronts: { s1: { front: { requestId: 'wait-1', text: 'fixture', since: 1 } }, s2: { front: { requestId: 'wait-2', text: 'fixture', since: 1 } } } }, composerLive: {}, outboxCounts: {}, outbox: [], bridgeConnected: true, cdpConnected: true, busyAuto: modeFixture&&identity.userId==='user-a'?fixedSettings:{ enabled: false }, ts: Date.now() };
  };
  const json = (res, status, value) => { res.writeHead(status, { 'Content-Type': 'application/json' }); res.end(JSON.stringify(value)); };
  const server = http.createServer(async (req, res) => {
    const url = new URL(req.url, 'http://fixture'), token = url.searchParams.get('s');
    let raw = ''; for await (const chunk of req) raw += chunk;
    const body = raw ? JSON.parse(raw) : {};
    calls.push({ path: url.pathname, method: req.method, token, body });
    if (url.pathname === '/_account/me') {
      const account = accounts.get(String(req.headers.authorization || '').replace(/^Bearer /, ''));
      return json(res, account ? 200 : 401, account ? { ...account, token: undefined, ok: true } : { ok: false, error: 'session_invalid' });
    }
    if (url.pathname === '/_account/login') {
      const account = [...accounts.values()].find(a => a.email === body.email);
      return json(res, account ? 200 : 401, account ? { ...account, ok: true } : { ok: false, error: 'bad_login' });
    }
    if (url.pathname === '/_account/logout') return json(res, 200, { ok: true });
    if (url.pathname.startsWith('/api/')) {
      const identity = accounts.get(token);
      if (!identity) return json(res, 401, { ok: false, error: 'unauthorized' });
      if (offlineB && identity.userId === 'user-b') return json(res, 503, { ok: false, error: 'desktop offline' });
      const workspaceId = 'workspace-' + identity.userId;
      if (url.pathname === '/api/connection') return json(res, 200, { ok: true, userId: identity.userId, workspaceId, generation: 1, capabilities: ['workspace-guard-v1'] });
      if (url.searchParams.get('workspaceId') !== workspaceId) return json(res, 409, { ok: false, error: 'workspace_mismatch' });
      if (url.pathname === '/api/events') {
        res.writeHead(200, { 'Content-Type': 'text/event-stream', 'Cache-Control': 'no-cache' });
        streams.add(res); res.on('close', () => streams.delete(res));
        res.write('event: state\ndata: ' + JSON.stringify(frame(identity, url.searchParams.get('view'))) + '\n\n'); return;
      }
      if (url.pathname === '/api/session-autonomy') {
        if (legacyReceipt) {
          const legacy = {...modeGoal, goal:{...modeGoal.goal,id:'legacy-cursor',account_id:'cursor-local',phase:'paused',mode:'off'}};
          const status = {available:true,executionClient:'cursor',accountScope:'cursor-local',accountStatus:'identified',goals:[legacy],schedules:[]};
          if(body.action==='registration') {
            assert.equal(body.operationId,'v1-phone-operation');
            assert.equal(body.sessionId,'s1');
            assert.equal(body.accountScope,'cursor-local');
            return json(res,200,{...status,registrationGoalId:legacy.goal.id});
          }
          assert.equal(body.action,'status');
          return json(res,200,status);
        }
        const mine=modeFixture&&identity.userId==='user-a';
        if(mine&&body.action==='control'){
          assert.equal(body.expectedRevision,modeGoal.goal.control_revision);
          assert.equal(body.control.action,'set_mode');assert.equal(body.control.mode,'auto_reply');
          modeGoal.goal.mode='auto_reply';modeGoal.goal.phase='paused';modeGoal.goal.control_revision++;drainReads=0;
        }else if(mine&&modeGoal.goal.mode==='auto_reply'&&++drainReads>=2&&otherConfigured)modeGoal.legacyAutoReplyReady=true;
        return json(res,200,{available:true,concurrency:2,goals:mine?[modeGoal]:[]});
      }
      if(url.pathname==='/api/busy-auto'&&modeFixture&&identity.userId==='user-a'){
        if(body.enabled===true){if(body.sessionId==='s1')assert.equal(modeGoal.legacyAutoReplyReady,true,'do not enable until writer proof arrives');else otherConfigured=true;Object.assign(fixedSettings.sessions[body.sessionId]||(fixedSettings.sessions[body.sessionId]={}),body);}
        return json(res,200,{ok:true,busyAuto:fixedSettings});
      }
      if (url.pathname === '/api/state') return json(res, 200, frame(identity, url.searchParams.get('view')));
      if (url.pathname === '/api/view') return json(res, 200, { ok: true, frame: frame(identity, body.sessionId || body.view) });
      if (url.pathname === '/api/quick-commands') return json(res, 200, { ok: true, commands: [], updatedAt: 1 });
      if (url.pathname === '/api/reply') {
        assert.ok(body.requestId, 'all sends require a durable requestId'); receipts.set(body.requestId, { ok: true, accepted: true, requestId: body.requestId });
        if (delayReplies) await sleep(1200);
        return json(res, 200, receipts.get(body.requestId));
      }
      if (url.pathname === '/api/reply-status') return json(res, receipts.has(url.searchParams.get('requestId')) ? 200 : 404, receipts.get(url.searchParams.get('requestId')) || { ok: false, error: 'unknown' });
      if (url.pathname === '/api/push/key') return json(res, 503, { ok: false, error: 'notifications_not_enabled_in_fixture' });
      return json(res, 200, { ok: true, models: [], sessions: [] });
    }
    const resource = shell.resources.get(url.pathname === '/' || url.pathname === '/phone/' ? '/index.html' : url.pathname);
    if (resource) { res.writeHead(200, { 'Content-Type': resource.type }); res.end(resource.bytes); } else json(res, 404, { error: 'not_found' });
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const origin = 'http://127.0.0.1:' + server.address().port;
  let browser;
  const errors = [];
  try {
    browser = await puppeteer.launch({ executablePath: process.env.CHROME_PATH || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true, args: ['--no-first-run', '--disable-gpu'] });
    const page = await browser.newPage(); page.setDefaultTimeout(15000);
    await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
    page.on('dialog',dialog=>dialog.accept());
    page.on('pageerror', error => { errors.push(error.message); console.error('PAGE', error.stack); });
    page.on('console', entry => { if (entry.type() === 'error') console.error('BROWSER', entry.text()); });
    const waitAccount = async (p, email) => { try { await p.waitForFunction(email => document.getElementById('mobile-account-entry')?.textContent === email && !document.getElementById('list-screen').hidden, { polling: 100 }, email); } catch(error) { await p.screenshot({path:require('node:os').tmpdir()+'/linger-account-failure.png'});console.error('WAIT ACCOUNT', email, await p.evaluate(()=>({entry:document.getElementById('mobile-account-entry')?.textContent,error:document.querySelector('[data-account-error]')?.textContent,gate:document.getElementById('account-err')?.textContent,hidden:document.getElementById('list-screen')?.hidden,inert:document.getElementById('app')?.inert})));throw error; } };
    const openSession = async (p, id = 's1') => { await p.waitForSelector('.session-item[data-session-id="' + id + '"]'); await p.$eval('.session-item[data-session-id="' + id + '"]', node => node.click()); await p.waitForFunction(() => !document.getElementById('chat-screen').hidden); };
    const openAutomation = async () => {
      if (await page.$eval('#chat-actions-menu', node => node.hidden)) await page.click('.chat-more-entry');
      await page.click('.chat-auto-entry');
    };
    const switchTo = async (p, email) => {
      await p.bringToFront();
      await p.evaluate(() => window.LingerMobileAccounts.open());
      // The identity label can update before the previous transition's finally
      // releases its controls. Clicking its disabled row then silently does
      // nothing, which is a fixture race rather than a failed account switch.
      await p.waitForFunction(email => document.getElementById('mobile-account-panel')?.getAttribute('aria-busy') === 'false' &&
        [...document.querySelectorAll('.account-panel-row')].some(row => row.textContent.includes(email)), {}, email);
      await p.evaluate(email => { const row = [...document.querySelectorAll('.account-panel-row')].find(row => row.textContent.includes(email)); row.querySelector('.account-select').click(); }, email);
    };
    const swipeDrawer = async (distance, cancel = false) => {
      const point = await page.$eval('.account-sheet-header', node => { const r = node.getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + 14 }; });
      const cdp = await page.createCDPSession();
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [point] });
      for (let i = 1; i <= 8; i++) {
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: point.x, y: point.y + distance * i / 8 }] });
        await sleep(16);
      }
      await cdp.send('Input.dispatchTouchEvent', { type: cancel ? 'touchCancel' : 'touchEnd', touchPoints: [] });
      await cdp.detach(); await sleep(220);
    };
    // A new tab cannot depend on hearing this page's next heartbeat.
    await page.evaluateOnNewDocument(() => { const Native = BroadcastChannel; window.BroadcastChannel = class extends Native { postMessage(data) { if (data.type !== 'alive') super.postMessage(data); } }; });
    await page.goto(origin + '/phone/#s=phone-a', { waitUntil: 'domcontentloaded' });
    await waitAccount(page, 'a@example.com');
    if (legacyReceipt) {
      await openSession(page);
      const raw = await page.evaluate(() => {
        const binding = window.lingerSessionAutonomyPhoneBinding;
        const key = 'linger.session-autonomy.pending.' + binding.scope + '.s1';
        localStorage.setItem(key, JSON.stringify({action:'enroll',operationId:'v1-phone-operation',sessionId:'s1',requirement:'older goal'}));
        if (binding.storage.getItem(key) !== null) throw Error('Fixture must exercise the real partitioned phone adapter');
        lingerSessionAutonomy.refresh();
        return key;
      });
      await page.waitForFunction(key => localStorage.getItem(key) === null, {}, raw);
      assert.equal(calls.filter(call => call.body.action === 'registration').length, 1);
      assert.equal(calls.some(call => call.body.action === 'enroll'), false);
      await page.waitForFunction(() => document.querySelector('.lsa-state')?.textContent === '已暂停');
      assert.deepEqual(errors, []);
      console.log(JSON.stringify({ok:true,realPhoneStorage:true,recoveredLegacyReceipt:true,replayedEnrollments:0}));
      return;
    }
    if (!process.argv.includes('--automation-only')) {
      await page.waitForFunction(() => document.getElementById('turn-badge')?.textContent === '未读 2');
      await page.click('#mobile-account-entry');
      await page.waitForSelector('#mobile-account-panel[open]');
      await page.$eval('#mobile-account-panel',node=>Promise.allSettled(node.getAnimations().map(a=>a.finished)));
      await page.click('#account-switch-btn');
      assert.equal(await page.$eval('[data-account-unread]', node => node.textContent), '2 未读', 'account count matches current unread badge');
      await page.click('#account-menu-back');
      assert.ok(await page.$eval('#mobile-account-panel', node => {
        const r = node.getBoundingClientRect(), s = getComputedStyle(node);
        return Math.abs(r.bottom - innerHeight) < 1 && r.left >= 0 && r.right <= innerWidth && s.borderTopWidth === '0px' && s.outlineStyle === 'none';
      }), 'drawer rests on bottom edge without a dialog frame');
      assert.equal(await page.$eval('#mobile-account-entry', node => getComputedStyle(node).borderTopWidth), '0px', 'account trigger has no border');
      await swipeDrawer(30);
      assert.ok(await page.$eval('#mobile-account-panel', node => node.open && !node.style.transform), 'short swipe returns to open position');
      await swipeDrawer(125, true);
      assert.ok(await page.$eval('#mobile-account-panel', node => node.open && !node.style.transform), 'cancelled touch restores drawer');
      await swipeDrawer(125);
      assert.equal(await page.$eval('#mobile-account-panel', node => node.open), false, 'downward touch swipe dismisses drawer');
      await page.click('#mobile-account-entry');
      await page.mouse.click(12, 80); await sleep(220);
      assert.equal(await page.$eval('#mobile-account-panel', node => node.open), false, 'backdrop tap dismisses drawer');
    }
    await page.evaluate(() => { window.__sameDocument = 'retained'; });
    if (process.argv.includes('--automation-only')) {
      await openSession(page, 's2');
      await openAutomation();
      await page.waitForFunction(() => document.querySelector('.chat-automation-primary')?.textContent === '开始自动执行');
      assert.equal(await page.$eval('.chat-automation-options', node => node.open), false);
      assert.equal(await page.$eval('.chat-automation-field-label', node => node.textContent), '最终目标');
      assert.equal(await page.$eval('.lsa-panel > .lsa-form', form => form.querySelectorAll('input,textarea').length), 1);
      await page.click('.chat-auto-close');
      await page.waitForFunction(() => !history.state?.automation);
      await page.click('#back-btn');
    }
    await openSession(page);
    await page.waitForSelector('.chat-auto-entry');
    await openAutomation();
    await page.waitForFunction(modeFixture => {
      const panel = document.querySelector('.lsa-panel:not([hidden])');
      const field = panel?.querySelector('.lsa-form textarea');
      return field && !field.disabled && !field.readOnly && !panel.inert &&
        (!modeFixture || panel.lingerGoalView?.sessionId === 's1');
    }, {}, modeFixture);
    await revealControl(page, '.lsa-form textarea');await page.type('.lsa-form textarea','private autonomy draft A');
    assert.equal(await page.$('[data-mode=project]'),null,'independent development is no longer an execution mode');
    await clickControl(page, '.chat-automation-history');
    await page.waitForFunction(()=>!document.getElementById('linger-autonomous').hidden);
    assert.equal(await page.$eval('.la-form',n=>n.hidden),true,'empty history has no new-task form');
    await clickControl(page, '.chat-automation-history');
    await page.waitForFunction(()=>!document.getElementById('linger-session-autonomy').hidden);
    assert.equal(await page.$eval('.lsa-form textarea',n=>n.value),'private autonomy draft A','switching execution view preserves draft');
    assert.equal(await page.$eval('#linger-autonomous',n=>n.hidden),true,'only one execution mode is displayed');

    assert.equal(await page.$('.lsa-checks'),null,'phone goal setup has no technical configuration fields');assert.equal(await page.$eval('.lsa-panel .lsa-form',form=>form.querySelectorAll('input,textarea').length),1);await clickControl(page, '.chat-automation-tasks > summary');await sleep(200);assert.equal(await page.$eval('.chat-automation-tasks',node=>node.open),true);await clickControl(page, '.chat-automation-tasks > summary');
    const autonomyShots=process.env.LINGER_AUTOMATION_SHOTS||path.join(require('node:os').tmpdir(),'linger-autonomy-phone-qa');fs.mkdirSync(autonomyShots,{recursive:true});
    await page.screenshot({path:path.join(autonomyShots,'panel-390.png')});
    for(const width of [430,390,320]){
      await page.setViewport({width,height:844,isMobile:true,hasTouch:true});
      assert.equal(await page.evaluate(()=>{const r=document.querySelector('#chat-automation').getBoundingClientRect();return r.width>0&&r.left>=0&&r.right<=innerWidth;}),true,'modal stays inside the phone viewport');
      assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),true,'real phone shell has no overflow');
      await page.screenshot({path:path.join(autonomyShots,'panel-'+width+'.png')});
    }
    await page.setViewport({width:390,height:844,isMobile:true,hasTouch:true});

    await revealControl(page, '[data-mode=session]');await page.focus('[data-mode=session]');await page.keyboard.press('ArrowRight');
    await page.waitForFunction(()=>document.querySelector('[data-mode=reply]').getAttribute('aria-selected')==='true'&&document.activeElement.dataset.mode==='reply');
    await page.keyboard.press('ArrowLeft');
    await page.waitForFunction(()=>document.querySelector('[data-mode=session]').getAttribute('aria-selected')==='true'&&document.activeElement.dataset.mode==='session');
    assert.equal(calls.some(c=>c.body.action==='enroll'||c.body.request?.action==='submitAutonomousGoal'),false,'switching views never submits or starts a task');
    await page.evaluate(()=>document.documentElement.dataset.theme='light');await sleep(300);
    await page.screenshot({path:path.join(autonomyShots,'panel-light-390.png')});
    await page.evaluate(()=>document.documentElement.dataset.theme='dark');
    assert.equal(await page.$('[data-mode=project]'),null,'independent development is no longer an execution mode');
    await clickControl(page, '.chat-automation-history');await sleep(250);await page.screenshot({path:path.join(autonomyShots,'project-390.png')});
    await page.click('.chat-auto-close');
    await page.waitForFunction(()=>!document.getElementById('chat-automation').open&&!history.state?.automation);
    assert.equal(await page.evaluate(()=>document.activeElement.classList.contains('chat-more-entry')),true);
    assert.equal(await page.$$eval('#chat-screen > .topbar > button',nodes=>nodes.filter(n=>getComputedStyle(n).display!=='none'&&!n.hidden).map(n=>n.className).length),2,'only back and more occupy the phone header');
    await openAutomation();
    await clickControl(page, '[data-mode=reply]');
    await page.waitForFunction(()=>!document.getElementById('busy-sheet').hidden);
    assert.equal(await page.$eval('#busy-sheet',n=>n.closest('#chat-automation')!==null),true,'reply settings belong to the unified controller');
    await sleep(250);await page.screenshot({path:path.join(autonomyShots,'reply-mode-390.png')});
    if(modeFixture){
      assert.match(await page.$eval('.chat-automation-state',n=>n.textContent),/执行中|按目标执行/);
      assert.equal(await page.$eval('#busy-note',n=>n.value),fixedSettings.sessions.s1.note,'reply settings are loaded before enabling');
      const before=calls.length;await page.click('#busy-sheet [data-minutes="30"]');
      await sleep(150);assert.equal(calls.slice(before).some(c=>c.body.enabled===true||c.body.action==='control'),false,'choosing duration does not activate');
      await page.click('.chat-automation-primary');
      await page.waitForFunction(()=>document.querySelector('.chat-automation-state').textContent.includes('正在切换'));
      await page.click('.chat-auto-close');await page.waitForFunction(()=>!history.state?.automation);await page.click('#back-btn');await openSession(page,'s2');await openAutomation();await clickControl(page, '[data-mode=reply]');
      await page.click('#busy-sheet [data-minutes="30"]');await page.click('.chat-automation-primary');
      await page.waitForFunction(()=>document.querySelector('.chat-automation-state').textContent.includes('自动回复'));
      await sleep(1200);
      await page.click('.chat-auto-close');await page.waitForFunction(()=>!history.state?.automation);await page.click('#back-btn');await openSession(page,'s1');await openAutomation();
      await page.waitForFunction(()=>document.querySelector('.chat-automation-state').textContent.includes('自动回复'));
      const changed=calls.slice(before),control=changed.findIndex(c=>c.path==='/api/session-autonomy'&&c.body.action==='control'),enable=changed.findIndex(c=>c.path==='/api/busy-auto'&&c.body.enabled===true&&c.body.sessionId==='s1');
      assert.ok(control>=0&&enable>control);assert.ok(drainReads>=2&&otherConfigured,'configuring another chat does not cancel a pending handoff');assert.equal(fixedSettings.sent.s1.used,2,'mode switch preserves reply count');assert.equal(modeGoal.goal.rounds_used,2,'mode switch preserves goal budget');
      await clickControl(page, '[data-mode=session]');assert.equal(modeGoal.goal.mode,'auto_reply','view selection does not change execution mode');await clickControl(page, '[data-mode=reply]');
      await page.screenshot({path:path.join(autonomyShots,'reply-active-390.png')});
    }

    await page.click('.chat-automation-reply-details > summary');await sleep(200);await page.screenshot({path:path.join(autonomyShots,'reply-details-390.png')});
    await page.setViewport({width:320,height:720,isMobile:true,hasTouch:true});await sleep(200);
    assert.equal(await page.$eval('.chat-automation-reply-details',n=>n.scrollWidth<=n.clientWidth),true,'expanded reply settings fit 320px');
    await page.screenshot({path:path.join(autonomyShots,'reply-details-320.png')});
    await page.setViewport({width:390,height:844,isMobile:true,hasTouch:true});
    assert.equal(await page.$eval('#chat-automation',n=>n.matches(':modal')),true,'native modal isolates chat');
    await page.focus('#busy-note');await page.keyboard.press('Tab');
    assert.equal(await page.evaluate(()=>!!document.activeElement.closest('#chat-automation')),true,'tab stays in modal');
    await page.$eval('#busy-note',n=>{n.value='staged draft';n.dispatchEvent(new Event('input',{bubbles:true}));});
    await page.keyboard.press('Escape');await page.waitForFunction(()=>!history.state?.automation);
    assert.equal(await page.$eval('#chat-screen',n=>n.hidden),false,'Escape preserves chat');
    await openAutomation();await clickControl(page, '[data-mode=reply]');
    assert.equal(await page.$eval('#busy-note',n=>n.value),'staged draft','closing preserves unapplied reply draft');
    await page.setViewport({width:390,height:420,isMobile:true,hasTouch:true});
    await page.waitForFunction(()=>document.querySelector('#chat-automation').classList.contains('is-compact'));
    assert.equal(await page.$eval('.chat-automation-primary',n=>{const r=n.getBoundingClientRect();return r.bottom<=innerHeight&&r.top>=0;}),true,'keyboard-height footer stays reachable');
    await page.screenshot({path:path.join(autonomyShots,'reply-keyboard-390.png')});
    await page.setViewport({width:390,height:844,isMobile:true,hasTouch:true});
    await page.evaluate(()=>history.back());await page.waitForFunction(()=>!document.getElementById('chat-automation').open);
    assert.equal(await page.$eval('#chat-screen',n=>n.hidden),false,'Back closes only the modal');
    await openAutomation();await clickControl(page, '[data-mode=reply]');
    await page.mouse.click(3,3);await page.waitForFunction(()=>!history.state?.automation);
    assert.equal(await page.$eval('#chat-screen',n=>n.hidden),false,'backdrop dismisses settings only');
    await openAutomation();await clickControl(page, '[data-mode=reply]');
    await page.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'reduce'}]);
    assert.equal(await page.$eval('#chat-automation',n=>getComputedStyle(n).animationName),'none');
    if(modeFixture){
      const savedBefore=calls.length;await page.click('.chat-automation-primary');
      await page.waitForFunction(()=>document.querySelector('.chat-automation-primary').textContent==='已启用自动回复');
      const saved=calls.slice(savedBefore).find(c=>c.path==='/api/busy-auto'&&c.body.enabled===true);
      assert.equal(saved.body.note,'staged draft');assert.equal('minutes' in saved.body,false,'editing active reply does not restart its duration');
      assert.equal('untilManual' in saved.body,false);assert.equal(fixedSettings.sent.s1.used,2);
    }
    await page.$eval('#app',n=>n.inert=true);
    await page.waitForFunction(()=>document.getElementById('chat-automation').inert);
    await page.$eval('#app',n=>n.inert=false);
    await page.waitForFunction(()=>!document.getElementById('chat-automation').inert);
    await page.click('.chat-auto-close');
    await page.waitForFunction(()=>document.getElementById('busy-sheet').hidden&&!history.state?.automation);
    await page.click('.chat-more-entry');
    await page.screenshot({path:path.join(autonomyShots,'more-390.png')});
    assert.equal(await page.$eval('#busy-btn',n=>n.hidden),true,'automatic reply is no longer a separate menu entry');
    assert.equal(await page.$('#mirror-btn, #mirror-sheet'),null,'The conversation has no duplicate execution page');
    await page.keyboard.press('Escape');
    assert.equal(await page.$eval('#chat-actions-menu',n=>n.hidden),true);
    assert.equal(await page.evaluate(()=>document.activeElement.classList.contains('chat-more-entry')),true,'Escape restores trigger focus');
    await page.type('#input', 'draft-A');
    await page.evaluate(() => {
      const bytes = Uint8Array.from(atob('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/lWQAAAAASUVORK5CYII='), c => c.charCodeAt(0));
      const data = new DataTransfer(); data.items.add(new File([bytes], 'one.png', { type: 'image/png' }));
      const input = document.getElementById('attach-input'); input.files = data.files; input.dispatchEvent(new Event('change', { bubbles: true }));
    });
    await page.waitForFunction(() => document.querySelectorAll('#attach-strip img').length > 0);
    await page.evaluate(() => window.LingerMobileAccounts.open());
    assert.equal(await page.$eval('[data-account-unread]', node => node.textContent), modeFixture?'0 未读':'1 未读', 'reading conversations reduces account count');
    await page.click('#mobile-account-panel [data-add]');
    await page.type('#account-login-email', 'b@example.com'); await page.type('#account-login-pass', 'fixture-password'); await page.click('#account-login button[type="submit"]');
    await waitAccount(page, 'b@example.com');
    assert.equal(await page.evaluate(() => window.__sameDocument), 'retained', 'switch reconstructs context without document reload');
    await openSession(page);
    await openSession(page, 's2');
    assert.equal(await page.$eval('#input', node => node.value), '');
    await openAutomation();
    assert.equal(await page.$eval('.lsa-form textarea',node=>node.value),'','account B cannot see account A autonomy draft');
    await page.click('.chat-auto-close');await page.waitForFunction(()=>!history.state?.automation);
    assert.equal(await page.$eval('#messages', node => node.textContent.includes('a@example.com')), false);
    if(process.argv.includes('--automation-only')){assert.deepEqual(errors,[]);assert.equal(calls.some(c=>c.body.request?.action==='submitAutonomousGoal'),false);console.log(JSON.stringify({ok:true,automationOnly:true,modeFixture,executionModes:2,existingTaskManager:true,accountDraftIsolation:true,modelCalls:0}));return;}
    const previews = path.join(require('node:os').tmpdir(), 'linger-multi-account-qa'); fs.mkdirSync(previews, { recursive: true });
    await page.screenshot({ path: path.join(previews, 'chat-b.png') });
    await page.screenshot({path:path.join(autonomyShots,'entry-390.png')});
    await page.evaluate(() => LingerMobileAccounts.open());
    const unreadFor = email => page.evaluate(email => [...document.querySelectorAll('.account-panel-row')].find(row => row.textContent.includes(email)).querySelector('[data-account-unread]').textContent, email);
    assert.equal(await unreadFor('b@example.com'), '0 未读', 'reading both conversations clears B count');
    await page.waitForFunction(text => [...document.querySelectorAll('.account-panel-row')]
      .find(row => row.textContent.includes('a@example.com')).querySelector('[data-account-unread]').textContent === text,
    {}, modeFixture ? '0 未读' : '1 未读');
    assert.equal(await unreadFor('a@example.com'), modeFixture?'0 未读':'1 未读', 'A refreshes its unread count while B stays active');
    await page.screenshot({ path: path.join(previews, 'accounts.png') });
    await swipeDrawer(125);
    if(process.env.LINGER_AUTONOMY_ENTRY_ONLY){assert.deepEqual(errors,[]);console.log('PASS: modal execution at 430/390/320 and keyboard height; protected focus, Back/Escape, staged reply, retained drafts and budget, safe mode handoff and account isolation');return;}
    const beforeSwitch = calls.filter(call => /\/_account\/(login|logout)/.test(call.path)).length;
    await page.evaluate(() => {
      const proto = LingerAccountStore.AccountStore.prototype;
      window.__originalUnreadGet = proto.get;
      window.__holdUnread = true;
      proto.get = async function (name, id) {
        const result = await window.__originalUnreadGet.call(this, name, id);
        if (window.__holdUnread && name === 'meta' && id.startsWith('unread:')) {
          window.__holdUnread = false;
          window.__unreadRefreshBlocked = true;
          await new Promise(resolve => { window.__releaseUnreadRefresh = resolve; });
        }
        return result;
      };
      window.__oldUnreadRefresh = LingerMobileAccounts.open();
    });
    await page.waitForFunction(() => window.__unreadRefreshBlocked);
    await switchTo(page, 'a@example.com'); await waitAccount(page, 'a@example.com');
    await page.evaluate(async () => {
      window.__releaseUnreadRefresh();
      await window.__oldUnreadRefresh;
      LingerAccountStore.AccountStore.prototype.get = window.__originalUnreadGet;
    });
    assert.equal(await page.$eval('#mobile-account-entry', node => node.textContent), 'a@example.com', 'old B refresh cannot replace committed A identity');
    assert.equal(await page.evaluate(() => LingerMobileAccounts.notificationContext()?.userId), 'user-a', 'display and API context keep the same account');
    await switchTo(page, 'a@example.com'); await waitAccount(page, 'a@example.com'); await openSession(page);
    assert.equal(await page.$eval('#input', node => node.value), 'draft-A');
    assert.ok(await page.$eval('#attach-strip', node => node.querySelectorAll('img').length));
    assert.equal(calls.filter(call => /\/_account\/(login|logout)/.test(call.path)).length, beforeSwitch, 'saved-account switch must not login/logout');
    await page.reload({ waitUntil: 'domcontentloaded' }); await waitAccount(page, 'a@example.com'); await openSession(page);
    assert.equal(await page.$eval('#input', node => node.value), 'draft-A');
    offlineB = true; await switchTo(page, 'b@example.com');
    await page.waitForFunction(() => document.getElementById('mobile-account-entry').textContent === 'b@example.com' && document.getElementById('account-err').textContent.includes('电脑离线'));
    assert.equal(await page.$eval('#messages', node => node.textContent.trim()), '');
    // A reconnect timer must not replace a form while the user is still typing.
    await page.type('#account-login-email', 'partial-account@example.com');
    await page.type('#account-login-pass', 'fixture-unsent-password');
    await page.evaluate(() => { window.__loginInputBeforeRetry = document.getElementById('account-login-email'); });
    await sleep(8600);
    assert.equal(await page.$eval('#account-login-email', node => node.value), 'partial-account@example.com', 'background reconnect keeps the typed email');
    assert.equal(await page.$eval('#account-login-pass', node => node.value), 'fixture-unsent-password', 'background reconnect keeps the in-memory password');
    assert.equal(await page.evaluate(() => document.getElementById('account-login-email') === window.__loginInputBeforeRetry), true, 'background reconnect does not rebuild the login form');
    offlineB = false; await switchTo(page, 'a@example.com'); await waitAccount(page, 'a@example.com');
    // Choosing an expired saved account expresses a switch intent. Repairing
    // its token must activate that account after login, rather than return to A.
    await page.evaluate(async () => {
      const db = await LingerAccountStore.AccountStore.open();
      await db.identity(null, (_, accounts) => { accounts.find(row => row.email === 'b@example.com').status = 'reauth_required'; });
    });
    await switchTo(page, 'b@example.com');
    await page.waitForFunction(() => !document.getElementById('pair-screen').hidden);
    assert.equal(await page.$eval('#account-login-email', node => node.value), 'b@example.com');
    await page.type('#account-login-pass', 'fixture-password');
    await page.click('#account-login button[type="submit"]');
    await waitAccount(page, 'b@example.com');
    await switchTo(page, 'a@example.com'); await waitAccount(page, 'a@example.com');
    const peer = await browser.newPage(); peer.setDefaultTimeout(15000); peer.on('pageerror', error => errors.push(error.message));
    await peer.goto(origin + '/phone/', { waitUntil: 'domcontentloaded' }); await waitAccount(peer, 'a@example.com'); await openSession(peer, 's2'); await peer.type('#input', 'peer-A');
    await sleep(300);
    await switchTo(page, 'b@example.com'); await waitAccount(page, 'b@example.com'); await waitAccount(peer, 'b@example.com');
    await switchTo(page, 'a@example.com'); await waitAccount(page, 'a@example.com'); await waitAccount(peer, 'a@example.com'); await openSession(page, 's2');
    assert.equal(await page.$eval('#input', node => node.value), 'peer-A', 'another tab flushes its own draft before shared pointer commits');
    await openSession(peer, 's2'); await peer.type('#input', '-unsaved');
    await peer.evaluate(() => { window.__originalPut = IDBObjectStore.prototype.put; IDBObjectStore.prototype.put = function (...args) { if (['drafts', 'conflicts', 'attachments'].includes(this.name)) throw new DOMException('fixture quota', 'QuotaExceededError'); return window.__originalPut.apply(this, args); }; });
    await switchTo(page, 'b@example.com');
    await page.waitForFunction(() => document.querySelector('[data-account-error]').textContent.includes('quota'));
    assert.equal(await page.$eval('#mobile-account-entry', node => node.textContent), 'a@example.com');
    assert.equal(await peer.$eval('#input', node => node.value), 'peer-A-unsaved');
    await peer.evaluate(() => { IDBObjectStore.prototype.put = window.__originalPut; });
    await page.keyboard.press('Escape'); await page.waitForFunction(() => !document.getElementById('mobile-account-panel').open);
    await page.$eval('#input', node => { node.value = 'main-page-unsaved'; node.dispatchEvent(new Event('input', { bubbles: true })); });
    await page.evaluate(() => { window.__originalPut = IDBObjectStore.prototype.put; IDBObjectStore.prototype.put = function(...args) { if (['drafts', 'conflicts', 'attachments'].includes(this.name)) throw new DOMException('undiscovered peer quota', 'QuotaExceededError'); return window.__originalPut.apply(this,args); }; });
    await switchTo(peer, 'b@example.com');
    try { await peer.waitForFunction(() => document.querySelector('[data-account-error]').textContent.includes('undiscovered peer quota'), { polling: 100 }); }
    catch(error) { console.error('MEMBERSHIP', await peer.evaluate(async()=>({entry:document.getElementById('mobile-account-entry').textContent,error:document.querySelector('[data-account-error]').textContent,locks:await navigator.locks.query()})), await page.evaluate(()=>({inert:document.getElementById('app').inert,error:document.querySelector('[data-account-error]').textContent,input:document.getElementById('input').value}))); throw error; }
    assert.equal(await peer.$eval('#mobile-account-entry', node => node.textContent), 'a@example.com', 'a newly opened tab must wait for the original tab even without any heartbeat');
    assert.equal(await page.$eval('#input', node => node.value), 'main-page-unsaved');
    await page.evaluate(() => { IDBObjectStore.prototype.put = window.__originalPut; });
    await peer.close();
    // A server acceptance arriving after the context is stopped is reconciled
    // with its original requestId, and never creates a B submission or resend.
    await page.reload({ waitUntil: 'domcontentloaded' }); await waitAccount(page, 'a@example.com'); await openSession(page, 's2');
    await page.$eval('#input', node => { node.value = 'late-ack-A'; node.dispatchEvent(new Event('input', { bubbles: true })); });
    delayReplies = true;
    await page.click('#send-btn');
    for (let tries = 0; !receipts.size && tries < 120; tries++) await sleep(25);
    assert.ok(receipts.size, 'reply reached fixture: ' + await page.$eval('body', node => node.textContent.slice(-1800)));
    const requestId = [...receipts.keys()].at(-1);
    await switchTo(page, 'b@example.com'); await waitAccount(page, 'b@example.com');
    await sleep(1400);
    const stored = await page.evaluate(async () => {
      const db = await LingerAccountStore.AccountStore.open();
      return db.tx(['submissions'], 'readonly', s => new Promise((resolve, reject) => { const req = s.submissions.getAll(); req.onsuccess = () => resolve(req.result); req.onerror = () => reject(req.error); }));
    });
    assert.equal(stored.find(row => row.requestId === requestId)?.scope.includes('user-a'), true);
    assert.equal(stored.some(row => row.scope.includes('user-b')), false);
    await switchTo(page, 'a@example.com'); await waitAccount(page, 'a@example.com');
    await page.waitForFunction(async id => {
      const db = await LingerAccountStore.AccountStore.open(), scope = LingerMobileAccounts.activeScope();
      return (await db.get('submissions', LingerAccountStore.recordKey(scope, id)))?.state === 'accepted';
    }, {}, requestId);
    assert.equal(calls.filter(call => call.path === '/api/reply' && call.body.requestId === requestId).length, 1);

    // A crashed initiator leaves a prepared tab, but a released Web Lock allows
    // the survivor to resume without changing the authoritative active account.
    await page.evaluate(async () => {
      const db = await LingerAccountStore.AccountStore.open(), meta = await db.meta();
      await db.put('meta', { id: 'switch', operationId: 'crashed-fixture', owner: 'dead-tab', sourceRevision: meta.revision, phase: 'preparing', at: Date.now() - 31000 });
      const bus = new BroadcastChannel('linger-accounts-v1');
      bus.postMessage({ type: 'prepare', tabId: 'dead-tab', operationId: 'crashed-fixture', revision: meta.revision });
      setTimeout(() => { bus.close(); window.dispatchEvent(new Event('focus')); }, 200);
    });
    await page.waitForFunction(() => !document.getElementById('app').inert, { polling: 100 });
    assert.equal(await page.$eval('#mobile-account-entry', node => node.textContent), 'a@example.com');

    await page.evaluate(() => LingerMobileAccounts.accountRequest('/_account/login', { email: 'a@example.com', password: 'fixture-password', kind: 'phone' }));
    await waitAccount(page, 'a@example.com');

    const notificationRoundTrip = await page.evaluate(async () => {
      const owner = LingerMobileAccounts.notificationContext(), db = await LingerAccountStore.AccountStore.open();
      return navigator.locks.request('linger-account-operation-v1', { mode: 'exclusive' }, async () => {
        const before = await db.meta(), connection = await db.get('meta', 'connection');
        const metadataOnly = await db.identity(null, () => {});
        const sameEpoch = metadataOnly.meta.identityEpoch === (before.identityEpoch ?? before.revision);
        await db.identity(null, (meta, accounts) => { meta.activeAccountId = accounts.find(a => a.userId === 'user-b').id; });
        const returned = await db.identity(null, (meta, accounts) => { meta.activeAccountId = accounts.find(a => a.userId === 'user-a').id; });
        await db.put('meta', { ...connection, revision: returned.meta.revision });
        return { sameEpoch, advanced: returned.meta.identityEpoch > metadataOnly.meta.identityEpoch, oldOwnerStillCurrent: await owner.isCurrent() };
      });
    });
    assert.deepEqual(notificationRoundTrip, { sameEpoch: true, advanced: true, oldOwnerStillCurrent: false }, 'A/B/A cannot authorize a notification callback from the first A context');
    await page.evaluate(() => window.dispatchEvent(new Event('focus')));
    await page.waitForFunction(async () => !document.getElementById('app').inert && await LingerMobileAccounts.notificationContext()?.isCurrent(), { polling: 100 });

    // A suspended/missed-broadcast page must validate the shared pointer
    // before even initiating another API request with its old A credential.
    const staleRequests = calls.length;
    const staleResult = await page.evaluate(async () => {
      const db = await LingerAccountStore.AccountStore.open();
      await db.identity(null, (meta, accounts) => { meta.activeAccountId = accounts.find(a => a.userId === 'user-b').id; });
      try { await window.lingerMobileApi('/api/quick-commands'); return 'sent'; } catch (error) { return error.message; }
    });
    assert.equal(staleResult, 'account_context_stopped');
    assert.equal(calls.slice(staleRequests).some(call => call.path === '/api/quick-commands' && call.token === 'phone-a'), false);
    await waitAccount(page, 'b@example.com');
    await switchTo(page, 'a@example.com'); await waitAccount(page, 'a@example.com');

    // A notification remains durably paused across reauthentication, then
    // opens only its original account/workspace even with identical session IDs.
    await page.evaluate(async () => {
      const db = await LingerAccountStore.AccountStore.open();
      await db.identity(null, (_, accounts) => { const row = accounts.find(a => a.userId === 'user-b'); row.token = ''; row.status = 'reauth_required'; });
      await LingerMobileAccounts.notification({ notificationId: 'paused-b', userId: 'user-b', workspaceId: 'workspace-user-b', sessionId: 's2', bindingGeneration: 'binding-b' });
    });
    assert.equal(await page.evaluate(async () => !!await (await LingerAccountStore.AccountStore.open()).get('meta', 'pendingNotification')), true);
    await page.$eval('#account-login-email', node => { node.value = 'b@example.com'; });
    await page.type('#account-login-pass', 'fixture-password'); await page.click('#account-login button[type="submit"]');
    try { await page.waitForFunction(() => document.getElementById('mobile-account-entry').textContent === 'b@example.com' && !document.getElementById('chat-screen').hidden, { polling: 100 }); }
    catch(error) { console.error('NOTIFICATION', await page.evaluate(async () => ({ entry: document.getElementById('mobile-account-entry').textContent, gate: document.getElementById('account-err').textContent, error: document.querySelector('[data-account-error]').textContent, pending: await (await LingerAccountStore.AccountStore.open()).get('meta', 'pendingNotification'), inert: document.getElementById('app').inert }))); throw error; }
    assert.equal(await page.evaluate(async () => await (await LingerAccountStore.AccountStore.open()).get('meta', 'pendingNotification') || null), null);
    await switchTo(page, 'a@example.com'); await waitAccount(page, 'a@example.com');

    const conflict = await page.evaluate(async () => {
      const db = await LingerAccountStore.AccountStore.open(), scope = LingerMobileAccounts.activeScope();
      await db.saveDrafts(scope, [['fixture-conflict', { text: 'first copy', images: [] }]], new Map(), 'tab-one');
      const result = await db.saveDrafts(scope, [['fixture-conflict', { text: 'second copy', images: [] }]], new Map(), 'tab-two');
      return { copies: (await db.partition('conflicts', scope)).filter(row => row.sessionId === 'fixture-conflict').map(row => row.text), source: (await db.get('drafts', LingerAccountStore.recordKey(scope, 'fixture-conflict'))).text, count: result.conflicts.length };
    });
    assert.deepEqual(conflict, { copies: ['second copy'], source: 'first copy', count: 1 });
    const deletedConflicts = await page.evaluate(async () => {
      const db = await LingerAccountStore.AccountStore.open(), scope = LingerMobileAccounts.activeScope();
      const outcomes = [];
      for (const sent of [false, true]) {
        const id = sent ? 'sent-draft-revision' : 'cleared-draft-revision', author = new Map();
        await db.saveDrafts(scope, [[id, { text: 'original', images: [] }]], author, 'author');
        const originalRevision = author.get(id), stale = new Map(author);
        if (sent) await db.prepareSubmission(scope, { requestId: 'sent-revision-fixture', sessionId: id, text: 'original' }, 'author', author);
        else await db.saveDrafts(scope, [[id, { text: '', images: [] }]], author, 'author');
        const cleared = await db.get('drafts', LingerAccountStore.recordKey(scope, id));
        const fresh = new Map([[id, cleared?.revision || 0]]);
        await db.saveDrafts(scope, [[id, { text: 'new draft', images: [] }]], fresh, 'fresh-tab');
        const result = await db.saveDrafts(scope, [[id, { text: 'stale original', images: [] }]], stale, 'stale-tab');
        const current = await db.get('drafts', LingerAccountStore.recordKey(scope, id));
        const copies = (await db.partition('conflicts', scope)).filter(row => row.sessionId === id);
        outcomes.push({ sent, tombstone: cleared?.deleted === true, monotonic: cleared?.revision > originalRevision && current.revision > cleared.revision, text: current.text, conflicts: result.conflicts.length, copy: copies[0]?.text, authorRevision: author.get(id) === cleared?.revision });
      }
      return outcomes;
    });
    for (const result of deletedConflicts) assert.deepEqual(result, { sent: result.sent, tombstone: true, monotonic: true, text: 'new draft', conflicts: 1, copy: 'stale original', authorRevision: true });


    // Removal deletes identity and all of its durable partitions together.
    await page.evaluate(() => LingerMobileAccounts.open());
    await page.evaluate(() => {
      const row = [...document.querySelectorAll('.account-panel-row')].find(row => row.textContent.includes('a@example.com'));
      [...row.querySelectorAll('button')].find(button => button.textContent === '移除').click();
    });
    await page.waitForFunction(() => document.getElementById('mobile-account-entry').textContent === 'Linger 账号');
    const removed = await page.evaluate(async () => {
      const db = await LingerAccountStore.AccountStore.open();
      return { accounts: await db.accounts(), rows: await db.tx(['drafts', 'attachments', 'submissions', 'conflicts'], 'readonly', async s => {
        const all = []; for (const table of Object.values(s)) all.push(...await new Promise(resolve => { const req = table.getAll(); req.onsuccess = () => resolve(req.result); })); return all;
      }) };
    });
    assert.deepEqual(removed.accounts.map(a => a.userId), ['user-b']);
    assert.equal(removed.rows.some(row => row.scope?.includes('user-a')), false);

    // Storage blocked at page creation has an explicit temporary read-only
    // choice; it cannot erase the composer's text or send an unrecorded reply.
    const temporary = await browser.newPage();
    temporary.on('pageerror', error => errors.push(error.message));
    await temporary.evaluateOnNewDocument(() => {
      Object.defineProperty(window, 'localStorage', { get() { throw new DOMException('blocked', 'SecurityError'); } });
      IDBFactory.prototype.open = () => { throw new DOMException('blocked', 'SecurityError'); };
    });
    await temporary.goto(origin + '/phone/', { waitUntil: 'domcontentloaded' });
    await temporary.waitForSelector('[data-temporary]:not([hidden])'); await temporary.click('[data-temporary]');
    await temporary.type('#account-login-email', 'b@example.com'); await temporary.type('#account-login-pass', 'fixture-password'); await temporary.click('#account-login button[type="submit"]');
    await temporary.waitForFunction(() => document.getElementById('mobile-account-entry').textContent.includes('b@example.com · 临时只读'));
    await openSession(temporary);
    const postsBefore = calls.filter(call => call.path === '/api/reply').length;
    await temporary.type('#input', 'do not lose this'); await temporary.click('#send-btn'); await sleep(200);
    assert.equal(await temporary.$eval('#input', node => node.value), 'do not lose this');
    assert.equal(calls.filter(call => call.path === '/api/reply').length, postsBefore);
    await temporary.close();
    const imported = await browser.newPage(); imported.setDefaultTimeout(15000);
    imported.on('pageerror', error => errors.push(error.message));
    await imported.goto(origin + '/phone/?addAccount=1#s=phone-a', { waitUntil: 'domcontentloaded' });
    await waitAccount(imported, 'a@example.com');
    assert.equal(new URL(imported.url()).hash, '');
    assert.equal(new URL(imported.url()).search, '');
    assert.equal(await imported.evaluate(async () => await (await LingerAccountStore.AccountStore.open()).get('meta', 'incomingLogin') || null), null);
    await imported.close();
    assert.deepEqual(errors, [], 'no cross-context UI exceptions');
    console.log('PASS: saved switching, Blob drafts/conflicts, offline, peer barrier/rollback without heartbeats, monotonic deletion/send revisions, late acceptance without resend, crashed initiator, notification reauthentication, atomic removal, blocked-storage read-only');
  } finally {
    if (browser) await browser.close();
    for (const res of streams) res.end();
    server.closeAllConnections(); await new Promise(resolve => server.close(resolve));
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
