'use strict';
const assert = require('node:assert/strict');
const path = require('node:path');
const { before, after, test } = require('node:test');
const child = require('node:child_process');
const spawn = child.spawn;
child.spawn = (command, args, options) => spawn(command, args, { ...options, windowsHide: true });
require('node:module').syncBuiltinESMExports();
const puppeteer = require(process.env.LINGER_PUPPETEER_MODULE || 'puppeteer-core');
const source = process.env.LINGER_UI_FIXTURE_SOURCE ||
  path.join(__dirname, '../frontend/assets/linger-session-list.js');
let browser;
before(async () => {
  browser = await puppeteer.launch({
    executablePath: process.env.LINGER_TEST_CHROME || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
    headless: true,
  });
});
after(async () => browser?.close());
async function fixture(desktop, exercise) {
  const page = await browser.newPage();
  try {
    page.setDefaultTimeout(3000);
    if (!desktop) await page.setViewport({ width: 320, height: 560, isMobile: true, hasTouch: true });
    await page.setContent('<meta name="viewport" content="width=device-width,initial-scale=1"><button id="open-fixture">打开测试面板</button><main></main>');
    await page.addStyleTag({ path: path.join(__dirname, '../frontend/assets/linger-session-list.css') });
    await page.evaluate(isDesktop => {
      window.fixture = { reads: 0, revision: 1, operations: [] };
      const route = async (cmd, body) => {
        const state = window.fixture;
        if (cmd === 'workflow_conversation' || body.action === 'conversation') {
          state.reads++;
          const snapshot = { runId: body.runId, revision: state.revision, messages: [
            { id: 'fixture-message', role: 'assistant', body: '消息版本 ' + (state.transcriptText ?? state.revision) },
          ] };
          if (state.holdConversation) {
            state.holdConversation = false;
            state.originalSignal = state.conversationSignal;
            return new Promise((resolve, reject) => {
              if (state.failHeldConversation) state.finishConversation = () => reject(Error('workflow_conversation_unavailable'));
              else state.finishConversation = () => resolve(snapshot);
            });
          }
          return snapshot;
        }
        if (body.action === 'status') {
          state.recordReads = (state.recordReads || 0) + 1;
          if (state.stallInitialRecord && state.recordReads === 1) {
            state.firstRecordSignal = state.recordSignal;
            return new Promise(resolve => { state.finishInitialRecord = () => resolve({goals:[]}); });
          }
          const record = { sessionId: 'original', goal: {
            requirement: '完整的自动执行任务-' + 'LongRequirement'.repeat(25), phase: state.historyPhase || 'completed',
          }};
          return { goals: state.duplicateHistory ? [record, {...record, goal:{...record.goal, requirement:'同一会话的另一条记录'}}] : [record] };
        }
        if (cmd === 'session_link_states' || cmd === '/api/sessions/links') {
          state.linkReads = (state.linkReads || 0) + 1;
          if (state.failLinkRead) throw Error('fixture link unavailable');
          const snapshot = { original: state.restored ? { status: 'active', id: 'restored' } : { status: 'trash', id: 'original' } };
          if (state.holdLinkRead) {
            state.holdLinkRead = false;
            state.originalLinkSignal = state.linkSignal;
            return new Promise(resolve => { state.finishLinkRead = () => resolve(snapshot); });
          }
          return snapshot;
        }
        if (cmd === 'restore_deleted_session_exact' || cmd === '/api/sessions/restore') {
          state.restoreCalls = (state.restoreCalls || 0) + 1;
          if (state.rejectRestore) return isDesktop ? false : { restored: false };
          return new Promise((resolve, reject) => {
            state.finishRestore = outcome => {
              if (outcome === 'lost') {
                state.restored = true;
                reject(Error('fixture lost the restore receipt'));
              } else {
                if (outcome === 'late') state.restored = true;
                resolve(isDesktop ? true : { restored: true });
              }
            };
          });
        }
        if (body.action === 'schedules') {
          state.recordReads = (state.recordReads || 0) + 1;
          if (state.stallInitialRecord && state.recordReads === 1) {
            state.firstRecordSignal = state.recordSignal;
            return new Promise(resolve => { state.finishInitialRecord = () => resolve({schedules:[]}); });
          }
          return { schedules: [{ id: 'fixture-schedule', enabled: true, title: state.longSchedule ? 'sync-external-activity-'.repeat(18).replaceAll('-', '') : '测试规则', revision: 3, ...(state.schedule || {}) }] };
        }
        if (body.action === 'control_schedule') {
          state.operations.push(body);
          if (state.stallStop && state.operations.length === 1) {
            state.originalStopSignal = state.stopSignal;
            return new Promise(resolve => {
              state.finishStalledStop = () => resolve({ schedules: [{ id:body.scheduleId, enabled:true, revision:3 }] });
            });
          }
          if (state.stallStop) return { schedules: [{ id:body.scheduleId, enabled:false, revision:4 }] };
          if (state.holdStop) return new Promise(resolve => {
            state.finishStop = () => resolve({ schedules: [{ id: body.scheduleId, enabled: false, revision: 4 }] });
          });
          if (state.changeSchedule && state.operations.length === 1) {
            state.schedule = {title:'另一端更新后的规则', revision:4, eventEnabled:true};
            throw Error('autonomy_schedule_revision_conflict');
          }
          if (state.changeSchedule) return { schedules: [{ id:body.scheduleId, enabled:false, revision:5 }] };
          if (state.operations.length === 1) throw Error('fixture lost the stop receipt');
          if (state.operations.length === 2) return { schedules: [{ id: body.scheduleId, enabled: true, revision: 3 }] };
          return { schedules: [{ id: body.scheduleId, enabled: false, revision: 4 }] };
        }
        throw Error('unexpected fixture route');
      };
      if (isDesktop) window.__TAURI_INTERNALS__ = { invoke: (cmd, body) => route(cmd, body.request || body) };
      else window.lingerMobileApi = (url, body, options) => {
        if (body.action === 'conversation') window.fixture.conversationSignal = options?.signal;
        if (url === '/api/sessions/links') window.fixture.linkSignal = options?.signal;
        if (body.action === 'control_schedule') window.fixture.stopSignal = options?.signal;
        if (body.action === 'status' || body.action === 'schedules') window.fixture.recordSignal = options?.signal;
        if (url === '/api/sessions/restore') window.fixture.restoreSignal = options?.signal;
        return route(url, body);
      };
    }, desktop);
    await page.addScriptTag({ path: source });
    await exercise(page);
  } finally {
    await page.close();
  }
}
for (const desktop of [true, false]) {
  const surface = desktop ? 'desktop' : 'phone';
  test(surface + ': an older conversation never replaces the current thread or spins forever', async () => {
    await fixture(desktop, async page => {
      await page.evaluate(() => {
        const view = window.lingerSessionList.createWorkflowConversation(document.querySelector('main'), {
          openDetails() {},
        });
        void view.update({ id: 'fixture-run', title: '测试工作流', status: 'running', revision: 2 });
      });
      await page.waitForFunction(() => document.querySelector('.sl-conversation-feedback').textContent.includes('尚未同步'));
      assert.equal(await page.evaluate(() => window.fixture.reads), 2);
      assert.equal(await page.$$eval('.sl-conversation-message', rows => rows.length), 0);
      await page.evaluate(() => { window.fixture.revision = 2; });
      await page.focus('.sl-conversation-feedback button');
      await page.keyboard.press('Enter');
      await page.waitForFunction(() => document.querySelector('.sl-conversation-message .bubble')?.textContent === '消息版本 2');
      assert.equal(await page.evaluate(() => window.fixture.reads), 3);
      assert.equal(await page.evaluate(() => document.activeElement.className), 'sl-conversation-thread',
        'hiding the focused retry transfers keyboard focus into the restored thread');
    });
  });
  test(surface + ': a hung conversation read unlocks retry and ignores its late result', async () => {
    await fixture(desktop, async page => {
      if (!desktop) {
        await page.setViewport({ width:320, height:410, isMobile:true, hasTouch:true });
        await page.evaluate(() => {
          document.querySelector('main').style.cssText = 'position:fixed;inset:0;--safe-b:34px';
        });
      }
      await page.evaluate(async () => {
        const realTimeout = window.setTimeout.bind(window);
        window.setTimeout = (fn, delay, ...args) => realTimeout(fn, delay === 15000 ? 100 : delay, ...args);
        const view = window.lingerSessionList.createWorkflowConversation(document.querySelector('main'), { openDetails() {} });
        await view.update({ id:'fixture-run', title:'测试工作流', status:'running', revision:1 });
        window.fixture.holdConversation = true;
        window.fixture.revision = 2;
        void view.update({ id:'fixture-run', title:'测试工作流', status:'running', revision:2 });
      });
      const feedback = '.sl-conversation-feedback';
      await page.waitForFunction(() => document.querySelector('.sl-conversation-feedback').textContent.includes('超时'));
      assert.equal(await page.$eval('.sl-conversation-message .bubble', n => n.textContent), '消息版本 1');
      if (!desktop) {
        assert.equal(await page.evaluate(() => window.fixture.originalSignal?.aborted), true);
        const tapTarget = await page.$eval(feedback + ' button', n => ({
          width:n.offsetWidth, height:n.offsetHeight, bottom:getComputedStyle(n.parentElement).paddingBottom,
          visible:n.getBoundingClientRect().bottom <= innerHeight - 34 && n.parentElement.scrollWidth <= n.parentElement.clientWidth,
        }));
        assert.ok(tapTarget.width >= 44 && tapTarget.height >= 44);
        assert.equal(tapTarget.bottom, '34px');
        assert.equal(tapTarget.visible, true);
      }
      if (process.env.LINGER_ENTRY_SCREENSHOT_PREFIX) {
        await page.screenshot({ path: process.env.LINGER_ENTRY_SCREENSHOT_PREFIX + '-timeout-' + surface + '.png' });
      }
      await page.evaluate(() => { window.fixture.revision = 3; });
      await page.focus(feedback + ' button');
      await page.keyboard.press('Enter');
      await page.waitForFunction(() => document.querySelector('.sl-conversation-message .bubble')?.textContent === '消息版本 3');
      await page.evaluate(async () => { window.fixture.finishConversation(); await Promise.resolve(); });
      assert.equal(await page.$eval('.sl-conversation-message .bubble', n => n.textContent), '消息版本 3');
      assert.equal(await page.evaluate(() => document.activeElement.className), 'sl-conversation-thread');
    });
  });
  test(surface + ': superseded live replies and failures never repaint or erase the current transcript', async () => {
    await fixture(desktop, async page => {
      if (!desktop) await page.setViewport({width:320,height:410,isMobile:true,hasTouch:true});
      await page.evaluate(async () => {
        const run = {id:'fixture-run',title:'正在同步的工作流',status:'running',revision:1};
        const view = window.lingerSessionList.createWorkflowConversation(document.querySelector('main'), {openDetails() {}});
        window.bumpConversation = (liveReplyVersion, text, hold = false, fail = false) => {
          Object.assign(window.fixture,{transcriptText:text,holdConversation:hold,failHeldConversation:fail});
          return view.update({...run,liveReplyVersion});
        };
        await window.bumpConversation('initial','已确认');
        document.querySelector('.sl-conversation-thread').focus();
        const snapshot = document.querySelector('.sl-conversation-messages');
        const states = window.fixture.painted = [];
        new MutationObserver(() => states.push(snapshot.textContent)).observe(snapshot,{childList:true,subtree:true});
        void window.bumpConversation('old-1','过时内容',true);
      });
      await page.waitForFunction(() => Boolean(window.fixture.finishConversation));
      await page.evaluate(() => {
        void window.bumpConversation('new-1','第一个新回复');
        window.fixture.finishConversation();
        window.fixture.finishConversation = null;
      });
      await page.waitForFunction(() => document.querySelector('.bubble')?.textContent.includes('第一个新回复'));
      assert.equal(await page.evaluate(() => window.fixture.painted.some(text => text.includes('过时内容'))), false);
      await page.evaluate(() => { void window.bumpConversation('old-2','过时错误',true,true); });
      await page.waitForFunction(() => Boolean(window.fixture.finishConversation));
      await page.evaluate(() => {
        void window.bumpConversation('new-2','第二个新回复');
        window.fixture.finishConversation();
      });
      await page.waitForFunction(() => document.querySelector('.bubble')?.textContent.includes('第二个新回复'));
      assert.equal(await page.evaluate(() => window.fixture.painted.includes('')), false);
      assert.equal(await page.evaluate(() => document.activeElement.className), 'sl-conversation-thread');
      assert.equal(await page.$eval('.sl-conversation-feedback', n => n.hidden), true);
    });
  });
  test(surface + ': older run metadata cannot rewind the visible workflow stage or crowd its details action', async () => {
    await fixture(desktop, async page => {
      if (!desktop) await page.setViewport({width:320,height:410,isMobile:true,hasTouch:true});
      const title = '最新任务名称' + '很长的任务标题'.repeat(35);
      await page.evaluate(async label => {
        const view = window.lingerSessionList.createWorkflowConversation(document.querySelector('main'), {
          openDetails(id) { window.fixture.detailsRun = id; },
        });
        window.fixture.revision = 2;
        await view.update({id:'fixture-run',title:label,status:'succeeded',revision:2});
        await view.update({id:'fixture-run',title:'旧任务名称',status:'running',revision:1});
      }, title);
      assert.match(await page.$eval('.sl-conversation-stage', n => n.textContent), /已完成/);
      assert.equal(await page.$eval('.sl-conversation-title', n => n.textContent), title);
      assert.equal(await page.evaluate(() => window.fixture.reads), 1);
      if (!desktop) assert.equal(await page.$eval('.sl-conversation-details', n =>
        n.offsetHeight >= 44 && n.getBoundingClientRect().right <= innerWidth &&
        n.parentElement.scrollWidth <= n.parentElement.clientWidth), true);
      await page.focus('.sl-conversation-details');
      await page.keyboard.press('Enter');
      assert.equal(await page.evaluate(() => window.fixture.detailsRun), 'fixture-run');
    });
  });
  test(surface + ': scheduled rule pending feedback, long title and keyboard focus stay usable', async () => {
    await fixture(desktop, async page => {
      await page.evaluate(() => {
        window.fixture.longSchedule = true;
        window.fixture.holdStop = true;
        document.querySelector('#open-fixture').focus();
        void window.lingerSessionList.openSchedule({ executionId: 'fixture-schedule' });
      });
      const button = '.sl-record-body button';
      await page.waitForSelector(button);
      assert.equal(await page.$eval('.sl-record-body', n => n.scrollWidth <= n.clientWidth + 1), true,
        'a long unbroken rule title must not make the body scroll horizontally');
      await page.focus(button);
      await page.keyboard.press('Enter');
      await page.waitForFunction(() => typeof window.fixture.finishStop === 'function');
      assert.equal(await page.$eval(button, n => n.getAttribute('aria-disabled')), 'true');
      assert.equal(await page.$eval(button, n => n === document.activeElement), true);
      assert.match(await page.$eval('.sl-record-status', n => n.textContent), /正在停用/);
      const focus = await page.$eval(button, n => {
        const style = getComputedStyle(n);
        return { visible: n.matches(':focus-visible'), paintOutside: parseFloat(style.outlineWidth) + parseFloat(style.outlineOffset) };
      });
      assert.equal(focus.visible, true, 'keyboard focus stays on the working control');
      assert.ok(focus.paintOutside <= 0, 'the scroll container must not crop the focus ring');
      if (process.env.LINGER_ENTRY_SCREENSHOT_PREFIX) {
        await page.screenshot({ path: process.env.LINGER_ENTRY_SCREENSHOT_PREFIX + '-' + surface + '.png' });
      }
      await page.keyboard.press('Enter');
      assert.equal(await page.evaluate(() => window.fixture.operations.length), 1);
      await page.evaluate(() => window.fixture.finishStop());
      await page.waitForFunction(() => document.querySelector('.sl-record-body').textContent.includes('规则已停用'));
      assert.equal(await page.evaluate(() => document.activeElement.textContent), '关闭');
      await page.keyboard.press('Escape');
      await page.waitForFunction(() => !document.querySelector('.sl-record-dialog'));
      assert.equal(await page.evaluate(() => document.activeElement.id), 'open-fixture');
    });
  });
  for (const kind of ['schedule','history']) {
    test(surface + ': initial ' + kind + ' read can retry in the same panel and ignores an obsolete response', async () => {
      await fixture(desktop, async page => {
        if (!desktop) await page.setViewport({width:320,height:410,isMobile:true,hasTouch:true});
        await page.evaluate(kind => {
          const nativeTimeout = window.setTimeout.bind(window);
          window.setTimeout = (fn, delay, ...args) => nativeTimeout(fn, delay === 15000 ? 120 : delay, ...args);
          window.fixture.stallInitialRecord = true;
          if (kind==='schedule') void window.lingerSessionList.openSchedule({executionId:'fixture-schedule'});
          else void window.lingerSessionList.openAutomationRecords();
          window.fixture.originalDialog = document.querySelector('#sl-record-dialog');
        }, kind);
        const button = '.sl-record-body button';
        await page.waitForSelector(button,{visible:true});
        assert.equal(await page.$eval(button, n => n.textContent), '重试读取');
        assert.match(await page.$eval('.sl-record-body p', n => n.textContent), /暂时无法读取/);
        if (!desktop) {
          assert.equal(await page.evaluate(() => window.fixture.firstRecordSignal?.aborted), true);
          assert.ok(await page.$eval(button,n => n.offsetHeight >= 44 && n.offsetWidth >= 44 &&
            n.getBoundingClientRect().bottom <= innerHeight));
        }
        if (process.env.LINGER_ENTRY_SCREENSHOT_PREFIX) {
          await page.screenshot({path:process.env.LINGER_ENTRY_SCREENSHOT_PREFIX+'-initial-'+kind+'-'+surface+'.png'});
        }
        await page.focus(button);
        await page.keyboard.press('Enter');
        const target = kind==='schedule' ? '.sl-record-body button' : '.sl-record summary';
        await page.waitForFunction((kind, target) => {
          const node = document.querySelector(target);
          return node && (kind==='history' || node.textContent === '停用这条规则');
        }, {}, kind, target);
        await page.evaluate(async () => { window.fixture.finishInitialRecord(); await Promise.resolve(); });
        assert.equal(await page.evaluate(() => document.querySelector('#sl-record-dialog') === window.fixture.originalDialog), true);
        assert.equal(await page.$eval(target,n=>n===document.activeElement), true);
        assert.equal(await page.evaluate(() => window.fixture.recordReads), 2);
        assert.equal(await page.evaluate(() => window.fixture.operations.length + (window.fixture.restoreCalls || 0)), 0);
      });
    });
  }
  test(surface + ': a stalled history link read allows a read-only retry and ignores the delayed receipt', async () => {
    await fixture(desktop, async page => {
      if (!desktop) await page.setViewport({ width:320, height:410, isMobile:true, hasTouch:true });
      await page.evaluate(() => {
        const nativeTimeout = window.setTimeout.bind(window);
        window.setTimeout = (fn, delay, ...args) => nativeTimeout(fn, delay === 15000 ? 120 : delay, ...args);
        window.fixture.holdLinkRead = true;
        return window.lingerSessionList.openAutomationRecords();
      });
      await page.click('.sl-record summary');
      const action = '.sl-link-control button';
      await page.waitForFunction(() => {
        const button = document.querySelector('.sl-link-control button');
        return button && !button.hidden && button.textContent === '重新核对会话';
      });
      assert.match(await page.$eval('.sl-link-control .sl-record-status', n => n.textContent), /暂时无法核对/);
      if (!desktop) {
        assert.ok(await page.$eval(action, n => n.offsetHeight) >= 44);
        assert.equal(await page.evaluate(() => window.fixture.originalLinkSignal?.aborted), true);
      }
      await page.evaluate(() => { window.fixture.restored = true; });
      await page.focus(action);
      await page.keyboard.press('Enter');
      await page.waitForFunction(() => document.querySelector('.sl-link-control button')?.textContent === '打开会话');
      await page.evaluate(async () => { window.fixture.finishLinkRead(); await Promise.resolve(); });
      assert.equal(await page.$eval(action, n => n.textContent), '打开会话');
      assert.equal(await page.$eval(action, n => n === document.activeElement), true);
      assert.equal(await page.evaluate(() => window.fixture.restoreCalls || 0), 0);
    });
  });
  test(surface + ': refused record dialog opens no hidden duplicate and requests no data', async () => {
    await fixture(desktop, async page => {
      await page.evaluate(async () => {
        await window.lingerSessionList.openAutomationRecords({ show: () => {} });
        await window.lingerSessionList.openSchedule({ executionId:'fixture-schedule' }, () => {});
      });
      assert.equal(await page.$$eval('#sl-record-dialog', dialogs => dialogs.length), 0);
      assert.equal(await page.evaluate(() => window.fixture.recordReads || 0), 0);
    });
  });
  test(surface + ': history distinguishes checking, queued and unknown runs from an active run', async () => {
    await fixture(desktop, async page => {
      for (const [phase, label] of [
        ['verifying', '检查结果中'], ['repair', '正在修复'], ['ready', '等待执行'],
        ['running', '执行中'], ['future_phase', '状态未知'],
      ]) {
        await page.evaluate(async phase => {
          window.fixture.historyPhase = phase;
          await window.lingerSessionList.openAutomationRecords();
        }, phase);
        assert.equal(await page.$eval('.sl-record summary small', n => n.textContent), label);
        assert.equal(await page.$eval('.sl-record summary', n => n.scrollWidth <= n.clientWidth + 1), true);
        await page.click('.sl-record-dialog header button');
        await page.waitForFunction(() => !document.querySelector('#sl-record-dialog'));
      }
    });
  });
  test(surface + ': history expands long requirements and recovers a lost restore reply without losing focus', async () => {
    await fixture(desktop, async page => {
      await page.evaluate(() => window.lingerSessionList.openAutomationRecords({
        go: (dialog, id) => { window.fixture.opened = id; dialog.close(); },
      }));
      await page.waitForSelector('.sl-record summary');
      assert.notEqual(await page.$eval('.sl-record summary', n => getComputedStyle(n, '::before').content), 'none',
        'the collapsed row must show a disclosure affordance');
      if (!desktop) assert.ok(await page.$eval('.sl-record summary', n => n.getBoundingClientRect().height) >= 44);
      await page.click('.sl-record summary');
      const requirement = await page.$eval('.sl-record-requirement', n => ({
        text: n.textContent, fits: n.scrollWidth <= n.clientWidth + 1,
      }));
      assert.equal(requirement.text, '完整的自动执行任务-' + 'LongRequirement'.repeat(25));
      assert.equal(requirement.fits, true, 'the complete requirement must wrap when expanded');
      const restore = '.sl-link-control button';
      await page.waitForSelector(restore);
      await page.focus(restore);
      await page.keyboard.press('Enter');
      await page.waitForFunction(() => Boolean(window.fixture.finishRestore));
      assert.equal(await page.$eval(restore, n => n === document.activeElement), true);
      assert.match(await page.$eval('.sl-link-control [role="status"]', n => n.textContent), /正在恢复/);
      if (process.env.LINGER_ENTRY_SCREENSHOT_PREFIX) {
        await page.screenshot({ path: process.env.LINGER_ENTRY_SCREENSHOT_PREFIX + '-history-' + surface + '.png' });
      }
      await page.keyboard.press('Enter');
      assert.equal(await page.evaluate(() => window.fixture.restoreCalls), 1);
      await page.evaluate(() => window.fixture.finishRestore('lost'));
      await page.waitForFunction(() => document.querySelector('.sl-link-control button')?.textContent === '打开会话');
      assert.equal(await page.$eval(restore, n => n === document.activeElement), true);
      await page.keyboard.press('Enter');
      assert.equal(await page.evaluate(() => window.fixture.opened), 'restored');
    });
  });
  test(surface + ': unchanged history polls leave the live region and focused link alone', async () => {
    await fixture(desktop, async page => {
      if (!desktop) await page.setViewport({width:320, height:410, isMobile:true, hasTouch:true});
      await page.evaluate(() => {
        const interval = window.setInterval.bind(window);
        window.setInterval = (fn, delay, ...args) => interval(fn, delay === 2200 ? 100 : delay, ...args);
        return window.lingerSessionList.openAutomationRecords();
      });
      await page.click('.sl-record summary');
      const link = '.sl-link-control button';
      await page.waitForSelector(link);
      await page.focus(link);
      await page.evaluate(() => {
        window.fixture.readsAtObservation = window.fixture.linkReads;
        window.fixture.linkChanges = 0;
        new MutationObserver(entries => { window.fixture.linkChanges += entries.length; })
          .observe(document.querySelector('.sl-link-control'), {childList:true, subtree:true, attributes:true});
      });
      await page.waitForFunction(() => window.fixture.linkReads >= window.fixture.readsAtObservation + 2);
      assert.equal(await page.evaluate(() => window.fixture.linkChanges), 0,
        'unchanged progress must not reannounce or replace the focused controls');
      await page.evaluate(() => { window.fixture.restored = true; });
      await page.waitForFunction(sel => document.querySelector(sel)?.textContent === '打开会话', {}, link);
      assert.equal(await page.$eval(link, n => n === document.activeElement), true);
      assert.ok(await page.evaluate(() => window.fixture.linkChanges > 0));
    });
  });
  test(surface + ': hung history restore becomes read-only across records for the same session', async () => {
    await fixture(desktop, async page => {
      if (!desktop) await page.setViewport({width:320, height:410, isMobile:true, hasTouch:true});
      await page.evaluate(() => {
        const realTimeout = window.setTimeout.bind(window);
        window.setTimeout = (fn, delay, ...args) => realTimeout(fn, delay === 15000 ? 180 : delay, ...args);
        window.fixture.duplicateHistory = true;
        return window.lingerSessionList.openAutomationRecords();
      });
      await page.evaluate(() => document.querySelectorAll('.sl-record').forEach(n => { n.open = true; }));
      const first = '.sl-record:first-child .sl-link-control button';
      const second = '.sl-record:nth-child(2) .sl-link-control button';
      await page.waitForSelector(first);
      await page.focus(first);
      await page.keyboard.press('Enter');
      await page.waitForFunction(sel => {
        const n = document.querySelector(sel);
        return n?.textContent === '重新核对会话' && n.getAttribute('aria-disabled') !== 'true';
      }, {}, first);
      assert.match(await page.$eval('.sl-link-control [role="status"]', n => n.textContent), /尚未确认/);
      assert.equal(await page.$eval(first, n => n === document.activeElement), true);
      if (!desktop) {
        assert.equal(await page.evaluate(() => window.fixture.restoreSignal?.aborted), true);
        assert.ok(await page.$eval(first, n => n.offsetHeight >= 44 && n.offsetWidth >= 44));
      }
      assert.equal(await page.$eval(second, n => n.textContent), '重新核对会话');
      assert.match(await page.$eval('.sl-record:nth-child(2) .sl-link-control > span', n => n.textContent), /待核对/);
      await page.focus(second);
      await page.keyboard.press('Enter');
      await page.waitForFunction(sel => document.querySelector(sel).getAttribute('aria-disabled') !== 'true' &&
        document.querySelector(sel).textContent === '重新核对会话', {}, second);
      assert.equal(await page.evaluate(() => window.fixture.restoreCalls), 1, 'second record must not send another restore');
      await page.evaluate(() => window.fixture.finishRestore('late'));
      await page.keyboard.press('Enter');
      await page.waitForFunction(sel => document.querySelector(sel).textContent === '打开会话', {}, second);
      assert.equal(await page.$eval(second, n => n === document.activeElement), true);
      assert.equal(await page.evaluate(() => window.fixture.restoreCalls), 1);
    });
  });
  test(surface + ': history shows a definitive restore failure once and refreshes after a confirmed write', async () => {
    await fixture(desktop, async page => {
      await page.evaluate(() => {
        window.fixture.rejectRestore = true;
        return window.lingerSessionList.openAutomationRecords();
      });
      await page.click('.sl-record summary');
      const restore = '.sl-link-control button';
      for (let count = 1; count <= 2; count++) {
        await page.click(restore);
        await page.waitForFunction(n => window.fixture.restoreCalls === n &&
          document.querySelector('.sl-link-control [role="status"]')?.textContent.includes('未能恢复'), {}, count);
        assert.equal(await page.$$eval('.sl-link-control [role="status"]', statuses => statuses.length), 1);
      }
      await page.evaluate(() => { window.fixture.rejectRestore = false; });
      await page.click(restore);
      await page.waitForFunction(() => Boolean(window.fixture.finishRestore));
      await page.evaluate(() => { window.fixture.failLinkRead = true; window.fixture.finishRestore('success'); });
      await page.waitForFunction(() => document.querySelector('.sl-link-control button')?.textContent === '重新核对会话');
      await page.evaluate(() => { window.fixture.restored = true; window.fixture.failLinkRead = false; });
      await page.click(restore);
      await page.waitForFunction(() => document.querySelector('.sl-link-control button')?.textContent === '打开会话');
      assert.equal(await page.evaluate(() => window.fixture.restoreCalls), 3, 'checking a confirmed write does not send another restore');
    });
  });
  test(surface + ': schedule revision conflict requires another explicit click against the updated rule', async () => {
    await fixture(desktop, async page => {
      await page.evaluate(() => {
        window.fixture.changeSchedule = true;
        return window.lingerSessionList.openSchedule({ executionId: 'fixture-schedule' });
      });
      const button = '.sl-record-body button';
      await page.click(button);
      await page.waitForFunction(() => document.querySelector('.sl-record-body > p')?.textContent === '另一端更新后的规则');
      assert.match(await page.$eval('.sl-record-status', n => n.textContent), /已更新/);
      assert.match(await page.$eval('.sl-record-schedule-timing', n => n.textContent), /监听事件触发/);
      assert.equal(await page.evaluate(() => window.fixture.operations.length), 1, 'checking another revision is read-only');
      await page.click(button);
      await page.waitForFunction(() => document.querySelector('.sl-record-body').textContent.includes('规则已停用'));
      const [previous, latest] = await page.evaluate(() => window.fixture.operations);
      assert.equal(previous.expectedRevision, 3);
      assert.equal(latest.expectedRevision, 4);
      assert.notEqual(previous.operationId, latest.operationId);
    });
  });
  test(surface + ': a hung schedule stop unlocks the same operation for retry', async () => {
    await fixture(desktop, async page => {
      if (!desktop) await page.setViewport({ width:320, height:410, isMobile:true, hasTouch:true });
      await page.evaluate(() => {
        const realTimeout = window.setTimeout.bind(window);
        window.setTimeout = (fn, delay, ...args) => realTimeout(fn, delay === 15000 ? 150 : delay, ...args);
        window.fixture.stallStop = true;
        return window.lingerSessionList.openSchedule({ executionId:'fixture-schedule' });
      });
      const button = '.sl-record-body button';
      await page.focus(button);
      await page.keyboard.press('Enter');
      await page.waitForFunction(() => document.querySelector('.sl-record-body button')?.textContent === '重试核对停用');
      assert.match(await page.$eval('.sl-record-status', n => n.textContent), /尚未确认/);
      assert.equal(await page.$eval(button, n => n === document.activeElement), true);
      if (!desktop) {
        assert.equal(await page.evaluate(() => window.fixture.originalStopSignal?.aborted), true);
        assert.ok(await page.$eval(button, n => n.offsetHeight >= 44 && n.getBoundingClientRect().bottom <= innerHeight));
      }
      await page.keyboard.press('Enter');
      await page.waitForFunction(() => document.querySelector('.sl-record-body').textContent.includes('规则已停用'));
      const operations = await page.evaluate(async () => {
        window.fixture.finishStalledStop();
        await Promise.resolve();
        return window.fixture.operations;
      });
      assert.equal(operations.length, 2);
      assert.deepEqual(operations[0], operations[1]);
      assert.match(await page.$eval('.sl-record-body', n => n.textContent), /规则已停用/);
    });
  });
  test(surface + ': schedule disable recovers lost replies without a new operation or false success', async () => {
    await fixture(desktop, async page => {
      await page.evaluate(() => window.lingerSessionList.openSchedule({ executionId: 'fixture-schedule' }));
      const button = '.sl-record-body button';
      for (let deliveries = 1; deliveries <= 2; deliveries++) {
        await page.click(button);
        await page.waitForFunction(n => window.fixture.operations.length === n &&
          document.querySelector('.sl-record-status')?.textContent.includes('尚未确认'), {}, deliveries);
      }
      await page.click(button);
      await page.waitForFunction(() => document.querySelector('.sl-record-body').textContent.includes('规则已停用'));
      const requests = await page.evaluate(() => window.fixture.operations);
      assert.equal(requests.length, 3);
      assert.ok(requests[0].operationId);
      assert.deepEqual(requests, [requests[0], requests[0], requests[0]]);
    });
  });
}

test('phone: automation transition status stays on one full line at 320px and 390px', async () => {
  const page = await browser.newPage();
  try {
    for (const width of [320, 390]) {
      await page.setViewport({ width, height: 568, isMobile: true, hasTouch: true });
      await page.setContent(`<meta name="viewport" content="width=device-width,initial-scale=1">
        <dialog class="chat-automation" open><header class="chat-automation-heading">
          <div class="chat-automation-heading-text"><h2>自动执行</h2><div class="chat-automation-context">
            <p class="chat-automation-conversation">需要截断显示的很长很长的会话名称</p>
            <p class="chat-automation-state" role="status">正在切换：等待原执行停止</p>
          </div></div><button class="chat-auto-close">×</button>
        </header></dialog>`);
      await page.addStyleTag({ path: path.join(__dirname, '../frontend/assets/linger-automation.css') });
      const layout = await page.$eval('.chat-automation-state', badge => {
        const range = document.createRange();
        range.selectNodeContents(badge);
        const lines = range.getClientRects();
        const row = badge.parentElement;
        const bounds = row.getBoundingClientRect();
        return {
          text: range.toString(),
          lines: lines.length,
          fits: [...lines].every(rect => rect.left >= bounds.left - 1 && rect.right <= bounds.right + 1),
          rowOverflow: row.scrollWidth > row.clientWidth,
        };
      });
      assert.deepEqual(layout, {
        text: '正在切换：等待原执行停止', lines: 1, fits: true, rowOverflow: false,
      }, `status layout at ${width}px`);
    }
  } finally {
    await page.close();
  }
});
