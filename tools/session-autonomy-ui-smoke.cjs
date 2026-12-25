// Exercise the shared production assets with three independent browser contexts.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const http = require('node:http');
const os = require('node:os');
const path = require('node:path');
const { clickControl } = require('./automation-disclosure.cjs');
const puppeteer = require(process.env.LINGER_PUPPETEER_PATH || path.join(os.tmpdir(), 'linger-mobile-probe/node_modules/puppeteer-core'));
const assets = path.join(__dirname, '../frontend/assets');
const output = path.join(__dirname, '../.linger-recon/session-autonomy-progress-ui');
fs.mkdirSync(output, { recursive: true });
const operations = new Map();
const requests = [];
const goals = new Map();
const scheduleRows = new Map();
const scheduleReceipts = new Map();
let loseScheduleReceipt = false;
let staleScheduleSnapshot;

const goalScopes = new Map();
const preflightModeByAccount = new Map();
let loseEnrollment = false;
let dropEnrollment = false;
let rejectEnrollment;
let switchOnRegistration;
let unavailableRegistrationSession;
let unavailableControlSnapshot;
let commitBeforeUnavailableControl;
let unavailableReconcileSnapshot;
let account = 'browser-fixture';
let holdNextStatus;
let heldPreflight;
let holdNextControl;
let holdNextEnrollment;
const requirementLimit = 20_000;
const terminal = g => ['completed', 'cancelled'].includes(g.phase);
const cursor = session => session?.startsWith('cursor-');
const scoped = session => ({ available: true, accountScope: cursor(session) ? 'cursor-local' : account,
  accountStatus: account ? 'identified' : 'signed_out', executionClient: cursor(session) ? 'cursor' : 'chatgpt',
  goals: [...goals.values()].filter(goal => (goalScopes.get(goal.sessionId) === account || cursor(goal.sessionId)) && (!session || session === goal.sessionId)), schedules: (staleScheduleSnapshot?.session === session ? staleScheduleSnapshot.rows : scheduleRows.get(session) || []).filter(row => row.enabled !== false) });
function view(session, requirement) {
  return { sessionId: session, revision: 1, goal: { id: 'goal-' + session, mode: 'unattended',
    account_id: cursor(session) ? 'cursor-local' : 'fixture-workspace',
    phase: 'waiting_quota', requirement, requirement_revision: 1, control_revision: 1,
    rounds_used: 0, max_rounds: 100, max_active_ms: 86400000 }, runtime: {} };
}
function mock(r) {
  if (r.action === 'status') return scoped(r.sessionId);
  if (r.action === 'preflight') return cursor(r.sessionId) ? { sessionId:r.sessionId, mode:'manual_acceptance_required', writerProof:'cursor_ide_agent' } :
    { sessionId: r.sessionId, mode: preflightModeByAccount.get(account) || 'automatic_checks_available' };
  if (r.action === 'registration') {
    if (switchOnRegistration) { account = switchOnRegistration; switchOnRegistration = null; }
    const status = scoped(r.sessionId), receipt = operations.get(r.operationId);
    return { ...status, registrationGoalId: receipt?.scope === status.accountScope ? receipt.id : null };
  }
  if (r.action === 'enroll') {
    assert.equal(r.accountScope, scoped(r.sessionId).accountScope);
    assert.ok(Buffer.byteLength(r.requirement) <= requirementLimit);
    let old = goals.get(r.sessionId);
    if (old && !terminal(old.goal) && old.goal.requirement !== r.requirement) throw Error('autonomy_session_has_goal');
    if (!old || terminal(old.goal)) {
      old = view(r.sessionId, r.requirement);
      if (r.previousGoalId) old.goal.id += '-next';
      goals.set(r.sessionId, old);
      goalScopes.set(r.sessionId, r.accountScope);
    }
    operations.set(r.operationId, { id:old.goal.id, scope:r.accountScope });
    return { ...scoped(r.sessionId), registrationGoalId: old.goal.id };
  }
  if (r.action === 'control_schedule') {
    if (scheduleReceipts.has(r.operationId)) {
      staleScheduleSnapshot = null;
      return scheduleReceipts.get(r.operationId);
    }
    const entry = [...scheduleRows.entries()].find(([, rows]) => rows.some(row => row.id === r.scheduleId));
    const [session, rows] = entry;
    const schedule = rows.find(row => row.id === r.scheduleId);
    if (schedule.revision !== r.expectedRevision) throw Error('autonomy_schedule_revision_conflict');
    if (loseScheduleReceipt) staleScheduleSnapshot = { session, rows: rows.map(row => ({ ...row })) };
    schedule.enabled = false; schedule.revision++;
    const receipt = { schedules: rows.map(row => ({ ...row })) };
    scheduleReceipts.set(r.operationId, receipt);
    return receipt;
  }
  const v = [...goals.values()].find(item => item.goal.id === r.goalId);
  if (!v || v.goal.control_revision !== r.expectedRevision) throw Error('autonomy_revision_conflict');
  if (r.action === 'reconcile') {
    assert.equal(r.deliveryId, v.unresolvedDeliveries[0].deliveryId);
    v.unresolvedDeliveries = [];
    v.goal.phase = 'paused'; v.goal.control_revision++; v.revision++;
    return scoped(v.sessionId);
  }
  assert.equal(r.action, 'control');
  const g = v.goal;
  g.control_revision++; v.revision++;
  switch (r.control.action) {
    case 'pause': g.mode = 'off'; g.phase = 'paused'; break;
    case 'resume': g.mode = 'unattended'; g.phase = v.runtime.manualPreparation && v.runtime.manualPreparationRevision !== g.requirement_revision ? 'needs_input' : 'running'; break;
    case 'raise_budget':
      g.max_rounds = r.control.max_rounds; g.max_active_ms = r.control.max_active_ms;
      g.mode = 'off'; g.phase = 'paused'; break;
    case 'amend': g.requirement = r.control.requirement; g.requirement_revision++; break;
    case 'stop': g.mode = 'off'; g.phase = 'cancelled'; break;
    case 'confirm_preparation': g.phase = 'running'; v.runtime.manualPreparationRevision = g.requirement_revision; break;
    case 'return_for_repair': g.phase = 'repair'; v.runtime.repairReason = r.control.reason; v.result = null; break;
    case 'accept': g.phase = 'completed'; g.mode = 'off'; break;
    default: throw Error(r.control.action);
  }
  return { ...scoped(v.sessionId), schedules: [...scheduleRows.values()].flat().filter(row => row.enabled !== false) };
}
const decodeRequest = chunks => JSON.parse(Buffer.concat(chunks).toString('utf8'));
const server = http.createServer(async (req, res) => {
  const url = new URL(req.url, 'http://localhost');
  if (url.pathname === '/rpc') {
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    const r = decodeRequest(chunks);
    requests.push(r);
    try {
      if (r.action === 'enroll' && holdNextEnrollment) {
        await new Promise(resolve => { const held = holdNextEnrollment; holdNextEnrollment = null; held(resolve); });
      }
      if (r.action === 'enroll' && dropEnrollment) {
        dropEnrollment = false;
        res.writeHead(504);
        return res.end('request lost before registration');
      }
      if (r.action === 'enroll' && rejectEnrollment) {
        const error = rejectEnrollment;
        rejectEnrollment = null;
        res.writeHead(409, { 'content-type':'application/json' });
        return res.end(JSON.stringify({ code:'autonomy_registration_rejected', error }));
      }
      if (r.action === 'registration' && r.sessionId === unavailableRegistrationSession) {
        unavailableRegistrationSession = null;
        res.setHeader('content-type', 'application/json');
        return res.end(JSON.stringify({ available: false, error: 'fixture_unavailable', goals: [] }));
      }
      if (r.action === 'control' && holdNextControl) {
        await new Promise(resolve => { const held = holdNextControl; holdNextControl = null; held(resolve); });
      }
      if (r.action === 'reconcile' && unavailableReconcileSnapshot) {
        unavailableReconcileSnapshot = false;
        res.setHeader('content-type', 'application/json');
        return res.end(JSON.stringify({ available: false, error: 'fixture_unavailable', goals: [] }));
      }
      if (r.action === 'control' && unavailableControlSnapshot === r.control.action) {
        unavailableControlSnapshot = null;
        if (commitBeforeUnavailableControl) {
          commitBeforeUnavailableControl = false;
          mock(r);
        }
        res.setHeader('content-type', 'application/json');
        return res.end(JSON.stringify({ available: false, error: 'fixture_unavailable', goals: [] }));
      }
      let result = JSON.stringify(mock(r));
      if (r.action === 'preflight' && r.sessionId === heldPreflight?.session) {
        await new Promise(resolve => { const held = heldPreflight; heldPreflight = null; held.resolve(resolve); });
      }
      if (r.action === 'control_schedule' && loseScheduleReceipt) {
        loseScheduleReceipt = false;
        res.writeHead(504);
        return res.end('schedule response lost');
      }
      if (r.action === 'status' && holdNextStatus && req.headers['x-fixture-client'] === 'phone') {
        await new Promise(resolve => { const held = holdNextStatus; holdNextStatus = null; held(resolve); });
      }
      if (r.action === 'enroll' && loseEnrollment) {
        loseEnrollment = false;
        res.writeHead(504);
        return res.end('registration response lost');
      }
      res.setHeader('content-type', 'application/json'); return res.end(result);
    } catch (e) { res.writeHead(409); return res.end(e.message); }
  }
  if (url.pathname.startsWith('/assets/')) {
    const file = path.basename(url.pathname);
    res.setHeader('content-type', file.endsWith('.css') ? 'text/css' : 'text/javascript');
    return res.end(fs.readFileSync(path.join(assets, file)));
  }
  const desktop = url.searchParams.get('mode') === 'desktop';
  res.setHeader('content-type', 'text/html');
  res.end(`<!doctype html><html data-theme="light"><meta charset="utf-8"><meta name="viewport" content="width=device-width">
  <link rel="stylesheet" href="/assets/linger-session-autonomy.css"><link rel="stylesheet" href="/assets/linger-automation.css">
  <style>
    :root{--bg:#fafbfe;--surface:#fff;--surface-2:#e9edf6;--text:#222a35;--muted:#4e5968;--accent:#3b59a1;--accent-soft:#e4eafa;--border:#c6cfdf;--danger:#9d2536;--safe-b:12px}
    html[data-theme=dark]{--bg:#171a20;--surface:#202430;--surface-2:#2a3040;--text:#eef2fa;--muted:#c4cce0;--accent:#96acef;--accent-soft:#303c59;--border:#566087;--warn:#f4c770;--danger:#f4a0aa}
    body{margin:0;background:var(--bg);font:14px system-ui;color:var(--text)}
    header{display:flex;align-items:center;justify-content:space-between;padding:6px 16px}h1{font-size:16px}
    #messages{height:320px;overflow:auto;padding:0 16px}.chat-actions-menu[hidden],[hidden]{display:none!important}
  </style>
  <main id="chat-screen"><header class="topbar ${desktop ? 'linger-ui-main__header' : ''}"><h1>修复手机端搜索</h1></header>
  <div id="messages"><p>原有聊天内容</p><div style="height:330px"></div><p data-msg-id="delivery" data-linger-message-id="delivery">新的交付消息</p></div></main>
  <script>
    window.ctx = {sessionId:'search', workspace:'C:/fixture',title:'修复手机端搜索'};
    window.rpc = async r => {
      const res = await fetch('/rpc',{method:'POST',body:JSON.stringify(r),headers:{'X-Fixture-Client':new URL(location.href).searchParams.get('mode')}});
      if (!res.ok) {
        const text = await res.text();
        let body;
        try { body = JSON.parse(text); } catch {}
        throw Object.assign(Error(body?.error || text), body);
      }
      const result = await res.json();
      if (r.action === 'preflight') (window.fixturePreflightResponses ||= []).push([r.sessionId, result.mode]);
      if (r.action === 'control') (window.fixtureControlResponses ||= []).push([r.goalId, r.control.action, result.available]);
      return result;
    };
    ${desktop ? "window.__TAURI_INTERNALS__ = {invoke: (name, args) => name === 'dev_team_conversation_context' ? Promise.resolve(ctx) : rpc(args.request)};" :
      "window.lingerSessionAutonomyPhoneBinding = {scope:'phone-fixture', context:()=>ctx, request:rpc, loadHistory:id=>window.fixtureLoadHistory?.(id)};"}
  </script>
  <script src="/assets/linger-session-autonomy.js"></script><script src="/assets/linger-automation.js"></script>
  <script>
    const context = {desktop:${desktop},root:document.body,chatRoot:document.querySelector('#chat-screen'),
      getAutomationContext:()=>ctx, life:new AbortController(),localStorage,scope:'fixture'};
    window.lingerInitChatActions(context);
    window.showGoal = () => context.chatAutomation.open('session');
    window.selectSession = id => { ctx = {...ctx, sessionId:id};context.chatAutomation.refreshState(); };
  </script>`);
});

const check = (page, selector, text) => page.waitForFunction(
  (sel, want) => document.querySelector(sel)?.textContent.includes(want), {}, selector, text);
const setField = (page, selector, text) => page.$eval(selector, (el, value) => {
  el.value = value; el.dispatchEvent(new Event('input', { bubbles:true }));
}, text);
async function openForm(page) {
  await page.evaluate(() => window.showGoal());
  await page.waitForFunction(() => {
    const button = document.querySelector('#chat-automation[open] .chat-automation-primary');
    return button && !button.disabled && button.getClientRects().length > 0;
  });
}
async function requestCount(action) { return requests.filter(req => req.action === action).length; }
async function control(page, action) {
  const selector = '.lsa-progress [data-control="' + action + '"]';
  await page.waitForFunction(sel => {
    const button = document.querySelector(sel);
    return button && !button.disabled && button.closest('.lsa-detail').getAnimations().length === 0;
  }, {}, selector);
  await page.click(selector);
}
async function contrast(page) {
  return page.evaluate(() => {
    const canvas = document.createElement('canvas'), paint = canvas.getContext('2d');
    canvas.width = canvas.height = 1;
    const luminance = color => {
      paint.clearRect(0, 0, 1, 1);
      paint.fillStyle = color; paint.fillRect(0, 0, 1, 1);
      const rgb = Array.from(paint.getImageData(0, 0, 1, 1).data).slice(0, 3).map(value => {
        const v = value / 255;
        return v < .04045 ? v / 12.92 : ((v + .055) / 1.055) ** 2.4;
      });
      return .2126 * rgb[0] + .7152 * rgb[1] + .0722 * rgb[2];
    };
    const bg = luminance(getComputedStyle(document.querySelector('.lsa-progress')).backgroundColor);
    return Math.min(...['.lsa-state', '.lsa-brief'].map(selector => {
      const fg = luminance(getComputedStyle(document.querySelector(selector)).color);
      return (Math.max(fg, bg) + .05) / (Math.min(fg, bg) + .05);
    }));
  });
}

(async () => {
  let browser;
  try {
    const multibyteBody = Buffer.from(JSON.stringify({ requirement: '目'.repeat(6666) + 'ab' }));
    const split = multibyteBody.indexOf(Buffer.from('目')) + 1;
    assert.equal(Buffer.byteLength(decodeRequest([multibyteBody.subarray(0, split), multibyteBody.subarray(split)]).requirement), requirementLimit);
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    browser = await puppeteer.launch({ executablePath: process.env.CHROME_PATH || 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
      windowsHide: true, headless: true, args: ['--no-first-run', '--disable-gpu'] });
    const errors = [];
    async function client(mode, width) {
      const context = await browser.createBrowserContext();
      const page = await context.newPage();
      page.setDefaultTimeout(12_000);
      page.on('pageerror', error => errors.push(error.message));
      await page.setViewport({ width, height: 760, isMobile: mode !== 'desktop', hasTouch: mode !== 'desktop' });
      await page.goto('http://127.0.0.1:' + server.address().port + '/?mode=' + mode);
      return page;
    }
    const [desktop, phone, web] = await Promise.all([client('desktop', 1100), client('phone', 320), client('web', 390)]);
    await openForm(desktop);
    assert.doesNotMatch(await desktop.$eval('#chat-automation', n => n.textContent), /更多选项|运行分析|Git 交付/);
    await check(desktop, '.lsa-capability-note', '可自动检查');
    assert.equal(await desktop.$eval('.lsa-progress', el => el.hidden), true);
    let enrollment = await requestCount('enroll');
    await setField(desktop, '.lsa-form textarea', '目'.repeat(6667));
    await clickControl(desktop, '.chat-automation-primary');
    await check(desktop, '.lsa-form .lsa-error', '超出 1 字节');
    assert.equal(await requestCount('enroll'), enrollment);
    assert.equal(await desktop.evaluate(() => Object.keys(localStorage).some(key => key.endsWith('.registration'))), false);
    await setField(desktop, '.lsa-form textarea', '目'.repeat(6666) + 'ab');
    loseEnrollment = true;
    await clickControl(desktop, '.chat-automation-primary');
    await check(desktop, '.chat-automation-primary', '核对并重试').catch(async error => {
      error.message += ' ' + JSON.stringify({
        state: await desktop.evaluate(() => ({
          label: document.querySelector('.chat-automation-primary')?.textContent,
          error: document.querySelector('.lsa-form .lsa-error')?.textContent,
          form: document.querySelector('.lsa-form')?.hidden,
          storage: Object.keys(localStorage),
        })),
        requests: requests.map(r => r.action),
        errors,
      });
      throw error;
    });
    await desktop.reload();
    await openForm(desktop);
    assert.equal(await desktop.$eval('.lsa-form textarea', el => el.value.length), 6668);
    await check(desktop, '.chat-automation-primary', '核对并重试');
    await desktop.focus('.chat-automation-primary');
    await desktop.keyboard.press('Enter');
    await desktop.waitForFunction(() => !document.querySelector('#chat-automation').open).catch(async error => {
      error.message += ' ' + JSON.stringify({
        state: await desktop.evaluate(() => ({
          label:document.querySelector('.chat-automation-primary')?.textContent,
          error:document.querySelector('.lsa-form .lsa-error')?.textContent,
          active:document.activeElement?.className,
        })),
        requests:requests.map(r => r.action), errors,
      });
      throw error;
    });
    assert.equal(await requestCount('enroll'), enrollment + 1);
    assert.equal(await requestCount('registration'), 1);
    for (const page of [desktop, phone, web]) {
      await page.evaluate(() => lingerSessionAutonomy.refresh());
      await check(page, '.lsa-brief', '目标已保存，等待额度');
    }
    const v = goals.get('search');
    v.goal.requirement = '修复手机端搜索';
    // One preparation report remains the latest report while the host checks
    // the baseline, activates the plan and dispatches the implementation turn.
    const progress = async (phase, status, note) => {
      v.goal.phase = phase; v.revision++;
      await Promise.all([desktop, phone, web].map(async page => {
        await page.evaluate(() => lingerSessionAutonomy.refresh());
        await check(page, '.lsa-state', status);
        await check(page, '.lsa-brief', note);
        assert.doesNotMatch(await page.$eval('.lsa-summary', el => el.textContent), /待主机核对/);
      }));
    };
    v.desktopConnectionPending = true;
    v.runtime.message = '连接或投递暂不可确认，保留原意图自动核对：请在 ChatGPT 桌面客户端打开原会话，连接后核对并继续';
    v.runtime.nextWakeAtMs = Date.now() + 300000;
    await progress('reconciling', '等待 ChatGPT 连接', '自动重试');
    await check(phone, '.lsa-summary', '按提示修复后打开原会话');
    v.runtime.message = '';
    v.runtime.nextWakeAtMs = 0;
    v.desktopConnectionPending = false;
    v.preparingAcceptance = true;
    v.goal.rounds_used = 1;
    v.report = { sequence: 8, reportId: 'plan', requirementRevision: 1, summary: '已完成准备，待主机核对' };
    v.runtime.finalizeSent = true;
    await progress('quiescing', '准备核对基线', '本轮结束后');
    await progress('verifying', '正在核对基线', '自动继续');
    assert.equal(await phone.$eval('.lsa-brief', el => el.scrollWidth <= el.clientWidth), true);
    await phone.screenshot({ path: path.join(output, 'phone-baseline.png') });
    await phone.evaluate(() => lingerSessionAutonomy.setConnected(false));
    await check(phone, '.lsa-state', '连接中断');
    await check(phone, '.lsa-summary', '等待同步最新进度');
    await phone.evaluate(() => lingerSessionAutonomy.setConnected(true));
    await check(phone, '.lsa-brief', '通过后自动继续');
    v.runtime.message = '检查环境需要处理';
    await progress('needs_input', '需要你处理', '检查环境需要处理');
    v.runtime.finalizeSent = false;
    await progress('repair', '重新准备验收', '修复检查器');
    v.preparingAcceptance = false;
    v.acceptanceReportId = 'plan';
    await progress('repair', '基线已核对', '自动启动下一轮');
    v.goal.rounds_used = 2; v.runtime.bootstrapSent = true;
    await progress('running', '执行中', '已自动进入下一轮');
    v.runtime.message = '主机正在检查交付结果';
    await progress('verifying', '正在检查结果', '主机正在检查交付结果');
    v.runtime = {};
    v.goal.phase = 'running';
    v.report = { sequence: 10, reportId: 'report-new', stepId: 'search', requirementRevision: 1, summary: '已修复并复测手机键盘遮挡' };
    v.stepTitle = '检查手机搜索';
    v.revision++;
    await Promise.all([desktop, phone, web].map(page => page.evaluate(() => lingerSessionAutonomy.refresh())));
    await check(desktop, '.lsa-brief', '已修复并复测');
    const sent = await requestCount('control');
    await desktop.focus('.chat-auto-entry');
    await desktop.keyboard.press('Tab');
    assert.equal(await desktop.evaluate(() => document.activeElement.matches('.lsa-disclosure')), true);
    await desktop.keyboard.press('Enter');
    await desktop.waitForSelector('.lsa-detail-content', { visible: true });
    await desktop.keyboard.press('Space');
    await desktop.waitForFunction(() => document.activeElement.matches('.lsa-disclosure') && document.activeElement.getAttribute('aria-expanded') === 'false');
    await phone.click('.lsa-disclosure');
    await phone.waitForSelector('.lsa-detail-content', { visible: true });
    assert.ok(await phone.$eval('.lsa-disclosure', el => el.getBoundingClientRect().height) >= 44);
    assert.equal(await phone.evaluate(() => document.documentElement.scrollWidth), 320);
    await check(phone, '.lsa-plan-step', '检查手机搜索');
    v.report = { ...v.report, sequence: 9, summary: '迟到的旧报告' };
    await phone.evaluate(() => lingerSessionAutonomy.refresh());
    await check(phone, '.lsa-brief', '已修复并复测');
    await phone.evaluate(() => lingerSessionAutonomy.setConnected(false));
    await check(phone, '.lsa-state', '连接中断');
    assert.equal(await phone.$eval('[data-control=pause]', el => el.disabled), true);
    await phone.$eval('[data-control=pause]', el => el.click());
    assert.equal(await requestCount('control'), sent);
    await desktop.keyboard.press('Enter');
    await control(desktop, 'pause');
    await check(desktop, '.lsa-state', '已暂停');
    let release;
    holdNextStatus = resolve => { release = resolve; };
    await phone.evaluate(() => lingerSessionAutonomy.setConnected(true));
    await check(phone, '.lsa-state', '正在同步');
    assert.equal(await phone.$eval('[data-control=pause]', el => el.disabled), true);
    for (let count = 0; !release && count < 30; count++) await new Promise(resolve => setTimeout(resolve, 10));
    assert.ok(release); release();
    await check(phone, '.lsa-state', '已暂停');
    assert.equal(await phone.$eval('[data-control=resume]', el => el.disabled), false);
    const controlsBeforeLength = await requestCount('control');
    v.goal.requirement = '目'.repeat(6661); v.goal.control_revision++; v.revision++;
    await phone.evaluate(() => lingerSessionAutonomy.refresh());
    await control(phone, 'amend');
    await setField(phone, '.lsa-progress textarea', 'x');
    await control(phone, 'submit_amend');
    await check(phone, '.lsa-progress .lsa-label .lsa-error', '超出 1 字节');
    assert.equal(await requestCount('control'), controlsBeforeLength);
    await phone.setViewport({ width: 320, height: 410, isMobile: true, hasTouch: true });
    await phone.evaluate(() => { document.documentElement.dataset.theme = 'dark'; document.documentElement.style.setProperty('--accent','#df79b7'); });
    await phone.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
    assert.equal(await phone.$eval('.lsa-detail', el => getComputedStyle(el).transitionDuration), '0s');
    await phone.screenshot({ path: path.join(output, 'phone-320.png') });

    v.goal.requirement = '修复手机端搜索'; v.goal.phase = 'awaiting_acceptance'; v.goal.control_revision++; v.revision++;
    v.result = { artifactHash: 'a'.repeat(64), messageId: 'delivery', summary: '已交付搜索修复' };
    await phone.evaluate(() => lingerSessionAutonomy.refresh());
    await control(phone, 'result');
    await phone.waitForSelector('.lsa-result-highlight', { visible: true });
    assert.equal(v.goal.phase, 'awaiting_acceptance');
    await phone.click('.lsa-disclosure');
    await control(phone, 'return_for_repair');
    await setField(phone, '.lsa-progress textarea', '初版交付仍遮挡');
    await phone.evaluate(() => lingerSessionAutonomy.setConnected(false));
    await check(phone, '.lsa-state', '连接中断');
    assert.equal(await phone.$eval('[data-control=submit_repair]', el => el.disabled), true);
    v.goal.control_revision++; v.revision++;
    v.result = { ...v.result, artifactHash: 'b'.repeat(64) };
    await phone.evaluate(() => lingerSessionAutonomy.setConnected(true));
    await check(phone, '.lsa-detail .lsa-error', '交付版本已变化');
    assert.equal(await phone.$('[data-control=submit_repair]'), null);
    await control(phone, 'return_for_repair');
    assert.equal(await phone.$eval('.lsa-progress textarea', el => el.value), '');
    await check(phone, '.lsa-controls', '初版交付仍遮挡');
    const beforeEmptyReturn = await requestCount('control');
    await control(phone, 'submit_repair');
    assert.equal(await requestCount('control'), beforeEmptyReturn);
    await setField(phone, '.lsa-progress textarea', '新版 320px 仍遮挡');
    await control(phone, 'submit_repair');
    await check(phone, '.lsa-state', '正在修复');
    assert.equal(v.runtime.repairReason, '新版 320px 仍遮挡');
    assert.equal(requests.findLast(r => r.control?.action === 'return_for_repair').control.artifact_hash, 'b'.repeat(64));
    await web.evaluate(() => window.selectSession('empty'));
    await web.waitForFunction(() => document.querySelector('.lsa-progress').hidden);
    await web.evaluate(() => window.selectSession('search'));
    await check(web, '.lsa-state', '正在修复');
    await desktop.evaluate(() => lingerSessionAutonomy.refresh());
    const minContrast = Math.min(...await Promise.all([desktop, phone, web].map(contrast)));
    assert.ok(minContrast >= 4.5, 'status text contrast below 4.5:1');
    await desktop.screenshot({ path: path.join(output, 'desktop.png') });

    const delivery = view('delivery-race', '核对发送');
    delivery.goal.phase = 'reconciling';
    delivery.unresolvedDeliveries = [{ deliveryId:'delivery-one', payload:{text:'第一条待核对消息'} }];
    goals.set(delivery.sessionId, delivery); goalScopes.set(delivery.sessionId, account);
    await phone.evaluate(() => selectSession('delivery-race'));
    await check(phone, '.lsa-state', '需要你核对');
    await phone.click('.lsa-disclosure');
    await setField(phone, '[data-field=reconcile]', '只核对过第一条');
    const beforeAmendNavigation = await requestCount('control');
    await control(phone, 'amend');
    assert.equal(await phone.evaluate(() => document.activeElement.dataset.field), 'amend',
      'A goal amendment must not focus the delivery reconciliation evidence field');
    await phone.keyboard.type('updated goal');
    assert.equal(await phone.$eval('[data-field=amend]', el => el.value), 'updated goal');
    assert.equal(await phone.$eval('[data-field=reconcile]', el => el.value), '只核对过第一条');
    await control(phone, 'cancel_amend');
    assert.equal(await phone.evaluate(() => document.activeElement.dataset.control), 'amend');
    assert.equal(await requestCount('control'), beforeAmendNavigation);
    assert.equal(await requestCount('reconcile'), 0);
    delivery.unresolvedDeliveries = [{ deliveryId:'delivery-two', payload:{text:'第二条待核对消息'} }];
    delivery.revision++;
    await phone.evaluate(() => lingerSessionAutonomy.refresh());
    await check(phone, '.lsa-controls', '第二条待核对消息');
    assert.equal(await phone.$eval('.lsa-progress textarea', el => el.value), '');
    await check(phone, '.lsa-controls', '只核对过第一条');
    await control(phone, 'reconcile:delivery-two:delivered');
    assert.equal(await requestCount('reconcile'), 0);
    await setField(phone, '.lsa-progress textarea', '已独立核对第二条');
    unavailableReconcileSnapshot = true;
    const negativeReconcile = '[data-control="reconcile:delivery-two:not_delivered"]';
    await phone.focus(negativeReconcile);
    await phone.keyboard.press('Enter');
    await check(phone, '.lsa-action-status', '操作尚未确认');
    await phone.waitForFunction(sel => document.querySelector(sel + ':not(:disabled)'), {}, negativeReconcile);
    assert.match(await phone.evaluate(() => document.activeElement.textContent), /确认未送达/,
      'A retry must not move keyboard focus to the opposite reconciliation decision');
    await phone.keyboard.press('Enter');
    await check(phone, '.lsa-state', '已暂停');
    const reconciliations = requests.filter(r => r.action === 'reconcile');
    assert.deepEqual(reconciliations.map(r => [r.deliveryId, r.accepted]), [['delivery-two', false], ['delivery-two', false]]);
    assert.equal(reconciliations[0].operationId, reconciliations[1].operationId);

    await desktop.evaluate(() => selectSession('account-race'));
    await openForm(desktop);
    await setField(desktop, '.lsa-form textarea', '原账号未送达的目标');
    dropEnrollment = true;
    await clickControl(desktop, '.chat-automation-primary');
    await check(desktop, '.chat-automation-primary', '核对并重试');
    const oldRequest = requests.findLast(r => r.action === 'enroll');
    switchOnRegistration = 'other-user-same-workspace';
    await clickControl(desktop, '.chat-automation-primary');
    await desktop.waitForFunction(() => document.querySelector('.lsa-form textarea').value === '');
    assert.equal(requests.filter(r => r.action === 'enroll' && r.operationId === oldRequest.operationId).length, 1);
    assert.equal(goals.has('account-race'), false);
    account = oldRequest.accountScope;
    await desktop.evaluate(() => lingerSessionAutonomy.refresh());
    await check(desktop, '.chat-automation-primary', '核对并重试');
    assert.equal(await desktop.$eval('.lsa-form textarea', el => el.value), oldRequest.requirement);
    await clickControl(desktop, '.chat-automation-primary');
    await desktop.waitForFunction(() => !document.querySelector('#chat-automation').open);
    assert.equal(requests.filter(r => r.action === 'enroll' && r.operationId === oldRequest.operationId).length, 2);

    await desktop.evaluate(() => selectSession('large-history'));
    await openForm(desktop);
    await setField(desktop, '.lsa-form textarea', '可编辑的目标');
    rejectEnrollment = '历史与附件超过64MiB，请先明确本需求输入';
    await clickControl(desktop, '.chat-automation-primary');
    await check(desktop, '.lsa-form .lsa-error', '历史与附件超过64MiB');
    assert.equal(await desktop.$eval('.lsa-form textarea', el => el.readOnly), false);
    assert.equal(await desktop.$eval('.lsa-form textarea', el => el.value), '可编辑的目标');
    await setField(desktop, '.lsa-form textarea', '已修改登记目标');
    await clickControl(desktop, '.chat-automation-primary');
    await desktop.waitForFunction(() => !document.querySelector('#chat-automation').open);
    const corrections = requests.filter(r => r.action === 'enroll' && r.sessionId === 'large-history');
    assert.equal(corrections.length, 2);
    assert.notEqual(corrections[0].operationId, corrections[1].operationId);

    await desktop.evaluate(() => selectSession('foreign-binding'));
    await openForm(desktop);
    await setField(desktop, '.lsa-form textarea', '当前账号自己的草稿');
    rejectEnrollment = 'autonomy_goal_account_changed';
    await clickControl(desktop, '.chat-automation-primary');
    await check(desktop, '.lsa-form .lsa-error', '此会话的执行账号与当前账号不同');
    assert.equal(await desktop.$eval('.lsa-form textarea', el => el.readOnly), false);
    assert.equal(await desktop.$eval('.lsa-form textarea', el => el.value), '当前账号自己的草稿');
    assert.equal(await desktop.evaluate(() => Object.keys(localStorage).some(key => key.endsWith('foreign-binding.registration'))), false);
    await desktop.keyboard.press('Escape');

    await desktop.evaluate(scope => {
      for (const [id, accountScope] of [['legacy-unknown', undefined], ['legacy-bound', scope]]) {
        localStorage.setItem('linger.session-autonomy.pending.desktop.' + id, JSON.stringify({
          action:'enroll', operationId:id, sessionId:id, accountScope, requirement:'旧版目标',
          checks:[{name:'原检查',argv:['node','original.cjs'],protectedInputs:['original.cjs']}], outputs:['dist'],
        }));
      }
      selectSession('legacy-unknown');
    }, account);
    await openForm(desktop);
    await check(desktop, '.lsa-form .lsa-error', '无法核实原账号');
    assert.equal(await desktop.$eval('.lsa-form textarea', el => el.value), '');
    assert.ok(await desktop.evaluate(() => localStorage.getItem('linger.session-autonomy.pending.desktop.legacy-unknown')));
    assert.equal(requests.some(r => r.action === 'enroll' && r.operationId === 'legacy-unknown'), false);
    unavailableRegistrationSession = 'legacy-bound';
    await desktop.evaluate(() => selectSession('legacy-bound'));
    await openForm(desktop);
    await check(desktop, '.chat-automation-primary', '核对并重试');
    assert.equal(await desktop.$eval('.lsa-form textarea', el => el.value), '旧版目标');
    assert.equal(requests.filter(r => r.action === 'registration' && r.sessionId === 'legacy-bound').length, 2,
      'A transient unavailable snapshot must not permanently consume the legacy lookup');
    assert.equal(requests.filter(r => r.action === 'enroll' && r.operationId === 'legacy-bound').length, 0);
    await clickControl(desktop, '.chat-automation-primary');
    await desktop.waitForFunction(() => !document.querySelector('#chat-automation').open);
    const legacy = requests.find(r => r.action === 'enroll' && r.operationId === 'legacy-bound');
    assert.deepEqual([legacy.checks[0].argv, legacy.outputs], [['node','original.cjs'], ['dist']]);

    const preparation = view('manual-preparation', '核对执行条件后开始');
    preparation.goal.phase = 'needs_input';
    preparation.runtime.manualPreparation = '核对原会话可读取项目';
    goals.set(preparation.sessionId, preparation); goalScopes.set(preparation.sessionId, account);
    scheduleRows.set(preparation.sessionId, [{ id: 'local-preparation-schedule', revision: 1, title: '当前会话的定时任务' }]);
    scheduleRows.set('unrelated-fixture', [{ id: 'foreign-preparation-schedule', revision: 1, title: '其他会话的定时任务' }]);
    await phone.evaluate(() => selectSession('manual-preparation'));
    await check(phone, '.lsa-state', '需要你处理');
    await phone.click('.lsa-disclosure');
    await control(phone, 'pause');
    await check(phone, '.lsa-state', '已暂停');
    await control(phone, 'resume');
    await check(phone, '.lsa-state', '需要你处理');
    await control(phone, 'preparation');
    await setField(phone, '[data-field=prepare]', '已核对项目可读');
    const beforeApprovals = requests.filter(r => r.control?.action === 'confirm_preparation').length;
    await phone.evaluate(() => {
      const set = Storage.prototype.setItem;
      window.restoreDecisionStorage = () => { Storage.prototype.setItem = set; };
      Storage.prototype.setItem = function(key, value) {
        if (key.includes('.decision.prepare.')) throw Error('Fixture storage unavailable');
        return set.call(this, key, value);
      };
    });
    await control(phone, 'confirm_preparation');
    await check(phone, '.lsa-error', '无法保存任务操作');
    assert.equal(requests.filter(r => r.control?.action === 'confirm_preparation').length, beforeApprovals);
    await phone.evaluate(() => restoreDecisionStorage());

    unavailableControlSnapshot = 'confirm_preparation';
    await control(phone, 'confirm_preparation');
    await check(phone, '.lsa-error', '操作尚未确认');
    assert.equal(await phone.$eval('[data-field=prepare]', el => el.value), '已核对项目可读');
    const heldPreparationStatus = new Promise(resolve => { holdNextStatus = resolve; });
    const heldApproval = new Promise(resolve => { holdNextControl = resolve; });
    await control(phone, 'confirm_preparation');
    const releaseApproval = await heldApproval;
    let latestEvidenceKey;
    try {
      assert.equal(await phone.$eval('[data-field=prepare]', el => el.readOnly), true,
        'Editing must not suggest that evidence can still change after the request is sent');
      latestEvidenceKey = await phone.evaluate(() => {
        const key = Object.keys(localStorage).find(name => localStorage.getItem(name) === JSON.stringify('已核对项目可读'));
        localStorage.setItem(key, JSON.stringify('另一窗口补充的核对草稿'));
        return key;
      });
      assert.ok(latestEvidenceKey);
    } finally { releaseApproval(); }
    const releasePreparationStatus = await heldPreparationStatus;
    try {
      await phone.waitForFunction(() => !document.querySelector('[data-field="prepare"]'));
      assert.match(await phone.$eval('.lsa-legacy', el => el.textContent), /当前会话的定时任务/);
      assert.doesNotMatch(await phone.$eval('.lsa-legacy', el => el.textContent), /其他会话的定时任务/);
    } finally { releasePreparationStatus(); }
    const approvals = requests.filter(r => r.control?.action === 'confirm_preparation').slice(beforeApprovals);
    assert.equal(approvals.length, 2);
    assert.equal(approvals[0].operationId, approvals[1].operationId, 'Unavailable approval snapshot must reuse original operation ID');
    await check(phone, '.lsa-state', '执行中');
    assert.equal(await phone.evaluate(key => JSON.parse(localStorage.getItem(key)), latestEvidenceKey), '另一窗口补充的核对草稿',
      'Acknowledging the earlier evidence must not remove a newer saved draft');
    assert.equal(approvals[1].control.evidence, '已核对项目可读');
    scheduleRows.delete(preparation.sessionId);
    scheduleRows.delete('unrelated-fixture');

    const folder = view('directory-result', '交付整个目录');
    folder.goal.phase = 'completed';
    folder.result = {paths:['dist/docs/readme.txt','dist/result.txt'],
      links:['/__linger_artifacts/' + 'a'.repeat(64) + '/readme.txt','/__linger_artifacts/' + 'b'.repeat(64) + '/result.txt']};
    goals.set(folder.sessionId, folder); goalScopes.set(folder.sessionId, account);
    await desktop.evaluate(() => {
      window.lingerArtifacts = {reference: href => ({href,name:href.split('/').at(-1)}), preview: ref => { window.previewedFile = ref.href; }};
      selectSession('directory-result');
    });
    await check(desktop, '.lsa-state', '已完成');
    await desktop.click('.lsa-disclosure');
    await control(desktop, 'result');
    await check(desktop, '.lsa-controls', 'dist/docs/readme.txt');
    const focusArtifact = name => desktop.evaluate(text => {
      [...document.querySelectorAll('.lsa-controls button')].find(el => el.textContent === text)?.focus();
    }, name);
    await focusArtifact('dist/docs/readme.txt');
    await desktop.keyboard.press('Enter');
    assert.equal(await desktop.evaluate(() => window.previewedFile), folder.result.links[0]);
    await focusArtifact('dist/result.txt');
    folder.result = { ...folder.result, summary: '来自另一客户端的交付摘要' };
    folder.revision++;
    await desktop.evaluate(() => lingerSessionAutonomy.refresh());
    assert.equal(await desktop.evaluate(() => document.activeElement.textContent), 'dist/result.txt',
      'An unrelated result update must not focus a different artifact');
    await desktop.keyboard.press('Enter');
    assert.equal(await desktop.evaluate(() => window.previewedFile), folder.result.links[1]);
    folder.result = { ...folder.result, artifactHash: 'd'.repeat(64),
      paths:['dist/docs/readme.txt','dist/replacement.txt'],
      links:[folder.result.links[0], '/__linger_artifacts/' + 'd'.repeat(64) + '/replacement.txt'] };
    folder.revision++;
    await desktop.evaluate(() => lingerSessionAutonomy.refresh());
    await check(desktop, '.lsa-action-status', '交付版本已变化');
    assert.doesNotMatch(await desktop.$eval('.lsa-controls', el => el.textContent), /dist\/result|dist\/replacement/);
    await control(desktop, 'result');
    await check(desktop, '.lsa-controls', 'dist/replacement.txt');

    account = null;
    await desktop.evaluate(() => selectSession('cursor-local-fixture'));
    await openForm(desktop);
    await check(desktop, '.lsa-capability-note', '最终结果需要你验收');
    await desktop.evaluate(() => lingerSessionAutonomy.refresh());
    assert.equal(await desktop.$eval('.lsa-form textarea', el => el.disabled), false);
    await setField(desktop, '.lsa-form textarea', 'Cursor 首个目标');
    await clickControl(desktop, '.chat-automation-primary');
    await desktop.waitForFunction(() => !document.querySelector('#chat-automation').open);
    const cursorGoal = goals.get('cursor-local-fixture');
    cursorGoal.goal.phase = 'completed'; cursorGoal.goal.control_revision++; cursorGoal.revision++;
    cursorGoal.result = { messageId:'delivery', summary:'仅聊天交付', links:[] };
    await desktop.evaluate(() => lingerSessionAutonomy.refresh());
    await check(desktop, '.lsa-state', '已完成');
    await desktop.click('.lsa-disclosure');
    await control(desktop, 'result');
    await desktop.waitForSelector('.lsa-result-highlight');
    await desktop.click('.lsa-disclosure');
    await control(desktop, 'new_goal');
    await desktop.waitForFunction(() => !document.querySelector('.chat-automation-primary').disabled);
    await setField(desktop, '.lsa-form textarea', 'Cursor 下一个目标');
    await clickControl(desktop, '.chat-automation-primary');
    await desktop.waitForFunction(() => !document.querySelector('#chat-automation').open);
    assert.equal(requests.findLast(r => r.action === 'enroll').previousGoalId, cursorGoal.goal.id);
    await desktop.evaluate(() => selectSession('detached-draft'));
    account = 'browser-fixture';
    await desktop.evaluate(() => lingerSessionAutonomy.refresh());
    await openForm(desktop);
    await setField(desktop, '.lsa-form textarea', '重挂表单后保留草稿');
    await desktop.evaluate(() => document.querySelector('.lsa-panel').remove());
    await desktop.waitForFunction(() => document.querySelector('#chat-automation .lsa-form textarea')?.value === '重挂表单后保留草稿');

    await phone.evaluate(() => selectSession('ime-draft-no-goal'));
    await openForm(phone);
    await setField(phone, '.lsa-form textarea', '输入法选字期间保留草稿');
    await phone.evaluate(() => {
      const input = document.querySelector('#chat-automation .lsa-form textarea');
      input.focus();
      input.dispatchEvent(new KeyboardEvent('keydown', {
        key:'Escape', isComposing:true, bubbles:true, cancelable:true,
      }));
    });
    assert.equal(await phone.$eval('#chat-automation', n => n.open), true);
    assert.equal(await phone.$eval('#chat-automation .lsa-form textarea', n => n.value), '输入法选字期间保留草稿');
    await phone.keyboard.press('Escape');
    await phone.waitForFunction(() => !document.querySelector('#chat-automation').open);

    const schedules = [
      { id: 'first', revision: 1, title: 'LongSchedule'.repeat(32) },
      { id: 'second', revision: 1, title: '第二个定时任务' },
    ];
    scheduleRows.set('scheduled-only', schedules);
    await phone.reload(); // Start with an ordinary launcher entry, not a dialog closing animation/history event.
    await phone.evaluate(() => selectSession('scheduled-only'));
    await check(phone, '.lsa-state', '已启用定时任务');
    await phone.evaluate(() => {
      document.querySelector('.chat-more-entry').click();
      if (document.querySelector('#chat-actions-menu').hidden) throw Error('Automation menu did not open');
      document.querySelector('.chat-auto-entry').click();
    });
    await phone.waitForFunction(() => document.querySelector('.lsa-progress').dataset.expanded === 'true' ||
      document.querySelector('#chat-automation').open);
    assert.equal(await phone.$eval('#chat-automation', el => el.open), false,
      'The automation launcher should reveal an existing schedule, not a new-goal form');
    assert.equal(await phone.evaluate(() => document.activeElement.className), 'lsa-disclosure');
    await control(phone, 'new_goal');
    await phone.waitForFunction(() => document.querySelector('#chat-automation').open &&
      !document.querySelector('.chat-automation-primary').disabled);
    await phone.keyboard.press('Escape');
    await phone.waitForFunction(() => !document.querySelector('#chat-automation').open);
    await phone.waitForSelector('.lsa-detail', { visible: true });
    await phone.evaluate(() => document.querySelector('.lsa-disclosure').scrollIntoView());
    const layout = await phone.$eval('.lsa-detail-content', el => ({ visible: el.clientWidth, scroll: el.scrollWidth, width: innerWidth }));
    assert.equal(layout.width, 320);
    assert.equal(layout.scroll, layout.visible, 'A long schedule title must not create horizontal scrolling');
    await phone.focus('[data-control="disable_schedule:second"]');
    schedules[1].title = '刷新后的第二个定时任务';
    await phone.evaluate(() => lingerSessionAutonomy.refresh());
    await check(phone, '.lsa-legacy', '刷新后的第二个定时任务');
    assert.equal(await phone.evaluate(() => document.activeElement.dataset.control), 'disable_schedule:second');
    const beforeScheduleChange = await requestCount('control_schedule');
    schedules[1].title = '另一端修改后的定时任务';
    schedules[1].revision++;
    await phone.evaluate(() => lingerSessionAutonomy.refresh());
    await check(phone, '.lsa-legacy', '另一端修改后的定时任务');
    assert.equal(await phone.evaluate(() => document.activeElement.className), 'lsa-disclosure',
      'An updated schedule must not inherit focus on a destructive control from its old revision');
    assert.equal(await phone.$eval('[data-control="disable_schedule:second"]', el => el.getAttribute('aria-label')),
      '停用定时任务：另一端修改后的定时任务');
    await phone.keyboard.press('Enter');
    assert.equal(await requestCount('control_schedule'), beforeScheduleChange);
    assert.equal(await phone.$eval('.lsa-disclosure', el => el.getAttribute('aria-expanded')), 'false');
    await phone.keyboard.press('Enter');
    await phone.focus('[data-control="disable_schedule:second"]');
    await phone.keyboard.press('Escape');
    assert.equal(await phone.$eval('.lsa-disclosure', el => el.getAttribute('aria-expanded')), 'false');
    assert.equal(await phone.evaluate(() => document.activeElement.className), 'lsa-disclosure');
    await phone.keyboard.press('Enter');
    await phone.evaluate(() => {
      const header = document.querySelector('#chat-screen > .topbar');
      header.replaceWith(header.cloneNode(true));
    });
    await phone.waitForFunction(() => document.querySelector('#chat-screen > .topbar + .lsa-progress')?.dataset.expanded === 'true');
    assert.equal(await phone.$eval('.lsa-detail', el => el.inert), false);
    loseScheduleReceipt = true;
    await phone.waitForFunction(() => !document.querySelector('[data-control="disable_schedule:second"]')?.disabled);
    await phone.click('[data-control="disable_schedule:second"]');
    await check(phone, '.lsa-error', '停用尚未确认');
    await phone.waitForFunction(() => document.querySelector('[data-control="disable_schedule:second"]:not(:disabled)'));
    const heldScheduleStatus = new Promise(resolve => { holdNextStatus = resolve; });
    await phone.click('[data-control="disable_schedule:second"]');
    await phone.waitForFunction(() => !document.querySelector('[data-control="disable_schedule:second"]'));
    const disables = requests.filter(r => r.action === 'control_schedule' && r.scheduleId === 'second');
    assert.equal(disables.length, 2);
    assert.equal(disables[0].operationId, disables[1].operationId, 'Uncertain disable must retry the same operation ID');
    assert.equal(await phone.$eval('.lsa-legacy', el => el.querySelectorAll('.lsa-schedule').length), 1);
    (await heldScheduleStatus)();
    for (const [index, page] of [desktop, phone].entries()) {
      const session = 'pending-feedback-' + index;
      const target = view(session, '等待响应反馈');
      target.goal.phase = 'running';
      goals.set(session, target); goalScopes.set(session, account);
      await page.evaluate(id => selectSession(id), session);
      await check(page, '.lsa-state', '执行中');
      await page.click('.lsa-disclosure');
      const beforeStop = await requestCount('control');
      await control(page, 'stop_prompt');
      assert.equal(await page.evaluate(() => document.activeElement.dataset.control), 'cancel_stop',
        'The stop confirmation must focus its safe cancel action, not Pause');
      await page.keyboard.press('Enter');
      assert.equal(await page.evaluate(() => document.activeElement.dataset.control), 'stop_prompt');
      assert.equal(await requestCount('control'), beforeStop);
      unavailableControlSnapshot = 'pause';
      const held = new Promise(resolve => { holdNextControl = resolve; });
      await control(page, 'pause');
      const release = await held;
      try {
        await check(page, '.lsa-action-status', '正在提交操作');
        const status = await page.$eval('.lsa-action-status', el => {
          const bounds = el.getBoundingClientRect();
          return { outsideEvidence: !el.closest('.lsa-detail-content'), live: el.getAttribute('role'),
            visible: bounds.top >= 0 && bounds.bottom <= window.visualViewport.height };
        });
        assert.deepEqual(status, { outsideEvidence: true, live: 'status', visible: true });
        assert.equal(await page.$eval('[data-control=pause]', el => el.disabled), true);
      } finally { release(); }
      await check(page, '.lsa-action-status', '操作尚未确认');
      await page.waitForFunction(() => !document.querySelector('[data-control=pause]').disabled);
      assert.equal(await page.evaluate(() => document.activeElement.dataset.control), 'pause',
        'A failed operation must return keyboard focus to its original retry control');
      await page.keyboard.press('Enter');
      await check(page, '.lsa-state', '已暂停');
      assert.equal(await page.$eval('.lsa-action-status', el => el.textContent), '');
      const beforeConfirm = await requestCount('control');
      await control(page, 'stop_prompt');
      await control(page, 'stop');
      await check(page, '.lsa-state', '已停止');
      assert.equal(await requestCount('control'), beforeConfirm + 1);
      assert.equal(requests.findLast(r => r.action === 'control').control.action, 'stop');
      goals.delete(session); goalScopes.delete(session);
    }
    const acceptance = view('acceptance-revision-race', '核对后验收交付');
    acceptance.goal.phase = 'awaiting_acceptance';
    acceptance.result = { artifactHash: 'c'.repeat(64), summary: '来自第一份交付' };
    goals.set(acceptance.sessionId, acceptance); goalScopes.set(acceptance.sessionId, account);
    await phone.evaluate(id => selectSession(id), acceptance.sessionId);
    await check(phone, '.lsa-state', '待确认');
    await phone.click('.lsa-disclosure');
    const beforeAcceptance = requests.filter(r => r.control?.action === 'accept').length;
    await control(phone, 'accept');
    await check(phone, '.lsa-controls', '确认完成此版本');
    assert.equal(await phone.evaluate(() => document.activeElement.dataset.control), 'cancel_accept');
    assert.equal(requests.filter(r => r.control?.action === 'accept').length, beforeAcceptance);
    // The result can be republished with a new hash before the control
    // revision changes. Old confirmation must not approve the new result.
    acceptance.result = { artifactHash: 'd'.repeat(64), summary: '来自第二份交付' };
    acceptance.revision++;
    await phone.evaluate(() => lingerSessionAutonomy.refresh());
    await check(phone, '.lsa-action-status', '交付版本已变化');
    assert.equal(await phone.$('[data-control=submit_accept]'), null);
    assert.equal(requests.filter(r => r.control?.action === 'accept').length, beforeAcceptance);
    await control(phone, 'accept');
    await control(phone, 'submit_accept');
    await check(phone, '.lsa-state', '已完成');
    const acceptanceRequests = requests.filter(r => r.control?.action === 'accept');
    assert.equal(acceptanceRequests.length, beforeAcceptance + 1);
    assert.equal(acceptanceRequests.at(-1).control.artifact_hash, 'd'.repeat(64));
    for (const committed of [true, false]) {
      const target = view('pause-lost-' + committed, '验证暂停丢响应');
      target.goal.phase = 'running';
      goals.set(target.sessionId, target); goalScopes.set(target.sessionId, account);
      await phone.evaluate(id => selectSession(id), target.sessionId);
      await check(phone, '.lsa-state', '执行中');
      await phone.click('.lsa-disclosure');
      unavailableControlSnapshot = 'pause';
      commitBeforeUnavailableControl = committed;
      await control(phone, 'pause');
      const pauses = () => requests.filter(r => r.goalId === target.goal.id && r.control?.action === 'pause');
      assert.equal(pauses().length, 1);
      if (committed) {
        await check(phone, '.lsa-state', '已暂停');
        assert.equal(await phone.$eval('.lsa-action-status', el => el.textContent), '',
          'The old retry prompt must not contradict a newer authoritative goal state');
        assert.ok(await phone.evaluate(op => Object.keys(localStorage).some(key => localStorage.getItem(key)?.includes(op)),
          pauses()[0].operationId), 'An observed state change is not an operation receipt');
      } else {
        await check(phone, '.lsa-action-status', '操作尚未确认');
        await phone.reload();
        await phone.evaluate(id => selectSession(id), target.sessionId);
        await check(phone, '.lsa-state', '执行中');
        await phone.click('.lsa-disclosure');
        await control(phone, 'pause');
        await check(phone, '.lsa-state', '已暂停');
        assert.deepEqual(pauses().map(r => r.operationId), [pauses()[0].operationId, pauses()[0].operationId],
          'Same goal revision must replay the persisted operation across reload');
      }
    }
    const offlineSession = 'offline-intake-fixture';
    await phone.evaluate(id => {
      lingerSessionAutonomy.setConnected(false);
      selectSession(id);
    }, offlineSession);
    await phone.evaluate(() => showGoal());
    await check(phone, '.lsa-capability-note', '连接中断');
    assert.equal(await phone.$eval('.chat-automation-primary', el => el.disabled), true);
    assert.equal(requests.filter(r => r.action === 'preflight' && r.sessionId === offlineSession).length, 0);
    await phone.evaluate(() => lingerSessionAutonomy.setConnected(true));
    await check(phone, '.lsa-capability-note', '可自动检查');
    await phone.waitForFunction(() => !document.querySelector('.chat-automation-primary').disabled);
    assert.equal(requests.filter(r => r.action === 'preflight' && r.sessionId === offlineSession).length, 1);
    await setField(phone, '.lsa-form textarea', '断线重连后登记目标');
    await clickControl(phone, '.chat-automation-primary');
    await phone.waitForFunction(() => !document.querySelector('#chat-automation').open);
    assert.equal(goals.get(offlineSession)?.goal.requirement, '断线重连后登记目标');
    for (const [index, page] of [desktop, phone].entries()) {
      const session = 'opening-focus-' + index;
      await page.reload();
      await page.evaluate(id => selectSession(id), session);
      await openForm(page);
      const held = new Promise(resolve => { heldPreflight = { session, resolve }; });
      await page.evaluate(() => {
        window.fixtureOldIntake = lingerSessionAutonomy.open();
      });
      const release = await held;
      try {
        await page.evaluate(async () => {
          lingerSessionAutonomy.close();
          await lingerSessionAutonomy.open();
          document.querySelector('.chat-auto-close').focus();
        });
        assert.equal(await page.evaluate(() => document.activeElement.className), 'chat-auto-close');
      } finally { release(); }
      await page.evaluate(() => window.fixtureOldIntake);
      assert.equal(await page.evaluate(() => document.activeElement.className), 'chat-auto-close',
        'A response from the previously closed intake must not reopen the keyboard or steal focus');
    }
    await phone.reload();
    const delayedResult = view('pending-transcript', '打开未缓存交付消息');
    delayedResult.goal.phase = 'completed';
    delayedResult.result = { messageId: 'fixture-delayed-result', summary: '需要加载原会话' };
    goals.set(delayedResult.sessionId, delayedResult); goalScopes.set(delayedResult.sessionId, account);
    await phone.evaluate(id => {
      selectSession(id);
      const originalTimeout = window.setTimeout;
      window.fixtureRestoreTimer = () => { window.setTimeout = originalTimeout; };
      window.setTimeout = (fn, ms, ...args) => originalTimeout(fn, ms === 12_000 ? 1_000 : ms, ...args);
      window.fixtureHistoryLoads = 0;
      window.fixtureLoadHistory = () => {
        window.fixtureHistoryLoads++;
        return new Promise(() => {});
      };
    }, delayedResult.sessionId);
    await check(phone, '.lsa-state', '已完成');
    await phone.click('.lsa-disclosure');
    await control(phone, 'result');
    await check(phone, '.lsa-action-status', '正在加载交付消息');
    await phone.$eval('[data-control=result]', el => el.click());
    assert.equal(await phone.evaluate(() => window.fixtureHistoryLoads), 1);
    await check(phone, '.lsa-action-status', '加载交付消息超时');
    assert.equal(await phone.$eval('.lsa-disclosure', el => el.getAttribute('aria-expanded')), 'true');
    await phone.evaluate(() => {
      fixtureRestoreTimer();
      window.fixtureLoadHistory = () => {
        window.fixtureHistoryLoads++;
        const message = document.createElement('p');
        message.dataset.msgId = 'fixture-delayed-result';
        message.textContent = '重新加载后的交付结果';
        document.querySelector('#messages').append(message);
      };
    });
    await control(phone, 'result');
    await phone.waitForSelector('[data-msg-id=fixture-delayed-result].lsa-result-highlight');
    assert.equal(await phone.evaluate(() => window.fixtureHistoryLoads), 2);
    const boundGoal = view('budget-hard-caps', '使用剩余可调整时间');
    Object.assign(boundGoal.goal, {
      phase: 'budget_exhausted', mode: 'off', max_rounds: 10_000, max_active_ms: 31_536_000_000 - 3_600_000,
    });
    goals.set(boundGoal.sessionId, boundGoal); goalScopes.set(boundGoal.sessionId, account);
    await phone.evaluate(id => selectSession(id), boundGoal.sessionId);
    await check(phone, '.lsa-state', '已达到任务上限');
    await phone.click('.lsa-disclosure');
    assert.equal(await phone.$eval('[data-control=raise_budget]', el => el.textContent), '增加 1 小时',
      'Do not advertise rounds or a full day when only one hour is available');
    await control(phone, 'raise_budget');
    await check(phone, '.lsa-state', '已暂停');
    assert.deepEqual(requests.findLast(r => r.control?.action === 'raise_budget').control,
      { action:'raise_budget', max_rounds:10_000, max_active_ms:31_536_000_000 });
    boundGoal.goal.phase = 'budget_exhausted';
    boundGoal.revision++;
    await phone.evaluate(() => lingerSessionAutonomy.refresh());
    await check(phone, '.lsa-state', '已达到任务上限');
    assert.equal(await phone.$('[data-control=raise_budget]'), null, 'Do not dispatch a no-op budget increase at both hard caps');
    await check(phone, '.lsa-summary', '已达可配置上限');
    assert.equal(requests.filter(r => r.goalId === boundGoal.goal.id && r.control?.action === 'raise_budget').length, 1);
    await phone.reload();
    const scopeSession = 'preflight-account-switch';
    await phone.evaluate(id => selectSession(id), scopeSession);
    await openForm(phone);
    await check(phone, '.lsa-capability-note', '可自动检查');
    const previousScope = account;
    const replacementScope = 'fixture-manual-account';
    preflightModeByAccount.set(replacementScope, 'manual_acceptance_required');
    const heldAccountPreflight = new Promise(resolve => { heldPreflight = { session:scopeSession, resolve }; });
    await phone.evaluate(() => {
      window.fixturePreflightResponses = [];
      lingerSessionAutonomy.setConnected(false);
      lingerSessionAutonomy.setConnected(true);
    });
    const releaseAccountPreflight = await heldAccountPreflight;
    try {
      await phone.evaluate(() => lingerSessionAutonomy.refresh());
      const oldPreflightCount = requests.filter(r => r.action === 'preflight' && r.sessionId === scopeSession).length;
      account = replacementScope;
      await phone.evaluate(() => lingerSessionAutonomy.refresh());
      await check(phone, '.lsa-capability-note', '最终结果需要你验收');
      assert.equal(requests.filter(r => r.action === 'preflight' && r.sessionId === scopeSession).length, oldPreflightCount + 1);
    } finally { releaseAccountPreflight(); }
    await phone.waitForFunction(id => fixturePreflightResponses.some(([session, mode]) => session === id &&
      mode === 'automatic_checks_available'), {}, scopeSession);
    assert.match(await phone.$eval('.lsa-capability-note', el => el.textContent), /最终结果需要你验收/,
      'A late response for the previous account must not overwrite the current permissions');
    account = previousScope;
    await phone.reload();
    const abaGoal = view('account-aba-mutations', '隔离切回账号后的新操作');
    abaGoal.goal.phase = 'running';
    goals.set(abaGoal.sessionId, abaGoal); goalScopes.set(abaGoal.sessionId, account);
    const originalScope = account;
    await phone.evaluate(id => selectSession(id), abaGoal.sessionId);
    await check(phone, '.lsa-state', '执行中');
    await phone.click('.lsa-disclosure');
    unavailableControlSnapshot = 'pause';
    const holdOldPause = new Promise(resolve => { holdNextControl = resolve; });
    await control(phone, 'pause');
    const releaseOldPause = await holdOldPause;
    let releaseNewStop;
    try {
      account = 'fixture-aba-other-account';
      await phone.evaluate(() => lingerSessionAutonomy.refresh());
      await phone.waitForFunction(() => document.querySelector('.lsa-progress').hidden);
      account = originalScope;
      await phone.evaluate(() => lingerSessionAutonomy.refresh());
      await check(phone, '.lsa-state', '执行中');
      await phone.click('.lsa-disclosure');
      await control(phone, 'stop_prompt');
      const holdNewStop = new Promise(resolve => { holdNextControl = resolve; });
      await control(phone, 'stop');
      releaseNewStop = await holdNewStop;
      releaseOldPause();
      await phone.waitForFunction(id => window.fixtureControlResponses?.some(([goal, action, available]) =>
        goal === id && action === 'pause' && available === false), {}, abaGoal.goal.id);
      assert.equal(await phone.$eval('.lsa-action-status', el => el.textContent), '正在提交操作…',
        'Old account incarnation must not overwrite the latest pending action');
      assert.equal(await phone.$eval('[data-control=stop]', el => el.disabled), true);
      assert.equal(requests.filter(r => r.goalId === abaGoal.goal.id && r.control?.action === 'stop').length, 1);
    } finally {
      releaseOldPause();
      releaseNewStop?.();
      account = originalScope;
    }
    await check(phone, '.lsa-state', '已停止');
    for (const rejects of [false, true]) {
      await phone.reload();
      const session = 'intake-draft-race-' + rejects;
      const before = '正在提交的旧目标';
      const after = '另一窗口保存的新目标草稿';
      const newerOperation = 'fixture-newer-' + session;
      await phone.evaluate(id => selectSession(id), session);
      await openForm(phone);
      await setField(phone, '.lsa-form textarea', before);
      if (rejects) rejectEnrollment = '旧目标登记被拒绝';
      const holdEnrollment = new Promise(resolve => { holdNextEnrollment = resolve; });
      await clickControl(phone, '.chat-automation-primary');
      const releaseEnrollment = await holdEnrollment;
      let keys;
      try {
        keys = await phone.evaluate(({ session, after, newerOperation }) => {
          const record = Object.keys(localStorage).find(key => key.endsWith('.' + session + '.registration'));
          const draft = Object.keys(localStorage).find(key => key.endsWith('.' + session + '.draft'));
          const submitted = JSON.parse(localStorage.getItem(record));
          localStorage.setItem(draft, JSON.stringify(after));
          localStorage.setItem(record, JSON.stringify({ ...submitted, operationId:newerOperation, requirement:after }));
          return { record, draft };
        }, { session, after, newerOperation });
        assert.ok(keys.record && keys.draft);
      } finally { releaseEnrollment(); }
      if (rejects) await check(phone, '.lsa-form .lsa-error', '旧目标登记被拒绝');
      else await phone.waitForFunction(() => !document.querySelector('#chat-automation').open);
      const saved = await phone.evaluate(({ record, draft }) => [
        JSON.parse(localStorage.getItem(record))?.operationId, JSON.parse(localStorage.getItem(draft)),
      ], keys);
      assert.deepEqual(saved, [newerOperation, after],
        'The old enrollment response must not remove or overwrite newer same-scope form state');
      assert.deepEqual(requests.filter(r => r.action === 'enroll' && r.sessionId === session).map(r => r.requirement), [before]);
    }
    assert.deepEqual(errors, []);
    console.log(JSON.stringify({ ok: true, clients: 3, minWidth: 320, simulatedKeyboardHeight: 410,
      minContrast: Number(minContrast.toFixed(2)), modelCalls: 0, screenshots: output }));
  } finally {
    await browser?.close();
    server.closeAllConnections();
    await new Promise(resolve => server.close(resolve));
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
