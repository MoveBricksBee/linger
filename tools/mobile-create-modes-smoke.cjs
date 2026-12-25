// Real phone assets: creation modes, history handoff, touch and keyboard behavior.
// --creation-only covers creation/workflow interactions without notification routing.
// --notification-only exercises the shipped Service Worker and chooser handoff.
// --workflow-details-load covers late failure after leaving a workflow conversation.
'use strict';
const assert = require('node:assert/strict');
const { once } = require('node:events');
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const runtime = require('./decision-test-runtime.cjs');
const creationOnly = process.argv.includes('--creation-only');
const notificationOnly = process.argv.includes('--notification-only');
const workflowDetailsLoadOnly = process.argv.includes('--workflow-details-load');
const workflowRepairDraftOnly = process.argv.includes('--workflow-repair-draft');
const outputArg = process.argv.slice(2).find(arg => !arg.startsWith('--'));
const out = outputArg && path.resolve(outputArg);
if (out) fs.mkdirSync(out, { recursive: true });

(async () => {
  const mock = spawn(process.execPath, [path.join(__dirname, 'mobile-ui-mock.cjs')], {
    env: { ...process.env, LINGER_MOBILE_MOCK_PORT: '0' }, windowsHide: true,
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  let browser;
  try {
    const origin = await new Promise((resolve, reject) => {
      let log = '';
      const timer = setTimeout(() => reject(Error('Mock startup: ' + log)), 10000);
      mock.once('error', reject);
      mock.stderr.on('data', chunk => log += chunk);
      mock.stdout.on('data', chunk => {
        log += chunk;
        const match = log.match(/http:\/\/127\.0\.0\.1:\d+/);
        if (match) { clearTimeout(timer); resolve(match[0]); }
      });
    });
    browser = await runtime.puppeteer().launch({
      executablePath: runtime.browserPath(),
      headless: true, windowsHide: true, args: ['--no-first-run', '--disable-gpu'],
    });
    const page = await browser.newPage(), errors = [];
    page.setDefaultTimeout(8000);
    page.on('pageerror', error => errors.push(error.message));
    await page.setRequestInterception(true);
    let replies = 0;
    const repairReplies = [];
    let rejectRepairReply = false;
    const workflowScripts = [];
    page.on('request', request => {
      const route = new URL(request.url()).pathname;
      if (workflowDetailsLoadOnly && route === '/workflows.js') {
        workflowScripts.push(request);
        return;
      }
      if (route === '/api/reply') {
        replies++;
        if (workflowRepairDraftOnly) {
          const payload = JSON.parse(request.postData());
          repairReplies.push(payload);
          if (rejectRepairReply) {
            rejectRepairReply = false;
            return request.respond({ contentType: 'application/json', body: JSON.stringify({
              ok: false, deliveryRejected: true, error: 'Fixture rejected the repair', requestId: payload.requestId,
            }) });
          }
        }
      }
      if (route === '/api/workflows') {
        const payload = JSON.parse(request.postData() || '{}');
        if (workflowDetailsLoadOnly && payload.action === 'conversation') {
          return request.respond({ contentType: 'application/json', body: JSON.stringify({
            runId: payload.runId, revision: 1, messages: [],
          }) });
        }
        return request.respond({ contentType: 'application/json', body: JSON.stringify({
          templates: [], runs: [], catalog: { templates: [], executionEnabled: true },
        }) });
      }
      request.continue();
    });
    const shot = async name => { if (out) await page.screenshot({ path: path.join(out, name + '.png') }); };
    const tap = async selector => {
      const rect = await page.$eval(selector, element => {
        const r = element.getBoundingClientRect();
        const hit = document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2);
        return { x: r.x + r.width / 2, y: r.y + r.height / 2,
          reachable: !element.closest('[hidden], [inert]') && r.height > 0
            && r.top >= 0 && r.bottom <= visualViewport.height + 1
            && (hit === element || element.contains(hit)) };
      });
      assert.ok(rect.reachable, selector + ' is reachable');
      await page.touchscreen.tap(rect.x, rect.y);
    };
    const waitClosed = () => page.waitForFunction(() =>
      document.getElementById('create-mode-sheet').hidden && !history.state?.lingerCreateMode
        && !lingerCreateModes.handlesHistory);
    const open = async () => {
      await tap('#compose-btn');
      await page.waitForSelector('#create-mode-sheet:not([hidden])');
      await page.$eval('.create-mode-panel', element => Promise.all(element.getAnimations().map(animation => animation.finished)));
    };
    const checkNotificationNavigation = async () => {
      await page.waitForFunction(() => navigator.serviceWorker.controller && !history.state?.view);
      const target = await browser.waitForTarget(
        target => target.type() === 'service_worker' && target.url() === origin + '/sw.js',
        { timeout: 8000 },
      );
      const worker = await target.worker();
      // Exercise notificationclick, durable delivery, and the page ACK without an OS alert.
      const clickNotification = data => worker.evaluate(async data => {
        let work;
        const event = new Event('notificationclick');
        event.notification = { data, close() {} };
        event.waitUntil = promise => { work = promise; };
        self.dispatchEvent(event);
        if (!work) throw Error('Notification click was not handled');
        await work;
      }, data);
      const notice = { userId: 'mock-user', workspaceId: 'mock-workspace', bindingGeneration: 'mock-binding', sessionId: 's3' };
      await clickNotification({ notificationId: 'legacy-notice', sessionId: notice.sessionId });
      assert.match(await page.$eval('[data-account-error]', node => node.textContent), /通知版本较旧/);
      assert.equal(await page.$eval('#chat-screen', node => node.hidden), true);
      await page.$eval('#mobile-account-panel', panel => panel.close());

      await open();
      await clickNotification({ ...notice, notificationId: 'paired-notice' });
      const { accountMessage, ...opened } = await page.evaluate(async notificationId => {
        const db = await LingerAccountStore.AccountStore.open();
        const meta = await db.meta();
        return {
          mode: meta.mode,
          view: history.state?.view || null,
          chooserClosed: document.getElementById('create-mode-sheet').hidden && !lingerCreateModes.handlesHistory,
          chatVisible: !document.getElementById('chat-screen').hidden,
          pending: !!await db.get('meta', 'pendingNotification'),
          workerAcked: !await db.get('intents', notificationId),
          accountMessage: document.querySelector('[data-account-error]').textContent,
        };
      }, 'paired-notice');
      assert.deepEqual(opened, {
        mode: 'direct', view: notice.sessionId, chooserClosed: true, chatVisible: true, pending: false, workerAcked: true,
      }, 'Notification opens the paired workspace and consumes the chooser history. Account message: ' + accountMessage);
      await shot('notification-opened');
      await page.evaluate(() => history.back());
      await page.waitForSelector('#list-screen:not([hidden])');
      assert.equal(await page.$eval('#list-screen', element => element.inert), false);
      assert.ok(await page.$eval('#create-mode-sheet', element => element.hidden));

      const saveUndeliveredClick = data => worker.evaluate(async data => {
        const db = await LingerAccountStore.AccountStore.open();
        await db.put('intents', { ...data, id: data.notificationId, createdAt: data.createdAt ?? Date.now() });
      }, data);
      const waitForRecoveredClick = async data => {
        await page.waitForFunction(sessionId => history.state?.view === sessionId && !document.getElementById('chat-screen').hidden, {}, data.sessionId);
        await page.waitForFunction(async id => {
          const db = await LingerAccountStore.AccountStore.open();
          return !await db.get('intents', id) && !await db.get('meta', 'pendingNotification');
        }, {}, data.notificationId);
      };
      const backFromNotification = async () => {
        await tap('#back-btn');
        try {
          await page.waitForSelector('#list-screen:not([hidden])');
        } catch (error) {
          const state = await page.evaluate(() => ({ history: history.state, title: document.getElementById('chat-title').textContent,
            focus: document.activeElement?.id, modals: [...document.querySelectorAll('dialog[open]')].map(dialog => dialog.id) }));
          throw Error('Notification back button failed: ' + JSON.stringify(state), { cause: error });
        }
      };
      const resumed = { ...notice, sessionId: 's2', notificationId: 'resumed-after-lock' };
      await saveUndeliveredClick(resumed);
      // Model a page waking after the worker's retry window, with no in-flight message.
      await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
      await waitForRecoveredClick(resumed);

      const cold = { ...notice, notificationId: 'cold-start-after-lock' };
      await saveUndeliveredClick(cold);
      await page.reload({ waitUntil: 'domcontentloaded' });
      await waitForRecoveredClick(cold);
      await page.evaluate(() => history.back());
      await page.waitForSelector('#list-screen:not([hidden])');

      await tap('#mobile-account-entry');
      await page.waitForSelector('#mobile-account-panel[open]');
      await clickNotification({ ...notice, notificationId: 'from-account-drawer' });
      await shot('notification-from-account-drawer');
      assert.equal(await page.$eval('#mobile-account-panel', dialog => dialog.open), false,
        'The account drawer must not cover the chat opened by a notification');
      assert.equal(await page.evaluate(() => document.activeElement.id), 'chat-title');
      await page.keyboard.press('Tab');
      assert.equal(await page.evaluate(() => document.getElementById('chat-screen').contains(document.activeElement)), true);
      await backFromNotification();

      const latest = { ...notice, sessionId: 's1', notificationId: 'a-latest-locked-click' };
      const earlier = { ...notice, notificationId: 'z-earlier-locked-click', createdAt: Date.now() - 2000 };
      await saveUndeliveredClick(earlier);
      await saveUndeliveredClick(latest);
      await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
      await page.waitForFunction(async id => !await (await LingerAccountStore.AccountStore.open()).get('intents', id), {}, earlier.notificationId);
      await waitForRecoveredClick(latest);

      const imageSelector = '#messages .message-image img';
      await page.waitForSelector(imageSelector);
      await page.$eval(imageSelector, image => image.click());
      await page.waitForSelector('#image-lightbox[open]');
      assert.equal(await page.evaluate(() => history.state?.lightbox), true);
      const fromImage = { ...notice, sessionId: 's2', notificationId: 'from-image-preview' };
      await clickNotification(fromImage);
      await waitForRecoveredClick(fromImage);
      assert.equal(await page.$eval('#image-lightbox', dialog => dialog.open), false);
      await backFromNotification();
      assert.equal(await page.evaluate(() => history.state?.view ?? null), null, 'Back skips the previous chat and its image');

      await open(); await tap('#create-conversation');
      await page.waitForSelector('#compose-sheet[data-panel-state="open"]');
      const draft = '切到通知会话前编写的草稿';
      await page.$eval('#compose-text', (field, draft) => {
        field.value = draft;
        field.dispatchEvent(new Event('input', { bubbles: true }));
      }, draft);
      const fromCompose = { ...notice, notificationId: 'from-compose' };
      await clickNotification(fromCompose);
      await waitForRecoveredClick(fromCompose);
      await page.waitForSelector('#compose-sheet[hidden]');
      assert.equal(await page.$eval('#compose-text', field => field.value), draft);
      assert.equal(await page.$eval('#chat-screen', chat => chat.inert), false);
      await backFromNotification();

      await page.setViewport({ width: 320, height: 680, isMobile: true, hasTouch: true });
      await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
      await page.evaluate(() => lingerMobileApplyTheme('light'));
      await open(); await tap('#workflow-launch');
      await page.waitForSelector('#linger-workflows:not([hidden])');
      const fromWorkflow = { ...notice, notificationId: 'from-workflow' };
      await clickNotification(fromWorkflow);
      await waitForRecoveredClick(fromWorkflow);
      assert.equal(await page.$eval('#linger-workflows', overlay => overlay.hidden), true);
      assert.equal(await page.evaluate(() => history.state?.lingerWorkflow ?? null), null);
      await shot('notification-from-workflow-320');
      await backFromNotification();

      await clickNotification({ ...notice, workspaceId: 'other-workspace', notificationId: 'other-workspace-notice' });
      assert.match(await page.$eval('[data-account-error]', node => node.textContent), /原工作区不可用/);
      assert.equal(await page.$eval('#chat-screen', node => node.hidden), true, 'Same session ID in another workspace is not opened');
      assert.deepEqual(errors, []);
      console.log('PASS: notification recovery, latest click, account drawer focus, lightbox and workflow history, compose draft, and scoped ACK.');
    };
    const cdp = await page.createCDPSession();
    const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
    const beginDrag = async (selector = '.create-mode-handle') => {
      const point = await page.$eval(selector, element => {
        const r = element.getBoundingClientRect(); return { x: r.x + r.width / 2, y: r.y + r.height / 2 };
      });
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [point] });
      return point;
    };
    const moveDrag = async (point, dx, dy, steps = 8, interval = 30) => {
      for (let i = 1; i <= steps; i++) {
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{
          x: point.x + dx * i / steps, y: point.y + dy * i / steps,
        }] });
        await pause(interval);
      }
    };
    const endDrag = type => cdp.send('Input.dispatchTouchEvent', { type: type || 'touchEnd', touchPoints: [] });
    const dragOffset = () => page.$eval('.create-mode-panel', element => new DOMMatrix(getComputedStyle(element).transform).m42);
    const waitSnapped = () => page.waitForFunction(() => {
      const sheet = document.getElementById('create-mode-sheet');
      return !sheet.hidden && !sheet.classList.contains('is-dragging')
        && Math.abs(new DOMMatrix(getComputedStyle(sheet.querySelector('.create-mode-panel')).transform).m42) < 1;
    });
    await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
    await page.goto(origin + '/#k=mock', { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('.session-item');
    assert.equal(await page.evaluate(() => typeof window.lingerWorkflows), 'undefined', 'List startup leaves workflow assets idle');
    assert.equal(await page.$$('.search-row #workflow-launch').then(items => items.length), 0);
    assert.equal(await page.$$('#workflow-launch').then(items => items.length), 1);
    if (workflowDetailsLoadOnly) {
      await page.evaluate(() => {
        const original = window.lingerInteractions.notify;
        window.__workflowLoadMessages = [];
        window.lingerInteractions.notify = (...args) => {
          if (args[0] === '加载工作流失败，请重试') window.__workflowLoadMessages.push(args[1]);
          return original(...args);
        };
      });
      const now = Date.now();
      await fetch(origin + '/mock/workflow-runs', { method: 'POST', body: JSON.stringify([{
        id: 'load-test-run', title: 'Fixture workflow', listEngine: 'cursor', status: 'needs_input',
        createdAt: now, updatedAt: now, revision: 1, sessionIds: [],
      }]) });
      const runRow = '[data-workflow-run="load-test-run"]';
      const details = '#workflow-conversation-screen:not([hidden]) .sl-conversation-details';
      const openConversation = async () => {
        await page.waitForSelector(runRow, { visible: true });
        await tap(runRow);
        await page.waitForSelector(details, { visible: true });
      };
      const fail = async () => {
        for (let n = 0; n < 80 && !workflowScripts.length; n++) {
          await new Promise(resolve => setTimeout(resolve, 50));
        }
        assert.equal(workflowScripts.length, 1, 'One shared workflow script load');
        await workflowScripts.shift().abort('failed');
        await page.waitForFunction(() => !document.querySelector('script[src^="/workflows.js"]'));
      };
      await openConversation();
      await tap(details);
      await tap('#workflow-conversation-screen .sl-conversation-back');
      await page.waitForFunction(() => !history.state?.workflowChat);
      await openConversation();
      await fail();
      assert.deepEqual(await page.evaluate(() => window.__workflowLoadMessages), [],
        'A failed request from the previous visit cannot interrupt a reopened workflow');
      await tap(details);
      await fail();
      assert.deepEqual(await page.evaluate(() => window.__workflowLoadMessages), ['error'],
        'Failure during the current visit remains actionable');
      await page.waitForSelector(details + ':not([aria-disabled])');
      assert.deepEqual(errors, []);
      console.log('Mobile workflow detail loading passed: superseded failure ignored, current failure shown, retry unlocked.');
      return;
    }
    if (workflowRepairDraftOnly) {
      await page.evaluate(() => lingerOpenListSession('s1'));
      await page.waitForSelector('#input', { visible: true });
      await page.type('#input', 'Existing draft in A');
      await page.evaluate(() => history.back());
      await page.waitForSelector('#list-screen:not([hidden])');
      await open(); await tap('#workflow-launch');
      await page.waitForSelector('#linger-workflows:not([hidden])');
      const findings = Array.from({ length: 10 }, (_, i) => ({
        severity: i < 3 ? 'P1' : 'P2', file: 'src/reply.rs', line: 40 + i,
        impact: '第 '+(i+1)+' 项的晚到回执无法关联到原发送。',
        description: '收到晚到回执时，输入框里的临时草稿会盖住原消息，导致当前会话显示不一致。'.repeat(6),
        suggestion: '请按回执关联原请求并核对同文消息。',
      }));
      const body = '开发分支 fixture\n\n'+findings.map((f,i)=>[i+1, f.severity, f.file+':'+f.line, f.description, f.impact, f.suggestion].join('\n')).join('\n\n');
      const draft = { text: '请修复第 4 次评审的问题。', review: { id: 'fixture-review-4', title: '第 4 次评审 · 10 项问题',
        priorities: '3 个 P1 · 7 个 P2', findings, summary: '请核对晚到的回执。', background: '开发分支 fixture', body } };
      const prepare = id => page.evaluate((id,draft) => lingerOpenWorkflowRepairDraft(id,draft), id,draft);
      const waitForDraft = (id,text) => page.waitForFunction((id,text) => history.state?.view === id
        && document.querySelector('#input')?.value === text, {}, id,text);
      const checklist = '#composer-review .wf-repair-context';
      assert.equal(await prepare('s3'), 'opened');
      await waitForDraft('s3',draft.text);
      assert.equal(await page.$eval('#linger-workflows', element => element.hidden), true);
      await page.waitForSelector(checklist,{ visible: true });
      assert.equal(await page.$eval(checklist+' > details',element => element.open), false);
      await shot('repair-checklist-collapsed');
      await page.setViewport({ width: 320, height: 568, isMobile: true, hasTouch: true });
      await page.waitForFunction(()=>visualViewport.height<=568&&document.getElementById('app').clientHeight<=568);
      await tap(checklist+' > details > summary');
      await page.waitForSelector(checklist+' .wf-review-finding');
      assert.equal(await page.$$(checklist+' .wf-review-finding').then(rows=>rows.length),10);
      await tap(checklist+' .wf-review-finding:first-child > summary');
      await page.waitForSelector(checklist+' .wf-review-facts');
      assert.match(await page.$eval(checklist+' .wf-review-facts',element => element.textContent),/请按回执关联原请求/);
      assert.ok(await page.$eval('#send-btn',element=>element.getBoundingClientRect().bottom<=visualViewport.height));
      await shot('repair-checklist-expanded-320');
      await tap(checklist+' > details > summary');
      await page.$eval('#input',input=>{input.focus();input.setSelectionRange(input.value.length,input.value.length);});
      await page.keyboard.sendCharacter(' 先处理 P1。');
      const edited = draft.text+' 先处理 P1。';
      await waitForDraft('s3',edited);
      assert.equal(await prepare('s1'), 'existing_draft');
      assert.equal(await page.evaluate(() => history.state?.view), 's3');
      await page.evaluate(() => lingerOpenListSession('s1'));
      await waitForDraft('s1','Existing draft in A');
      assert.equal(await page.$eval('#composer-review',element=>element.hidden),true);
      assert.equal(replies, 0);
      await page.waitForFunction(async edited=>{
        const db=await LingerAccountStore.AccountStore.open();
        try {
          const {scope}=await db.get('meta','connection');
          const saved=await db.get('drafts',LingerAccountStore.recordKey(scope,'s3'));
          return saved?.text===edited&&saved.review?.findings.length===10;
        } finally { db.db.close(); }
      }, {polling:100}, edited);
      await page.reload({waitUntil:'domcontentloaded'});
      await page.waitForSelector('.session-item');
      await page.evaluate(() => lingerOpenListSession('s3'));
      await waitForDraft('s3',edited);
      await page.waitForSelector(checklist,{visible:true});
      assert.equal(await prepare('s3'),'opened','reopening the same review keeps the edited draft');
      rejectRepairReply=true;
      await page.waitForSelector('#send-btn:not([disabled])');
      await tap('#send-btn');
      await page.waitForSelector('.msg-delivery[data-state="failed"]');
      await waitForDraft('s3',edited);
      await page.waitForSelector(checklist,{visible:true});
      assert.equal(repairReplies.length,1);
      assert.equal(repairReplies[0].text,edited+'\n\n'+body);
      assert.equal(repairReplies[0].sessionId,'s3');
      await tap(checklist+' .wf-repair-context-remove');
      await page.waitForSelector(checklist,{hidden:true});
      await waitForDraft('s3',edited);
      await page.waitForSelector('#send-btn:not([disabled])');
      const acknowledged=page.waitForResponse(response=>new URL(response.url()).pathname==='/api/reply'
        && JSON.parse(response.request().postData() || '{}').text===edited);
      await Promise.all([acknowledged,tap('#send-btn')]);
      await waitForDraft('s3','');
      assert.deepEqual(repairReplies.map(({text})=>text),[edited+'\n\n'+body,edited]);
      await require('./workflow-chat-repair-smoke.cjs')(page, {
        sessionId:'s3',reviewSessionId:'s1',editor:'#input',send:'#send-btn',finding:findings[0],ordinaryCount:()=>repairReplies.length,
        publishRuns:rows=>fetch(origin+'/mock/workflow-runs',{method:'POST',body:JSON.stringify(rows)}),
      });
      assert.deepEqual(errors, []);
      console.log('Mobile repair chat passed: durable drafts, automatic review, clarification and inline results.');
      return;
    }
    if (notificationOnly) {
      await checkNotificationNavigation();
      return;
    }

    await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'no-preference' }]);
    for (const theme of ['light', 'dark']) {
      for (const [width, height] of [[320, 568], [390, 844], [430, 932], [844, 390], [320, 320]]) {
        await page.setViewport({ width, height, isMobile: true, hasTouch: true });
        await page.waitForFunction(height => document.getElementById('app').clientHeight <= height, {}, height);
        await page.evaluate(theme => document.documentElement.dataset.theme = theme, theme);
        await shot(width + 'x' + height + '-' + theme + '-list');
        await open();
        assert.ok(await page.$eval('#list-screen', element => element.inert));
        assert.deepEqual(await page.$$eval('.create-mode-option strong', items => items.map(item => item.textContent)), ['普通会话', '工作流']);
        assert.equal(await page.$('#create-team'), null, 'team-task creation is removed');
        assert.equal(await page.$eval('#compose-btn', element => element.getAttribute('aria-expanded')), 'true');
        assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
        const sheetBackground = theme === 'light' ? 'rgb(245, 245, 245)' : 'rgb(36, 36, 36)';
        assert.deepEqual(await page.$eval('.create-mode-panel', element => {
          const style = getComputedStyle(element);
          const backdrop = getComputedStyle(document.getElementById('create-mode-backdrop'));
          return { fill: style.backgroundColor, shadow: style.boxShadow, backdrop: backdrop.backgroundColor };
        }), { fill: sheetBackground, shadow: 'none', backdrop: 'rgba(0, 0, 0, 0)' });
        assert.ok(await page.$eval('.create-mode-panel', element => {
          const r = element.getBoundingClientRect(); return r.top >= 0 && r.bottom <= visualViewport.height + 1;
        }));
        // In short landscape windows the options scroll; the grabber stays reachable.
        await page.$eval('.create-mode-options', element => element.scrollTop = 0);
        await shot(width + 'x' + height + '-' + theme + '-chooser');
        assert.equal(await page.$eval('#create-mode-cancel', element => element.textContent), '');
        await tap('#create-mode-cancel');
        await waitClosed();
        assert.equal(await page.$eval('#list-screen', element => element.inert), false);
      }
    }

    await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
    // Native touch input: follow the finger, snap back, cancel, then dismiss.
    await open();
    let point = await beginDrag();
    await moveDrag(point, 0, 32);
    assert.ok(await dragOffset() > 20, 'Panel follows the finger');
    await shot('swipe-short-drag');
    await endDrag(); await waitSnapped();
    assert.ok(await page.evaluate(() => history.state?.lingerCreateMode));
    assert.equal(await page.$eval('#compose-sheet', element => element.hidden), true);
    await shot('swipe-snap-back');
    point = await beginDrag(); await moveDrag(point, 0, 110);
    await endDrag('touchCancel'); await waitSnapped();
    point = await beginDrag(); await moveDrag(point, 90, 15);
    assert.equal(await dragOffset(), 0, 'Horizontal gestures do not drag the sheet');
    await endDrag();
    point = await beginDrag(); await moveDrag(point, 0, -50);
    assert.equal(await dragOffset(), 0, 'Upward gestures do not dismiss the sheet');
    await endDrag();
    // Starting on a button also supports dismissal without launching its action.
    point = await beginDrag('#create-conversation'); await moveDrag(point, 0, 110);
    await shot('swipe-dismiss-drag');
    await endDrag(); await waitClosed();
    assert.equal(await page.$eval('#compose-sheet', element => element.hidden), true, 'Swipe does not create a conversation');
    assert.equal(await page.$eval('#list-screen', element => element.inert), false);
    assert.equal(await page.evaluate(() => document.activeElement.id), 'compose-btn');
    await shot('swipe-dismissed');
    await open();
    assert.equal(await dragOffset(), 0, 'Reopening clears gesture styles');
    // Keep native dragging above. Exercise the velocity boundary with a controlled
    // clock so CDP round trips cannot turn a short flick into a slow drag.
    const shortSwipe = gap => page.evaluate(gap => {
      const sheet = document.getElementById('create-mode-sheet');
      const target = sheet.querySelector('.create-mode-handle');
      let now = performance.now();
      const fire = (type, y) => {
        const touch = new Touch({ identifier: 1, target, clientX: 165, clientY: y });
        target.dispatchEvent(new TouchEvent(type, {
          bubbles: true, cancelable: true, changedTouches: [touch],
          touches: type === 'touchend' ? [] : [touch],
        }));
      };
      Object.defineProperty(performance, 'now', { configurable: true, value: () => now });
      try {
        fire('touchstart', 600);
        now += gap; fire('touchmove', 620);
        now += gap; fire('touchmove', 640);
        now += 5; fire('touchend', 640);
        return sheet.classList.contains('is-dismissing');
      } finally { delete performance.now; }
    }, gap);
    assert.equal(await shortSwipe(60), false);
    await waitSnapped();
    assert.equal(await shortSwipe(20), true);
    await waitClosed();

    // Compact screens keep native option scrolling; header swipes still close.
    await page.setViewport({ width: 390, height: 240, isMobile: true, hasTouch: true });
    await open();
    assert.ok(await page.$eval('.create-mode-options', element => element.scrollHeight > element.clientHeight));
    point = await beginDrag('.create-mode-options'); await moveDrag(point, 0, -45);
    await endDrag(); await pause(150);
    assert.ok(await page.$eval('.create-mode-options', element => element.scrollTop > 0), 'Options scroll natively');
    assert.equal(await dragOffset(), 0);
    point = await beginDrag('.create-mode-options'); await moveDrag(point, 0, 28);
    await endDrag();
    assert.equal(await dragOffset(), 0, 'A scrolled list does not become a dismiss gesture');
    point = await beginDrag(); await moveDrag(point, 0, 100);
    await endDrag(); await waitClosed();
    await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
    await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
    await open(); point = await beginDrag(); await moveDrag(point, 0, 110);
    await endDrag(); await waitClosed();
    await open();
    assert.equal(await page.evaluate(() => {
      document.getElementById('create-mode-backdrop').click();
      return document.getElementById('create-mode-sheet').hidden && !document.getElementById('list-screen').inert;
    }), true, 'Reduced motion closes synchronously');
    await waitClosed();
    await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'no-preference' }]);

    await open();
    await page.evaluate(() => history.back()); await waitClosed();
    await page.evaluate(() => history.forward());
    await page.waitForSelector('#create-mode-sheet:not([hidden])');
    await page.$eval('#create-mode-cancel', element => { element.click(); element.click(); });
    await waitClosed();
    assert.equal(await page.evaluate(() => location.origin), origin, 'Double close keeps the app open');

    await open();
    assert.deepEqual(await page.$eval('#create-conversation', element => ({
      focus: document.activeElement.id,
      fill: getComputedStyle(element).backgroundColor,
      outline: getComputedStyle(element).outlineStyle,
      labelDecoration: getComputedStyle(element.querySelector('strong')).textDecorationLine,
    })), { focus: 'create-mode-title', fill: 'rgba(0, 0, 0, 0)', outline: 'none', labelDecoration: 'none' },
    'Touch opens the dialog without highlighting a choice');
    const choiceFocusStyle = () => page.$eval('#create-conversation', element => ({
      outline: getComputedStyle(element).outlineStyle,
      labelDecoration: getComputedStyle(element.querySelector('strong')).textDecorationLine,
    }));
    await page.keyboard.press('Tab');
    assert.equal(await page.evaluate(() => document.activeElement.id), 'create-mode-cancel');
    await page.keyboard.press('Tab');
    assert.equal(await page.evaluate(() => document.activeElement.id), 'create-conversation');
    assert.deepEqual(await choiceFocusStyle(), { outline: 'none', labelDecoration: 'underline' },
      'Tab navigation underlines the focused choice');
    await page.keyboard.press('Escape'); await waitClosed();
    assert.equal(await page.evaluate(() => document.activeElement.id), 'compose-btn');

    await page.keyboard.press('Enter');
    await page.waitForSelector('#create-mode-sheet:not([hidden])');
    assert.equal(await page.evaluate(() => document.activeElement.id), 'create-conversation');
    assert.deepEqual(await choiceFocusStyle(), { outline: 'none', labelDecoration: 'underline' },
      'Keyboard activation underlines the focused choice');
    await page.keyboard.press('Escape');
    await page.keyboard.press('Enter');
    await waitClosed();
    assert.equal(await page.$eval('#compose-sheet', el => el.hidden), true, 'Enter during dismissal is inert');
    assert.equal(await page.evaluate(() => document.activeElement.id), 'compose-btn');

    await open();
    await page.mouse.move(195, 80);
    await page.mouse.down();
    await page.waitForSelector('#create-mode-backdrop:active');
    const backdropInsets = await page.$eval('#create-mode-backdrop', element => {
      const { left, top, right, bottom } = element.getBoundingClientRect();
      return [left, top, visualViewport.width - right, visualViewport.height - bottom];
    });
    await shot('backdrop-pressed');
    assert.ok(backdropInsets.every(inset => Math.abs(inset) < 1),
      'The pressed backdrop still covers the viewport: ' + backdropInsets.join(', '));
    await page.mouse.up();
    await waitClosed();
    await open();
    const outsideTap = await page.evaluate(() => {
      const backdrop = document.getElementById('create-mode-backdrop');
      const before = getComputedStyle(backdrop).webkitTapHighlightColor;
      backdrop.click();
      return {
        highlight: before,
        hitDuringExit: document.elementFromPoint(2, 2)?.id,
        listInert: document.getElementById('list-screen').inert,
      };
    });
    assert.deepEqual(outsideTap, {
      highlight: 'rgba(0, 0, 0, 0)', hitDuringExit: 'create-mode-backdrop', listInert: true,
    }, 'The full-screen backdrop never paints a tap highlight or passes taps during exit');
    await waitClosed();

    await open();
    await page.touchscreen.tap(2, 2);
    await page.touchscreen.tap(2, 2);
    await waitClosed();
    assert.equal(await page.$eval('#chat-screen', el => el.hidden), true);

    await open(); await tap('#create-conversation');
    await page.waitForSelector('#compose-sheet:not([hidden])');
    await waitClosed();
    assert.equal(await page.$eval('#list-screen', element => element.inert), true);
    await tap('#compose-close');
    assert.equal(await page.$eval('#list-screen', element => element.inert), false);
    await page.waitForFunction(() => !document.getElementById('compose-btn').disabled);
    await tap('.group-add');
    await page.waitForSelector('#compose-sheet:not([hidden])');
    assert.ok(await page.$eval('#create-mode-sheet', element => element.hidden), 'Project-scoped plus keeps its conversation context');
    await tap('#compose-close');
    await page.waitForFunction(() => !document.getElementById('compose-btn').disabled);

    await open(); await tap('#workflow-launch');
    await page.waitForSelector('#linger-workflows:not([hidden])');
    await page.waitForFunction(() => !lingerWorkflows.state.loading);
    assert.ok(await page.evaluate(() => history.state?.lingerWorkflow && !history.state?.lingerCreateMode));
    assert.ok(await page.$eval('#create-mode-sheet', element => element.hidden));
    await page.evaluate(() => history.back());
    await page.waitForFunction(() => !lingerWorkflows.state.open && !history.state?.lingerWorkflow);
    assert.ok(await page.$eval('#create-mode-sheet', element => element.hidden), 'Workflow back returns directly to the list');
    assert.equal(await page.$('#workflow-manage'), null, 'The list menu has no duplicate workflow entry');
    await open();
    await page.evaluate(() => {
      // A cached workflow module resolves in the next microtask, during exit.
      document.getElementById('workflow-launch').click();
      document.getElementById('create-mode-backdrop').click();
    });
    await waitClosed();
    assert.equal(await page.evaluate(() => !!(lingerWorkflows.state.open || history.state?.lingerWorkflow)), false,
      'Cancellation invalidates pending workflow navigation');
    await open(); await tap('#workflow-launch');
    await page.waitForSelector('#linger-workflows:not([hidden])');
    assert.equal(await page.$eval('#list-tools', element => element.open), false);
    const sidebarProjects = await page.$$eval('.group-head[data-group-key]', rows => rows.map(row => row.dataset.groupKey));
    assert.ok(sidebarProjects.includes('c:/projects/shop-api'));
    await page.click('.wf-phone-list .wf-new-template');
    await page.click('.wf-project-field > button');
    const groupPaths = await page.$$eval('.wf-project-field .wf-option small', rows => rows.map(row => row.textContent));
    assert.deepEqual(groupPaths.map(p => p.replaceAll('\\', '/').toLowerCase().replace(/\/+$/, '')), sidebarProjects);
    await page.click('.wf-project-field .wf-option:last-child');
    assert.equal(await page.evaluate(() => lingerWorkflows.state.definition.workspace), groupPaths.at(-1));
    await page.click('.wf-project-field > button');
    await page.click('.wf-project-field .wf-option:first-child');
    assert.equal(await page.evaluate(() => lingerWorkflows.state.definition.workspace), null);
    await page.click('[data-wf-close]');
    await page.waitForFunction(() => !lingerWorkflows.state.open && !history.state?.lingerWorkflow);

    await page.setViewport({ width: 320, height: 568, isMobile: true, hasTouch: true });
    await page.focus('#compose-btn');
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => document.activeElement.id === 'create-conversation');
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => document.activeElement.id === 'compose-text'
      && document.getElementById('compose-sheet').dataset.panelState === 'open');
    assert.equal(await page.$eval('#list-screen', element => element.inert), true);
    await page.keyboard.press('Escape');
    assert.equal(await page.evaluate(() => document.activeElement.id), 'compose-btn');
    assert.equal(await page.$eval('#list-screen', element => element.inert), false);
    await open(); await tap('#create-conversation'); await waitClosed();
    await page.waitForFunction(() => !document.getElementById('compose-model-trigger').disabled);
    await page.waitForSelector('#compose-sheet[data-panel-state="open"]');
    const formLayout = await page.evaluate(() => {
      const field = document.getElementById('compose-text').getBoundingClientRect();
      const footer = document.getElementById('compose-footer').getBoundingClientRect();
      return { top: field.top, bottom: field.bottom, footer: footer.top };
    });
    assert.ok(formLayout.top < 245 && formLayout.bottom <= formLayout.footer, 'The whole first-message field is in the 320 px viewport');
    const fast = '#compose-params [data-param-id="fast"]';
    const toggleBefore = await page.$eval(fast + ' input', element => ({ checked: element.checked, label: element.labels[0]?.innerText }));
    assert.equal(toggleBefore.label, 'Fast');
    await page.$eval(fast, element => element.scrollIntoView({ block: 'nearest' }));
    await tap(fast + ' .param-name');
    assert.equal(await page.$eval(fast + ' input', element => element.checked), !toggleBefore.checked);
    assert.equal(await page.$eval('#compose-mode-row .on', element => element.getAttribute('aria-pressed')), 'true');
    await page.type('#compose-text', '模型选择前的草稿');
    await page.$eval('#compose-model-trigger', element => element.scrollIntoView({ block: 'nearest' }));
    await tap('#compose-model-trigger');
    assert.equal(await page.$eval('#compose-sheet', element => element.inert), true);
    await page.keyboard.press('Escape');
    assert.equal(await page.evaluate(() => document.activeElement.id), 'compose-model-trigger');
    assert.equal(await page.$eval('#compose-sheet', element => element.inert), false);
    assert.equal(await page.$eval('#compose-text', element => element.value), '模型选择前的草稿');
    await page.$eval('#compose-text', element => {
      element.value = '';
      element.dispatchEvent(new Event('input', { bubbles: true }));
      document.getElementById('compose-fields').scrollTop = 0;
    });
    const commandsButton = '[data-compose-command="compose-text"]';
    const command = '#cmd-body [data-act="fill-first"]';
    const commandText = '检查这段代码\n列出边界情况';
    const mockJson = async (route, payload) => {
      const response = await fetch(origin + route, payload && {
        method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(payload),
      });
      assert.ok(response.ok);
      return response.json();
    };
    assert.equal((await mockJson('/mock/quick')).log.length, 0, 'Only opening the chooser reads commands');
    const showCommands = async () => {
      await page.$eval(commandsButton, button => button.scrollIntoView({ block: 'nearest' }));
      await tap(commandsButton);
      await page.waitForSelector('#cmd-sheet[data-panel-state="open"]');
    };
    await showCommands();
    await page.waitForSelector('#cmd-body .cmd-pending', { visible: true });
    await mockJson('/mock/quick', { pending: false, rev: 'bump', commands: [{ id: 'review', text: commandText }] });
    await page.waitForSelector(command, { visible: true });
    await shot('320-dark-compose-commands');
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => document.getElementById('cmd-sheet').hidden);
    assert.ok(await page.$eval(commandsButton, button => document.activeElement === button));
    await page.type('#compose-text', 'Draft first line\n');
    await showCommands();
    await tap(command);
    await page.waitForFunction(() => document.getElementById('cmd-sheet').hidden);
    assert.deepEqual(await page.$eval('#compose-text', input => [input.value, document.activeElement === input]),
      ['Draft first line\n' + commandText, true]);
    assert.deepEqual(await mockJson('/mock/composed'), [], 'Selecting a command does not create a chat');
    await tap('#compose-send');
    await page.waitForSelector('#chat-screen:not([hidden])');
    assert.equal((await mockJson('/mock/composed'))[0].text, 'Draft first line\n' + commandText);
    await tap('#back-btn');
    await page.waitForSelector('#list-screen:not([hidden])');
    await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
    console.log('PASS: mobile quick commands load on demand, return focus, preserve draft, and send on explicit creation.');

    if (creationOnly) {
      assert.deepEqual(errors, []);
      console.log('PASS: creation menus in 10 responsive/theme layouts; swipe follow/snap/cancel/direction/flick/dismiss, native option scroll, reduced motion, touch, focus trap, back/forward/double-close, conversation/project creation, workflow/history handoff and management entry.');
      return;
    }
    await checkNotificationNavigation();
    console.log('PASS: 10 responsive/theme layouts; touch, focus trap, back/forward/double-close, conversation/project creation, workflow/history handoff, management entry and notification navigation.');
  } finally {
    try {
      if (browser) await browser.close();
    } finally {
      if (mock.pid && mock.exitCode === null && mock.signalCode === null) {
        const exited = once(mock, 'exit');
        mock.kill();
        await exited;
      }
    }
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
