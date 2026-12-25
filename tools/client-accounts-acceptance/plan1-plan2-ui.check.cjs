'use strict';

const assert = require('node:assert/strict');
const test = require('node:test');
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const vm = require('node:vm');
const { existsSync } = require('node:fs');
const childProcess = require('node:child_process');

const spawn = childProcess.spawn;
childProcess.spawn = (command, args, options) => spawn(command, args, { ...options, windowsHide: true });
require('node:module').syncBuiltinESMExports();

const assets = path.join(__dirname, '../../frontend/assets');

function loadPuppeteer() {
  const localModule = path.join(__dirname, '../node_modules/puppeteer-core');
  return require(process.env.LINGER_PUPPETEER_MODULE ||
    (existsSync(localModule) ? localModule : '/tmp/linger-mobile-probe/node_modules/puppeteer-core'));
}

async function launchBrowser() {
  const puppeteer = loadPuppeteer();
  return puppeteer.launch({
    executablePath: process.env.LINGER_TEST_CHROME || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
    headless: true,
    protocolTimeout: 10000,
    timeout: 10000,
  });
}

test('Plan 1 linger-chatgpt-resume renders recovery states, controls, and safe auto-follow', async () => {
  const browser = await launchBrowser();
  const server = http.createServer((req, res) => {
    if (req.url === '/linger-chatgpt-resume.js') {
      res.writeHead(200, { 'content-type': 'text/javascript; charset=utf-8' });
      res.end(fs.readFileSync(path.join(assets, 'linger-chatgpt-resume.js'), 'utf8'));
      return;
    }
    res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
    res.end('<!doctype html><html><body><div id="host"></div><script src="/linger-chatgpt-resume.js"></script></body></html>');
  });
  await new Promise(r => server.listen(0, '127.0.0.1', r));
  const { port } = server.address();
  try {
    const page = await browser.newPage();
    await page.goto(`http://127.0.0.1:${port}/`);
    const result = await page.evaluate(async () => {
      const host = document.getElementById('host');
      const actions = [];
      const navigated = [];
      let currentSession = {
        id: 'session-a',
        chatgptTransport: 'silent',
        chatgptTaskRecovery: {
          taskId: 'task-1',
          pauseId: 'pause-1',
          phase: 'waiting',
          reason: 'all_exhausted',
          message: '额度全部用完，已按最早可恢复时间排程复查。',
          nextCheckAt: Date.now() + 90000,
          activeSessionId: 'session-a',
          sourceAccountLabel: 'A@test',
          attempts: 0,
        },
      };
      const ctrl = window.lingerChatgptResume.create({
        getContext: () => ({ session: currentSession }),
        request: async () => ({ ok: true }),
        recoveryRequest: async payload => { actions.push(payload); return { ok: true }; },
        onNavigateSession: id => navigated.push(id),
      });
      ctrl.update(host);
      const waitingTitle = host.querySelector('strong').textContent;
      host.querySelector('[data-recovery-action="checkNow"]').click();
      await Promise.resolve();

      // Dispatched ("已提交，正在确认") must NOT auto-navigate yet.
      currentSession = {
        ...currentSession,
        chatgptTaskRecovery: {
          ...currentSession.chatgptTaskRecovery,
          phase: 'dispatched',
          targetSessionId: 'session-b',
          targetAccountLabel: 'B@test',
          message: '已提交，正在确认目标账号开始执行…',
        },
      };
      ctrl.update(host);
      const dispatchedTitle = host.querySelector('strong').textContent;
      const navAfterDispatch = navigated.length;

      // Running ("A 额度已用完，B 已开始续跑") auto-follows once when still viewing A.
      currentSession = {
        ...currentSession,
        chatgptTaskRecovery: {
          ...currentSession.chatgptTaskRecovery,
          phase: 'running',
          activeSessionId: 'session-b',
          targetSessionId: 'session-b',
          targetAccountLabel: 'B@test',
          message: 'A@test 额度已用完，B@test 已开始续跑',
          attempts: 1,
        },
      };
      ctrl.update(host);
      await new Promise(r => setTimeout(r, 20));
      const runningTitle = host.querySelector('strong').textContent;
      host.querySelector('[data-recovery-action="stop"]').click();
      await Promise.resolve();

      // Unknown delivery shows verify button only (no resend).
      currentSession = {
        ...currentSession,
        chatgptTaskRecovery: {
          ...currentSession.chatgptTaskRecovery,
          phase: 'unknown',
          message: '待核对',
        },
      };
      ctrl.update(host);
      const unknownActions = Array.from(host.querySelectorAll('[data-recovery-action]')).map(b => b.dataset.recoveryAction);
      ctrl.dispose();
      return { waitingTitle, dispatchedTitle, navAfterDispatch, runningTitle, navigated, actions, unknownActions };
    });

    assert.match(result.waitingTitle, /额度全部用完/);
    assert.equal(result.dispatchedTitle, '已提交，正在确认');
    assert.equal(result.navAfterDispatch, 0);
    assert.match(result.runningTitle, /B@test 已开始续跑/);
    assert.deepEqual(result.navigated, ['session-b']);
    assert.equal(result.actions[0].action, 'checkNow');
    assert.equal(result.actions[1].action, 'stop');
    assert.deepEqual(result.unknownActions, ['verify', 'jump']);
  } finally {
    await browser.close();
    server.close();
  }
});

test('Plan 2 switch flow and Plan 1 taskResumePolicy UI work across desktop and phone', async () => {
  const browser = await launchBrowser();
  const requests = [];
  const state = {
    clientId: 'chatgpt',
    accounts: [
      { id: 'A', label: 'user-a@example.invalid' },
      { id: 'B', label: 'user-b@example.invalid' },
      { id: 'C', label: 'user-c@example.invalid' },
    ],
    activeId: 'A',
    silentDefaultId: 'A',
    desktopAccount: { id: 'A', label: 'user-a@example.invalid' },
    revision: 1,
    automatic: false,
    assistedAlignment: true,
    switchSupported: true,
    switchOperation: {
      operationId: 'switch-op-old',
      targetProfileId: 'A',
      targetLabel: 'user-a@example.invalid',
      phase: 'completed',
      channel: 'native',
      message: '已切换至「user-a@example.invalid」。',
    },
    note: '',
    taskResumePolicy: {
      enabled: false,
      allowedAccountIds: [],
      allowedWorkspaces: [],
      policyRevision: 0,
    },
  };
  let nextPhase = 'partial';
  let holdSwitchAccount = false;
  let switchAccountArrived = null;
  let releaseSwitchAccount = null;

  const server = http.createServer(async (req, res) => {
    if (req.url === '/linger-client-accounts.js') {
      res.writeHead(200, { 'content-type': 'text/javascript; charset=utf-8' });
      res.end(fs.readFileSync(path.join(assets, 'linger-client-accounts.js'), 'utf8'));
      return;
    }
    if (req.url === '/linger-client-accounts.css') {
      res.writeHead(200, { 'content-type': 'text/css; charset=utf-8' });
      res.end(fs.readFileSync(path.join(assets, 'linger-client-accounts.css'), 'utf8'));
      return;
    }
    if (req.url === '/api/accounts' && req.method === 'POST') {
      let raw = '';
      for await (const chunk of req) raw += chunk;
      const cmd = JSON.parse(raw);
      requests.push(cmd);
      const reply = (body, code = 200) => {
        res.writeHead(code, { 'content-type': 'application/json' });
        res.end(JSON.stringify(body));
      };
      if (cmd.action === 'list') return reply(state);
      if (cmd.action === 'loginStatus') return reply({ state: 'idle' });
      if (cmd.action === 'switchPreview') {
        const op = {
          operationId: 'switch-op-' + state.revision,
          targetProfileId: cmd.id,
          targetLabel: 'user-b@example.invalid',
          sourceProfileId: 'A',
          expectedRevision: state.revision,
          phase: 'preview',
          channel: 'native',
          busy: { blocked: false, activeWindows: 0, activeTasks: 0, pendingApprovals: 0, unresolvedSends: 0 },
          warnings: ['目标账号当前额度已耗尽，后续自动路由可能选用其他账号。'],
          message: '将直接切换默认 Codex 凭证并重启 ChatGPT 桌面端，完成后独立回读核验。',
        };
        return reply({
          ok: true,
          operationId: op.operationId,
          revision: state.revision,
          capabilities: { channel: 'native', autoSwitchSupported: true, requiresRestart: true },
          operation: op,
        });
      }
      if (cmd.action === 'switchAccount') {
        if (holdSwitchAccount) {
          holdSwitchAccount = false;
          switchAccountArrived?.();
          await new Promise(resolve => { releaseSwitchAccount = resolve; });
          releaseSwitchAccount = null;
        }
        if (nextPhase === 'partial') {
          state.desktopAccount = { id: 'B', label: 'user-b@example.invalid' };
          state.silentDefaultId = 'C';
          state.activeId = 'C';
          state.revision++;
          return reply({
            ok: true,
            operation: {
              operationId: cmd.operationId,
              targetProfileId: 'B',
              targetLabel: 'user-b@example.invalid',
              sourceProfileId: 'A',
              phase: 'partial',
              desktopActualId: 'B',
              silentActualId: 'C',
              silentActualLabel: 'user-c@example.invalid',
              message: '桌面已切至 B，静默默认仍为 C。',
            },
            accountsState: state,
          });
        }
        state.desktopAccount = { id: cmd.id, label: 'user-b@example.invalid' };
        state.silentDefaultId = cmd.id;
        state.activeId = cmd.id;
        state.revision++;
        return reply({
          ok: true,
          operation: {
            operationId: cmd.operationId,
            targetProfileId: cmd.id,
            targetLabel: 'user-b@example.invalid',
            phase: 'completed',
            message: '已切换至 B。',
          },
          accountsState: state,
        });
      }
      if (cmd.action === 'taskResumePolicy') {
        state.taskResumePolicy = {
          enabled: cmd.enabled,
          allowedAccountIds: cmd.allowedAccountIds,
          allowedWorkspaces: cmd.allowedWorkspaces,
          policyRevision: state.taskResumePolicy.policyRevision + 1,
        };
        state.revision++;
        state.note = '已保存续跑策略';
        return reply(state);
      }
      return reply(state);
    }
    res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
    res.end(`<!doctype html><html><head><link rel="stylesheet" href="/linger-client-accounts.css"></head>
      <body><div id="root" class="linger-client-accounts-page"></div>
      <script src="/linger-client-accounts.js"></script>
      <script>
        window.lingerClientAccounts.mountManagement(
          document.getElementById('root'),
          cmd => fetch('/api/accounts', { method: 'POST', body: JSON.stringify(cmd) }).then(r => r.json()),
          true
        );
      </script></body></html>`);
  });
  await new Promise(r => server.listen(0, '127.0.0.1', r));
  const { port } = server.address();
  try {
    const page = await browser.newPage();
    await page.goto(`http://127.0.0.1:${port}/`);
    await page.waitForSelector('[data-switch-account-id="B"]');

    // Telemetry summary cards and top switch status card are removed (even when a completed switchOperation exists).
    assert.equal(await page.$('.linger-account-telemetry-strip'), null);
    assert.equal(await page.$('.linger-account-switch-panel'), null);

    // B row has primary "切换账号" and secondary "仅设为静默默认".
    const bSwitchLabel = await page.$eval('[data-switch-account-id="B"]', n => n.textContent.trim());
    const bSilentLabel = await page.$eval('[data-account-id="B"]', n => n.textContent.trim());
    assert.equal(bSwitchLabel, '切换账号');
    assert.equal(bSilentLabel, '仅设为静默默认');

    // Click "切换账号" -> switches directly without confirmation, showing in-row switching animation while in flight.
    holdSwitchAccount = true;
    const arrived = new Promise(resolve => { switchAccountArrived = resolve; });
    await page.click('[data-switch-account-id="B"]');
    await arrived;
    await page.waitForSelector('li[data-row-id="B"][data-switching="true"]');
    const switchingState = await page.evaluate(() => ({
      buttonText: document.querySelector('[data-switch-account-id="B"]')?.textContent?.trim(),
      buttonSwitching: document.querySelector('[data-switch-account-id="B"]')?.dataset.switching,
      hasSpinner: Boolean(document.querySelector('[data-switch-account-id="B"] .linger-account-spinner')),
      hasBeam: Boolean(document.querySelector('li[data-row-id="B"] .linger-account-switch-beam')),
      liveText: document.querySelector('li[data-row-id="B"] .linger-account-switch-live-text')?.textContent?.trim(),
      listActive: document.querySelector('.linger-account-list')?.dataset.switchingActive,
      hasTopPanel: Boolean(document.querySelector('.linger-account-switch-panel')),
    }));
    assert.equal(switchingState.buttonText, '切换中…');
    assert.equal(switchingState.buttonSwitching, 'true');
    assert.equal(switchingState.hasSpinner, true);
    assert.equal(switchingState.hasBeam, true);
    assert.equal(switchingState.liveText, '正在切换凭证并重启桌面端…');
    assert.equal(switchingState.listActive, 'true');
    assert.equal(switchingState.hasTopPanel, false);

    // Release switchAccount -> lands in partial (desktop B, silent C) with compact inline row recovery (no top panel).
    releaseSwitchAccount();
    await page.waitForSelector('li[data-row-id="B"] .linger-account-switch-inline[data-switch-phase="partial"]');
    const switchReq = requests.find(r => r.action === 'switchAccount');
    assert.ok(switchReq);
    assert.equal(switchReq.allowRestart, true);
    assert.ok(await page.$('[data-switch-action="completeSilentDefault"]'));
    assert.ok(await page.$('[data-switch-action="switchBack"]'));
    assert.equal(await page.$('.linger-account-switch-panel'), null);

    // Wait for row FLIP glide to settle, then complete silent default -> finishes cleanly without any lingering switch panel.
    nextPhase = 'completed';
    await page.evaluate(() => Promise.all(
      Array.from(document.querySelectorAll('.linger-account-list > li')).flatMap(el => el.getAnimations().map(a => a.finished.catch(() => {})))
    ));
    await page.click('[data-switch-action="completeSilentDefault"]');
    await page.waitForFunction(() =>
      document.querySelector('li[data-row-id="B"]')?.dataset.current === 'true' &&
      !document.querySelector('.linger-account-switch-inline')
    );
    assert.equal(await page.$('.linger-account-switch-panel'), null);

    // Now test Plan 1 taskResumePolicy section!
    await page.click('[data-task-resume-toggle]');
    await page.click('[data-task-resume-account="A"]');
    await page.click('[data-task-resume-account="B"]');
    await page.type('[data-task-resume-workspaces]', '/tmp/demo-project');
    await page.click('[data-task-resume-save]');
    await page.waitForFunction(() => document.querySelector('.linger-account-feedback')?.textContent?.includes('已保存续跑策略'));

    const policyReq = requests.find(r => r.action === 'taskResumePolicy');
    assert.ok(policyReq);
    assert.equal(policyReq.enabled, true);
    assert.deepEqual(policyReq.allowedAccountIds, ['A', 'B']);
    assert.deepEqual(policyReq.allowedWorkspaces, ['/tmp/demo-project']);
  } finally {
    await browser.close();
    server.close();
  }
});

test('Manual quota banner shows bound account email and handoffToCurrent button when default account differs', async () => {
  const browser = await launchBrowser();
  const server = http.createServer((req, res) => {
    if (req.url === '/linger-chatgpt-resume.js') {
      res.writeHead(200, { 'content-type': 'text/javascript; charset=utf-8' });
      res.end(fs.readFileSync(path.join(assets, 'linger-chatgpt-resume.js'), 'utf8'));
      return;
    }
    res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
    res.end('<!doctype html><html><body><div id="host"></div><script src="/linger-chatgpt-resume.js"></script></body></html>');
  });
  await new Promise(r => server.listen(0, '127.0.0.1', r));
  const { port } = server.address();
  try {
    const page = await browser.newPage();
    await page.goto(`http://127.0.0.1:${port}/`);
    const result = await page.evaluate(async () => {
      const host = document.getElementById('host');
      const recoveryCalls = [];
      const navigated = [];
      const baseSession = {
        id: 'session-old',
        chatgptTransport: 'silent',
        chatgptThreadId: 'thread-old',
        chatgptClientAccountBinding: { id: 'profile-old' },
        chatgptBoundAccountLabel: 'old@example.invalid',
        chatgptActiveAccount: { id: 'profile-old', label: 'old@example.invalid' },
        chatgptPausedTurn: {
          id: 'pause-q1',
          reason: 'usageLimitExceeded',
          phase: 'paused',
          threadId: 'thread-old',
          turnId: 'turn-1',
          userMessageId: 'u1',
          warningId: 'w1',
        },
        messages: [
          { id: 'u1', role: 'user', body: '继续' },
          { id: 'w1', role: 'assistant', body: '⚠️ 本轮已结束（当前会话绑定账号：old@example.invalid）：usage limit。未自动重发。' },
        ],
      };
      let currentSession = baseSession;
      const ctrl = window.lingerChatgptResume.create({
        getContext: () => ({ session: currentSession }),
        request: async () => ({ ok: true }),
        recoveryRequest: async payload => {
          recoveryCalls.push(payload);
          return { ok: true, targetSessionId: 'session-new-b', recovery: { phase: 'dispatched' } };
        },
        onNavigateSession: id => navigated.push(id),
      });

      // Same active account as bound account: shows bound pill, no handoffToCurrent button.
      ctrl.update(host);
      const sameAccountPills = Array.from(host.querySelectorAll('.linger-task-resume__pill')).map(el => el.textContent);
      const sameAccountHasHandoff = Boolean(host.querySelector('[data-recovery-action="handoffToCurrent"]'));
      const sameAccountNote = host.querySelector('.linger-task-resume__note').textContent;

      // Active account switched to another account: shows both pills and handoffToCurrent button.
      currentSession = {
        ...baseSession,
        chatgptActiveAccount: { id: 'profile-new', label: 'new@example.invalid' },
      };
      ctrl.update(host);
      const diffPills = Array.from(host.querySelectorAll('.linger-task-resume__pill')).map(el => el.textContent);
      const handoffBtn = host.querySelector('[data-recovery-action="handoffToCurrent"]');
      const diffBtnText = handoffBtn?.textContent;
      const diffNote = host.querySelector('.linger-task-resume__note').textContent;
      handoffBtn.click();
      await new Promise(r => setTimeout(r, 10));

      ctrl.dispose();
      return { sameAccountPills, sameAccountHasHandoff, sameAccountNote, diffPills, diffBtnText, diffNote, recoveryCalls, navigated };
    });

    assert.deepEqual(result.sameAccountPills, ['绑定：old@example.invalid']);
    assert.equal(result.sameAccountHasHandoff, false);
    assert.ok(result.sameAccountNote.includes('old@example.invalid'));
    assert.deepEqual(result.diffPills, ['绑定：old@example.invalid', '当前可用：new@example.invalid']);
    assert.equal(result.diffBtnText, '用当前账号新建续跑');
    assert.ok(result.diffNote.includes('old@example.invalid'));
    assert.ok(result.diffNote.includes('new@example.invalid'));
    assert.deepEqual(result.recoveryCalls, [{ action: 'handoffToCurrent', sessionId: 'session-old', pauseId: 'pause-q1' }]);
    assert.deepEqual(result.navigated, ['session-new-b']);
  } finally {
    await browser.close();
    server.close();
  }
});
