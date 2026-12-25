'use strict';

const childProcess = require('node:child_process');
const { existsSync } = require('node:fs');
const { readFile } = require('node:fs/promises');
const { createServer } = require('node:http');
const { join } = require('node:path');

const clients = [
  ['chatgpt', 'ChatGPT'],
  ['claude', 'Claude Code'],
  ['grok', 'Grok CLI'],
  ['kiro', 'Kiro CLI'],
  ['cursor', 'Grok Build'],
  ['antigravity', 'Antigravity'],
  ['grok-bot', 'Grok Bot'],
];
const assets = join(__dirname, '../../frontend/assets');
const scope = '.linger-client-accounts-page';

function fixtureAccounts(clientId, automaticSupported) {
  return {
    clientId,
    accounts: ['A', 'B', 'C'].map(id => ({ id, label: `${clientId} fixture ${id}` })),
    activeId: 'A',
    revision: 1,
    note: '',
    capabilities: { manual: true, automatic: automaticSupported, reorder: automaticSupported, register: true, remove: true },
    ...(automaticSupported ? { automatic: false } : {}),
  };
}

async function launchBrowser() {
  const spawn = childProcess.spawn;
  childProcess.spawn = (command, args, options) => spawn(command, args, { ...options, windowsHide: true });
  require('node:module').syncBuiltinESMExports();
  const localModule = join(__dirname, '../node_modules/puppeteer-core');
  const puppeteer = require(process.env.LINGER_PUPPETEER_MODULE ||
    (existsSync(localModule) ? localModule : '/tmp/linger-mobile-probe/node_modules/puppeteer-core'));
  return puppeteer.launch({
    executablePath: process.env.LINGER_TEST_CHROME || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
    headless: true,
    protocolTimeout: 10000,
    timeout: Number(process.env.LINGER_BROWSER_START_TIMEOUT || 10000),
    dumpio: process.env.LINGER_BROWSER_DUMPIO === "1",
  });
}

async function openFixture({
  automaticClaude = false, discoverCurrent = false, layoutFixture = false,
  quotaFixture = false, providerQuotaFixture = false, nativeQuotaFixture = false, quotaDelays = new Map(), deferPhone = false,
} = {}) {
  const states = new Map(clients.map(([id]) => [id, fixtureAccounts(id, id === 'chatgpt' || (id === 'claude' && automaticClaude))]));
  if (quotaFixture) {
    const state = states.get('chatgpt');
    state.accountQuotaSupported = true;
    const now = Date.now();
    state.accounts[0].quota = { status: 'observed', checkedAt: now,
      primary: { remainingPercent: 100, durationSeconds: 18000, resetsAt: Math.floor(now/1000)+3600 },
      secondary: { remainingPercent: 0, durationSeconds: 604800, resetsAt: Math.floor(now/1000)+86400 } };
    state.accounts[1].quota = { status: 'unknown' };
    state.accounts[2].quota = { status: 'observed', checkedAt: now-360000,
      primary: { remainingPercent: 22, durationSeconds: 18000, resetsAt: Math.floor(now/1000)-10 } };
  }
  if (providerQuotaFixture) {
    for (const id of ['grok', 'antigravity', 'cursor']) {
      const state = states.get(id);
      state.accountQuotaSupported = true;
      state.accounts.forEach(account => { account.quota = { status: 'unknown' }; });
    }
  }
  const requests = [];
  const reject = new Set();
  const foreign = new Set();
  const bound = new Map();
  const detectionDelays = new Map();
  const browser = await launchBrowser();
  const server = createServer(async (req, res) => {
    try {
      const url = new URL(req.url, 'http://127.0.0.1');
      if (url.pathname === '/desktop' || url.pathname === '/phone') {
        const desktop = url.pathname === '/desktop';
        return res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' }).end(`<!doctype html>
<html lang="zh-CN"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<link rel="stylesheet" href="/linger-client-accounts.css"><title>Linger account acceptance</title>
${layoutFixture ? '<style>.fixture-account-scroll{height:290px;width:min(100%,260px);overflow:auto;} .fixture-account-scroll main{padding:0 6px;}</style><div class="fixture-account-scroll ' + (desktop ? 'linger-ui-drawer__body' : 'account-sheet-body') + '">' : ''}
<main class="linger-client-accounts-page"></main>${layoutFixture ? '</div>' : ''}<script src="/linger-client-accounts.js"></script>
${layoutFixture ? '<script>const fixtureTimer = window.setTimeout; window.setTimeout = (fn, delay, ...args) => fixtureTimer(fn, delay === 12000 ? 300 : delay, ...args);</script>' : ''}
<script>
window.lingerClientAccounts.mountManagement(document.querySelector('main'), async command => {
  const response = await fetch('/accounts?surface=${desktop ? 'desktop' : 'phone'}', {
    method: 'POST', body: JSON.stringify(command)
  });
  const result = await response.json();
  if (!response.ok) throw new Error(result.error);
  return result;
}, ${desktop});
</script></html>`);
      }
      if (url.pathname === '/linger-client-accounts.js' || url.pathname === '/linger-client-accounts.css') {
        const type = url.pathname.endsWith('.css') ? 'text/css' : 'text/javascript';
        const source = await readFile(join(assets, url.pathname.slice(1)));
        return res.writeHead(200, { 'Content-Type': type }).end(source);
      }
      if (url.pathname !== '/accounts') return res.writeHead(404).end();
      let body = '';
      for await (const chunk of req) body += chunk;
      const command = JSON.parse(body);
      const surface = url.searchParams.get('surface');
      const clientId = command.clientId ?? 'chatgpt';
      requests.push({ surface, clientId, command });
      const state = states.get(clientId);
      const json = (status, data) => res.writeHead(status, { 'Content-Type': 'application/json' }).end(JSON.stringify(data));
      if (!state) return json(400, { error: '未知测试客户端' });
      if (command.action === 'list') return json(200, foreign.has(clientId) ? states.get('chatgpt') : {
        ...state, ...(discoverCurrent && surface === 'desktop' ? { currentDetection: true } : {}),
        ...(nativeQuotaFixture && ['grok','cursor'].includes(clientId) ? { currentQuotaSupported: true } : {}),
      });
      if (command.action === 'loginStatus') return json(200, { state: 'idle' });
      if (command.revision !== state.revision) return json(409, { error: '账号列表已改变，请刷新' });
      if ((quotaFixture && clientId === 'chatgpt' || providerQuotaFixture && ['grok','antigravity','cursor'].includes(clientId)) && command.action === 'refreshQuota') {
        const account = state.accounts.find(row => row.id === command.id);
        if (!account || Object.keys(command).some(key => !['action','clientId','id','revision'].includes(key))) return json(400, {error:'无效额度读取'});
        const now = Date.now();
        const quota = reject.has(clientId) ? { status: 'unavailable', checkedAt: now } : {
          status: 'observed', checkedAt: now,
          primary: { remainingPercent: 63, durationSeconds: 18000, resetsAt: Math.floor(now / 1000) + 3600 },
          secondary: { remainingPercent: 49, durationSeconds: 604800, resetsAt: Math.floor(now / 1000) + 86400 },
        };
        if (providerQuotaFixture && clientId !== 'chatgpt') {
          if (clientId === 'cursor') {
            Object.assign(quota, { status: 'unavailable', reason: 'Grok Build 与旧 Cursor 套餐独立；请在官方 Usage 查看' });
            delete quota.primary; delete quota.secondary;
          } else if (quota.status === 'observed') {
            quota.windows = [{ label: clientId + ' fixture pool', remainingPercent: 73, resetsAt: Math.floor(now/1000)+3600 }];
            delete quota.primary; delete quota.secondary;
          }
        }
        // A response can arrive after the host or the displayed client has changed.
        const response = structuredClone(state);
        response.accounts.find(row => row.id === command.id).quota = quota;
        const delay = quotaDelays.get(command.id);
        if (delay) await delay;
        if (state.revision === command.revision) account.quota = quota;
        return json(200, response);
      }

      if (nativeQuotaFixture && command.action === 'readCurrentQuota' &&
          ['grok','cursor'].includes(clientId)) {
        if (Object.keys(command).some(key => !['action','clientId','revision'].includes(key))) {
          return json(400, {error:'无效当前登录额度读取'});
        }
        const delay = detectionDelays.get(clientId);
        if (delay) await delay;
        if (command.revision !== state.revision) return json(409, { error: '账号列表已改变，请刷新' });
        if (state.fixtureDetectionError) return json(409, { error: state.fixtureDetectionError });
        if (state.fixtureDetectionStatus === 'unavailable') {
          return json(200, { clientId, status: 'unavailable', message: '尚未核验本机账号', revision: state.revision });
        }
        return json(200, { clientId: state.fixtureCurrentClientId || clientId, status: 'observedOnly',
          label: state.fixtureCurrentLabel, message: '电脑原生登录共享周额度，只读展示',
          currentQuota: state.fixtureCurrentQuota, revision: state.revision });
      }
      if (discoverCurrent && surface === 'desktop' && command.action === 'detectCurrent') {
        const delay = detectionDelays.get(clientId);
        if (delay) await delay;
        if (command.revision !== state.revision) return json(409, { error: '账号列表已改变，请刷新' });
        if (state.fixtureDetectionError) return json(409, { error: state.fixtureDetectionError });
        const currentId = state.fixtureCurrentId || 'D';
        const label = state.fixtureCurrentLabel || `${clientId} fixture ${currentId}`;
        if (state.fixtureDetectionStatus === 'unavailable') {
          return json(200, { status: 'unavailable', message: '尚未核验本机账号', revision: state.revision });
        }
        if (state.fixtureDetectionStatus === 'observedOnly') {
          return json(200, { status: 'observedOnly', label, message: state.fixtureDetectionMessage || '此配置已登记其他账号，仅显示当前登录',
            ...(state.fixtureCurrentQuota ? { currentQuota: state.fixtureCurrentQuota } : {}), revision: state.revision });
        }
        return json(200, state.accounts.some(row => row.id === currentId)
          ? { status: 'registered', currentId, label, revision: state.revision }
          : { status: state.fixtureDetectionStatus === 'ignored' ? 'ignored' : state.automatic ? 'confirmBackup' : 'available',
            candidateId: clientId + ':' + currentId, label, revision: state.revision });
      } else if (discoverCurrent && surface === 'desktop' && command.action === 'registerCurrent') {
        const currentId = state.fixtureCurrentId || 'D';
        if (command.candidateId !== clientId + ':' + currentId || state.accounts.some(row => row.id === currentId) ||
            ((state.automatic || state.fixtureDetectionStatus === 'ignored') && !command.confirmed) ||
            ['unavailable', 'observedOnly'].includes(state.fixtureDetectionStatus)) {
          return json(400, { error: '无效的候选账号' });
        }
        const label = `${clientId} fixture ${currentId}`;
        state.accounts.push({ id: currentId, label });
        if (clientId === 'chatgpt') state.desktopAccount = { id: currentId, label };
        state.revision++;
        return json(200, { status: 'added', currentId, label, revision: state.revision });
      } else if (command.action === 'alignDesktop' && clientId === 'chatgpt' && state.assistedAlignment &&
        state.accounts.some(account => account.id === command.id)) {
        if (state.desktopAccount?.id !== command.id) return json(409, { error: '桌面端登录尚未切换到目标账号，未修改静默默认。' });
        state.silentDefaultId = command.id;
        state.activeId = command.id;
        state.note = '后续新静默会话默认使用目标账号（已有会话不变）';
        if (state.fixtureAlignmentLost) {
          state.desktopAccount = null;
          state.revision++;
          return json(200, { ...state, alignmentVerified: false, note: '桌面端登录已变化，无法确认两者一致，请重新检查。' });
        }
      } else if (command.action === 'select' && state.accounts.some(account => account.id === command.id)) {
        if (reject.has(clientId)) return json(409, { error: '执行进程身份与目标账号不一致' });
        state.activeId = command.id;
        if (state.assistedAlignment) state.silentDefaultId = command.id;
      } else if (command.action === 'auto' && state.capabilities.automatic && typeof command.enabled === 'boolean') {
        state.automatic = command.enabled;
      } else if (command.action === 'reorder' && state.capabilities.reorder && Array.isArray(command.ids)) {
        const accounts = [state.activeId, ...command.ids].map(id => state.accounts.find(account => account.id === id));
        if (accounts.length !== state.accounts.length || accounts.some(account => !account) ||
          new Set(accounts).size !== state.accounts.length) return json(400, { error: '无效的备用顺序' });
        state.accounts = accounts;
      } else if (command.action === 'remove' && state.accounts.some(account => account.id === command.id)) {
        const entry = bound.get(`${clientId}:${command.id}`);
        const live = entry?.live || 0;
        const deleted = entry?.deleted || 0;
        if (entry?.running) return json(409, { error: '仍有 1 个关联会话正在执行或投递中，请先停止或等待完成后再删除此账号' });
        if ((live > 0 || deleted > 0) && command.confirmUnbind !== true) {
          return json(409, { error: '已有会话绑定此账号，确认后可解绑并删除' });
        }
        if (command.expectedLive != null && live > command.expectedLive) {
          return json(409, { error: '关联会话数量已变化，请刷新并重新确认后再删除' });
        }
        if (command.expectedDeleted != null && deleted > command.expectedDeleted) {
          return json(409, { error: '关联会话数量已变化，请刷新并重新确认后再删除' });
        }
        bound.delete(`${clientId}:${command.id}`);
        const wasActive = state.activeId === command.id;
        if (wasActive) state.activeId = null;
        state.accounts = state.accounts.filter(account => account.id !== command.id);
        if (state.automatic && state.accounts.length < 2) {
          state.automatic = false;
          state.note = state.accounts.length ? '已移除账号，仅剩一个客户端账号，自动切换已关闭' : '已移除账号，自动切换已关闭';
        } else if (wasActive) {
          state.note = '已移除默认账号登记，请按需重新选择';
        } else {
          state.note = '已移除客户端账号登记';
        }
        if (live > 0 || deleted > 0) {
          const parts = [];
          if (live > 0) parts.push(`${live} 个活跃会话`);
          if (deleted > 0) parts.push(`${deleted} 个回收站会话`);
          state.note += `（已解除 ${parts.join('、')} 绑定）`;
        }
      } else {
        return json(400, { error: '无效的测试账号操作' });
      }
      state.revision++;
      return json(200, state);
    } catch (error) {
      if (!res.headersSent) res.writeHead(500, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ error: error.message }));
    }
  });
  try {
    await new Promise((resolve, reject) => {
      server.once('error', reject);
      server.listen(0, '127.0.0.1', resolve);
    });
    const origin = `http://127.0.0.1:${server.address().port}`;
    const desktop = await browser.newPage();
    const phone = await browser.newPage();
    await desktop.setViewport({ width: 1040, height: 760 });
    await phone.setViewport({ width: 393, height: 852, isMobile: true, hasTouch: true });
    async function visit(surface, page) {
      page.setDefaultTimeout(4000);
      await page.bringToFront();
      await page.goto(`${origin}/${surface}`, { waitUntil: 'domcontentloaded' });
      await ready(page);
    }
    await visit('desktop', desktop);
    const openPhone = () => visit('phone', phone);
    if (!deferPhone) await openPhone();
    return { browser, desktop, phone, states, requests, reject, foreign, bound, detectionDelays, openPhone, close };
  } catch (error) {
    await close();
    throw error;
  }

  async function close() {
    try {
      await browser.close();
    } finally {
      server.closeAllConnections();
      await new Promise(resolve => server.close(resolve));
    }
  }
}

const ready = page => page.waitForSelector(`${scope}[aria-busy=false]`);
const current = page => page.evaluate(() => document.querySelector('[data-current] strong')?.textContent ?? null);
const feedback = page => page.$eval(`${scope} [role=status]`, element => element.textContent);
const visible = (page, selector) => page.evaluate(selector => {
  const element = document.querySelector(selector);
  return Boolean(element?.getClientRects().length);
}, selector);

async function click(page, selector) {
  await page.bringToFront();
  await page.click(`${scope} ${selector}`);
  await ready(page);
}

async function openPicker(page, name) {
  await page.bringToFront();
  await page.click(`${scope} .linger-account-picker-trigger`);
  const items = await page.$$(`${scope} [role=menuitemradio]`);
  for (const element of items) {
    const item = await element.evaluate(button => ({ name: button.textContent.trim(),
      disabled: button.disabled || button.getAttribute('aria-disabled') === 'true' }));
    if (item.name === name) return { element, disabled: item.disabled };
  }
  return null;
}

module.exports = { clients, openFixture, openPicker, current, feedback, visible, click, ready };
