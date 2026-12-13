// Exercise the shared production assets with three independent browser contexts.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const http = require('node:http');
const os = require('node:os');
const path = require('node:path');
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
let loseEnrollment = false;
let dropEnrollment = false;
let rejectEnrollment;
let switchOnRegistration;
let account = 'browser-fixture';
let holdNextStatus;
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
    { sessionId: r.sessionId, mode: 'automatic_checks_available' };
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
    case 'amend': g.requirement = r.control.requirement; g.requirement_revision++; break;
    case 'stop': g.mode = 'off'; g.phase = 'cancelled'; break;
    case 'confirm_preparation': g.phase = 'running'; v.runtime.manualPreparationRevision = g.requirement_revision; break;
    case 'return_for_repair': g.phase = 'repair'; v.runtime.repairReason = r.control.reason; v.result = null; break;
    case 'accept': g.phase = 'completed'; g.mode = 'off'; break;
    default: throw Error(r.control.action);
  }
  return scoped(v.sessionId);
}
const server = http.createServer(async (req, res) => {
  const url = new URL(req.url, 'http://localhost');
  if (url.pathname === '/rpc') {
    let bytes = '';
    for await (const chunk of req) bytes += chunk;
    const r = JSON.parse(bytes);
    requests.push(r);
    try {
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
      let result = JSON.stringify(mock(r));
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
      return res.json();
    };
    ${desktop ? "window.__TAURI_INTERNALS__ = {invoke: (name, args) => name === 'dev_team_conversation_context' ? Promise.resolve(ctx) : rpc(args.request)};" :
      "window.lingerSessionAutonomyPhoneBinding = {scope:'phone-fixture', context:()=>ctx, request:rpc};"}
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
  await page.waitForFunction(() => !document.querySelector('.chat-automation-primary')?.disabled);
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
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    browser = await puppeteer.launch({ executablePath: process.env.CHROME_PATH || 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
      headless: true, args: ['--no-first-run', '--disable-gpu'] });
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
    await desktop.click('.chat-automation-primary');
    await check(desktop, '.lsa-form .lsa-error', '超出 1 字节');
    assert.equal(await requestCount('enroll'), enrollment);
    assert.equal(await desktop.evaluate(() => Object.keys(localStorage).some(key => key.endsWith('.registration'))), false);
    await setField(desktop, '.lsa-form textarea', '目'.repeat(6666) + 'ab');
    loseEnrollment = true;
    await desktop.click('.chat-automation-primary');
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
    await desktop.click('.chat-automation-primary');
    await desktop.waitForFunction(() => !document.querySelector('#chat-automation').open);
    assert.equal(await requestCount('enroll'), enrollment + 1);
    assert.equal(await requestCount('registration'), 1);
    for (const page of [desktop, phone, web]) {
      await page.evaluate(() => lingerSessionAutonomy.refresh());
      await check(page, '.lsa-brief', '目标已保存，等待额度');
    }
    const v = goals.get('search');
    v.goal.requirement = '修复手机端搜索';
    v.goal.phase = 'running'; v.goal.rounds_used = 1;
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
    await setField(phone, '.lsa-progress textarea', '只核对过第一条');
    delivery.unresolvedDeliveries = [{ deliveryId:'delivery-two', payload:{text:'第二条待核对消息'} }];
    delivery.revision++;
    await phone.evaluate(() => lingerSessionAutonomy.refresh());
    await check(phone, '.lsa-controls', '第二条待核对消息');
    assert.equal(await phone.$eval('.lsa-progress textarea', el => el.value), '');
    await check(phone, '.lsa-controls', '只核对过第一条');
    await control(phone, 'reconcile');
    assert.equal(await requestCount('reconcile'), 0);
    await setField(phone, '.lsa-progress textarea', '已独立核对第二条');
    await control(phone, 'reconcile');
    await check(phone, '.lsa-state', '已暂停');
    assert.equal(requests.findLast(r => r.action === 'reconcile').deliveryId, 'delivery-two');

    await desktop.evaluate(() => selectSession('account-race'));
    await openForm(desktop);
    await setField(desktop, '.lsa-form textarea', '原账号未送达的目标');
    dropEnrollment = true;
    await desktop.click('.chat-automation-primary');
    await check(desktop, '.chat-automation-primary', '核对并重试');
    const oldRequest = requests.findLast(r => r.action === 'enroll');
    switchOnRegistration = 'other-user-same-workspace';
    await desktop.click('.chat-automation-primary');
    await desktop.waitForFunction(() => document.querySelector('.lsa-form textarea').value === '');
    assert.equal(requests.filter(r => r.action === 'enroll' && r.operationId === oldRequest.operationId).length, 1);
    assert.equal(goals.has('account-race'), false);
    account = oldRequest.accountScope;
    await desktop.evaluate(() => lingerSessionAutonomy.refresh());
    await check(desktop, '.chat-automation-primary', '核对并重试');
    assert.equal(await desktop.$eval('.lsa-form textarea', el => el.value), oldRequest.requirement);
    await desktop.click('.chat-automation-primary');
    await desktop.waitForFunction(() => !document.querySelector('#chat-automation').open);
    assert.equal(requests.filter(r => r.action === 'enroll' && r.operationId === oldRequest.operationId).length, 2);

    await desktop.evaluate(() => selectSession('large-history'));
    await openForm(desktop);
    await setField(desktop, '.lsa-form textarea', '可编辑的目标');
    rejectEnrollment = '历史与附件超过64MiB，请先明确本需求输入';
    await desktop.click('.chat-automation-primary');
    await check(desktop, '.lsa-form .lsa-error', '历史与附件超过64MiB');
    assert.equal(await desktop.$eval('.lsa-form textarea', el => el.readOnly), false);
    assert.equal(await desktop.$eval('.lsa-form textarea', el => el.value), '可编辑的目标');
    await setField(desktop, '.lsa-form textarea', '已修改登记目标');
    await desktop.click('.chat-automation-primary');
    await desktop.waitForFunction(() => !document.querySelector('#chat-automation').open);
    const corrections = requests.filter(r => r.action === 'enroll' && r.sessionId === 'large-history');
    assert.equal(corrections.length, 2);
    assert.notEqual(corrections[0].operationId, corrections[1].operationId);

    await desktop.evaluate(() => selectSession('foreign-binding'));
    await openForm(desktop);
    await setField(desktop, '.lsa-form textarea', '当前账号自己的草稿');
    rejectEnrollment = 'autonomy_goal_account_changed';
    await desktop.click('.chat-automation-primary');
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
    await desktop.evaluate(() => selectSession('legacy-bound'));
    await openForm(desktop);
    await check(desktop, '.chat-automation-primary', '核对并重试');
    assert.equal(await desktop.$eval('.lsa-form textarea', el => el.value), '旧版目标');
    await desktop.click('.chat-automation-primary');
    await desktop.waitForFunction(() => !document.querySelector('#chat-automation').open);
    const legacy = requests.find(r => r.action === 'enroll' && r.operationId === 'legacy-bound');
    assert.deepEqual([legacy.checks[0].argv, legacy.outputs], [['node','original.cjs'], ['dist']]);

    const preparation = view('manual-preparation', '核对执行条件后开始');
    preparation.goal.phase = 'needs_input';
    preparation.runtime.manualPreparation = '核对原会话可读取项目';
    goals.set(preparation.sessionId, preparation); goalScopes.set(preparation.sessionId, account);
    await phone.evaluate(() => selectSession('manual-preparation'));
    await check(phone, '.lsa-state', '需要你处理');
    await phone.click('.lsa-disclosure');
    await control(phone, 'pause');
    await check(phone, '.lsa-state', '已暂停');
    await control(phone, 'resume');
    await check(phone, '.lsa-state', '需要你处理');
    await control(phone, 'preparation');
    await setField(phone, '[data-field=prepare]', '已核对项目可读');
    await control(phone, 'confirm_preparation');
    await check(phone, '.lsa-state', '执行中');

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
    await control(desktop, 'artifact');
    assert.equal(await desktop.evaluate(() => window.previewedFile), folder.result.links[0]);

    account = null;
    await desktop.evaluate(() => selectSession('cursor-local-fixture'));
    await openForm(desktop);
    await check(desktop, '.lsa-capability-note', '最终结果需要你验收');
    await desktop.evaluate(() => lingerSessionAutonomy.refresh());
    assert.equal(await desktop.$eval('.lsa-form textarea', el => el.disabled), false);
    await setField(desktop, '.lsa-form textarea', 'Cursor 首个目标');
    await desktop.click('.chat-automation-primary');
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
    await desktop.click('.chat-automation-primary');
    await desktop.waitForFunction(() => !document.querySelector('#chat-automation').open);
    assert.equal(requests.findLast(r => r.action === 'enroll').previousGoalId, cursorGoal.goal.id);
    await desktop.evaluate(() => selectSession('detached-draft'));
    account = 'browser-fixture';
    await desktop.evaluate(() => lingerSessionAutonomy.refresh());
    await openForm(desktop);
    await setField(desktop, '.lsa-form textarea', '重挂表单后保留草稿');
    await desktop.evaluate(() => document.querySelector('.lsa-panel').remove());
    await desktop.waitForFunction(() => document.querySelector('#chat-automation .lsa-form textarea')?.value === '重挂表单后保留草稿');

    const schedules = [
      { id: 'first', revision: 1, title: 'LongSchedule'.repeat(32) },
      { id: 'second', revision: 1, title: '第二个定时任务' },
    ];
    scheduleRows.set('scheduled-only', schedules);
    await phone.evaluate(() => selectSession('scheduled-only'));
    await check(phone, '.lsa-state', '已启用定时任务');
    await phone.click('.lsa-disclosure');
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
    assert.deepEqual(errors, []);
    console.log(JSON.stringify({ ok: true, clients: 3, minWidth: 320, simulatedKeyboardHeight: 410,
      minContrast: Number(minContrast.toFixed(2)), modelCalls: 0, screenshots: output }));
  } finally {
    await browser?.close();
    server.closeAllConnections();
    await new Promise(resolve => server.close(resolve));
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
