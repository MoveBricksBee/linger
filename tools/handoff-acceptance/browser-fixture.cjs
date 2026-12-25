'use strict';
const cp = require('node:child_process');
const { readFileSync } = require('node:fs');
const { join } = require('node:path');
const { once } = require('node:events');
const { setTimeout: delay } = require('node:timers/promises');
const runtime = require('../decision-test-runtime.cjs');
const assets = join(__dirname, '../../frontend/assets');
const submit = '.lsh-footer button.lsh-btn--primary';
const overlay = '#linger-session-handoff-overlay:not([hidden])';
const first = '[data-target-id="t1"]';
const second = '[data-target-id="t2"]';
const historyTab = '[data-role="handoff-history-tab"]';

function preview(request) {
  const clients = [
    ['chatgpt', 'ChatGPT'], ['cursor', 'Cursor'], ['kiro', 'Kiro'], ['grok', 'Grok CLI'],
    ['antigravity', 'Antigravity'], ['claude', 'Claude Code'], ['grok-bot', 'Grok Bot'],
  ];
  const selected = request.targetId;
  const create = request.targetMode === 'create_new';
  const modes = [
    ['native_archive', '整理源会话上下文并接续（离线·推荐）', '优先从 Cursor 原生记录整理去敏后的可读上下文(.md)，读不到时自动回退 Linger 本地消息。'],
    ['context_file', '导出 Linger 对话上下文并接续（离线）', '直接导出 Linger 本地保存的对话记录为 .md 后交接给目标会话。'],
    ['context_file_summarize', '先写摘要再转移（由当前助手总结）', '先请当前助手把总结报告写入固定目录的 .md，确认落盘后再仅携带摘要投递到目标会话。'],
  ];
  const sessions = [
    { id: 't1', title: '排查聊天记录恢复后消息丢失的问题，补充自动化测试' },
    { id: 't2', title: '另一项目的会话 ' + 'long-title-'.repeat(13) },
  ];
  return {
    sourceId: request.sourceId, sourceTitle: '手机端分组', sourceEngine: 'cursor', sourceEngineLabel: 'Cursor',
    sourceAvailable: true, exportDir: '/workspace/current/handoff-exports',
    selectedMode: request.mode || 'native_archive', selectedTargetId: selected || null,
    targetMode: create ? 'create_new' : 'existing',
    selectedCreateAvailable: create,
    selectedCreateSpec: create ? request.targetCreate || { engine: 'chatgpt', workspace: '/project/0' } : null,
    defaultWorkspace: '/project/0',
    workspaceChoices: Array.from({ length: 10 }, (_, i) => ({ path: '/project/' + i, name: '项目 ' + i })),
    newClients: clients.map(([id, label]) => ({
      id, label, defaultEngine: id, available: true, requiresWorkspace: true, supportsModelOptions: true,
      variants: [], agents: [],
    })),
    modes: modes.map(([mode, title, description]) => ({ mode, title, description, available: true })),
    groups: clients.map(([id, label], i) => ({
      id, label, engines: [id],
      sessions: (i === 0 ? sessions : [{ id: 'target-' + id, title: label + ' 任务' }]).map(item => ({
        ...item, engine: id, engineLabel: label, groupId: id, groupLabel: label,
        workspace: '/workspace/' + 'long-project-'.repeat(6), available: i !== 1,
        statusKind: 'offline', statusText: i === 1 ? '离线' : '空闲',
        ...(i === 1 ? { canWriteRules: true, fixableRulesWorkspace: '/project/1', unavailableReason: '目标工作区需更新 Cursor Linger 规则' } : {}),
      })),
    })),
    deliveryFormat: 'inline', deliveryBadge: '已内联',
    previewPrompt: selected || create ? '交接给 ' + (selected || '新目标') + '\n' + '上轮任务的执行记录及进度。\n'.repeat(60) : '',
  };
}

function task(phase, revision = 1, extra = {}) {
  return { id: 'job', sourceId: 's3', sourceTitle: '手机端分组', sourceEngine: 'cursor',
    targetId: 't1', targetTitle: '目标项目', targetEngine: 'chatgpt',
    phase, revision, statusMessage: '任务 ' + phase, sourceClosed: phase === 'completed', ...extra };
}

function service() {
  const state = { calls: [], rows: [], toasts: [], jumps: [], errors: [] };
  state.handle = async request => {
    state.calls.push(request);
    if (state[request.op]) return state[request.op](request);
    if (request.op === 'preview') return preview(request);
    if (request.op === 'status') return { handoffs: state.rows };
    if (request.op === 'start') return { handoff: task('completed', 2, { targetId: request.targetId || 'created' }) };
    if (request.op === 'compose_models') return { models: [{ id: 'model-a', displayName: '测试模型' }] };
    return { ok: true };
  };
  return state;
}

// Only isolated Chrome pages are resized. Never attach to the native WebView.
async function launch() {
  const spawn = cp.spawn;
  cp.spawn = (file, args, options) => spawn(file, args, { ...options, windowsHide: true });
  require('node:module').syncBuiltinESMExports();
  return runtime.puppeteer().launch({
    headless: true, executablePath: runtime.browserPath(), timeout: 15000, protocolTimeout: 15000,
    args: ['--disable-gpu', '--no-first-run'], windowsHide: true,
  });
}

async function pageFor(t, browser, mobile, width, height, api) {
  const page = await browser.newPage();
  t.after(() => page.close());
  page.setDefaultTimeout(6000);
  page.on('pageerror', error => api.errors.push(error.message));
  await page.setViewport({ width, height, isMobile: mobile, hasTouch: mobile });
  return page;
}

async function desktop(t, browser, api, width = 1250, height = 800) {
  const page = await pageFor(t, browser, false, width, height, api);
  await page.setContent('<!doctype html><html lang="zh-CN"><button id="open">转移恢复</button><main class="linger-ui-main__body"></main></html>');
  for (const file of ['linger-session-handoff.css', 'style-dvEcO-n1.css', 'linger-panel.css']) {
    await page.addStyleTag({ path: join(assets, file) });
  }
  await page.exposeFunction('backend', api.handle);
  await page.exposeFunction('notify', (msg, kind) => api.toasts.push({ msg, kind }));
  await page.exposeFunction('jump', id => api.jumps.push(id));
  await page.evaluate(() => {
    window.__TAURI_INTERNALS__ = { invoke: (command, args) => window.backend(args.request) };
    window.__TAURI__ = { event: { listen: async (name, fn) => { window.emitTask = row => fn({ payload: { handoff: row } }); } } };
  });
  await page.addScriptTag({ path: join(assets, 'linger-session-handoff.js') });
  await page.evaluate(async () => {
    const controller = window.lingerSessionHandoff;
    controller.bindDesktop({ toast: window.notify, openTarget: window.jump });
    controller.setActiveSession('s3');
    document.querySelector('#open').focus();
    await controller.open('s3');
  });
  return page;
}

async function startPhoneServer() {
  const server = cp.spawn(process.execPath, [join(__dirname, '../mobile-ui-mock.cjs')], {
    env: { ...process.env, LINGER_MOBILE_MOCK_PORT: '0' }, windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'],
  });
  const closed = once(server, 'close').catch(() => {});
  const close = async () => {
    if (server.exitCode == null && !server.signalCode) server.kill();
    await closed;
  };
  let timer;
  try {
    const origin = await new Promise((resolve, reject) => {
      let log = '';
      server.once('error', reject);
      server.once('exit', () => reject(new Error(log)));
      timer = setTimeout(() => reject(new Error('Mobile fixture failed to start: ' + log)), 8000);
      server.stderr.on('data', chunk => { log += chunk; });
      server.stdout.on('data', chunk => {
        log += chunk;
        const address = log.match(/http:\/\/127\.0\.0\.1:\d+/);
        if (address) resolve(address[0]);
      });
    });
    return { origin, close };
  } catch (error) {
    await close();
    throw error;
  } finally { clearTimeout(timer); }
}

async function chat(t, browser, server, api, width, height, dark = true) {
  const page = await pageFor(t, browser, true, width, height, api);
  await page.setRequestInterception(true);
  page.on('request', async request => {
    try {
      const route = new URL(request.url()).pathname;
      if (/^\/(instructions|session-handoff|session-autonomy)\.(js|css)$/.test(route)) {
        await request.respond({ contentType: route.endsWith('.css') ? 'text/css' : 'text/javascript',
          body: readFileSync(join(assets, 'linger-' + route.slice(1))) });
      } else if (route === '/api/session-model' && api.model) {
        await request.respond({ contentType: 'application/json', body: JSON.stringify(await api.model(request)) });
      } else if (route === '/api/session-handoff') {
        const result = await api.handle(JSON.parse(request.postData() || '{}'));
        await request.respond({ contentType: 'application/json', body: JSON.stringify(result) });
      } else await request.continue();
    } catch (error) {
      if (!page.isClosed()) api.errors.push(error.message);
    }
  });
  await page.goto(server.origin + '/#k=mock', { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('.session-item[data-session-id="s3"]', { visible: true });
  await page.evaluate(dark => window.lingerMobileApplyTheme(dark ? 'dark' : 'light'), dark);
  await page.tap('.session-item[data-session-id="s3"]');
  await page.waitForSelector('.chat-more-entry', { visible: true });
  await delay(350);
  return page;
}

async function phone(t, browser, server, api, width, height, dark = true) {
  const page = await chat(t, browser, server, api, width, height, dark);
  await page.tap('.chat-more-entry');
  await page.waitForSelector('.handoff-menu-entry', { visible: true });
  await page.tap('.handoff-menu-entry');
  await page.waitForSelector('.lsh-groups');
  await delay(240);
  return page;
}

async function settle(page) {
  await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
}

module.exports = { launch, service, preview, task, desktop, startPhoneServer, chat, phone, settle, submit, overlay, first, second, historyTab };
