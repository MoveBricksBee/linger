'use strict';

const childProcess = require('node:child_process');
const { readFile } = require('node:fs/promises');
const { createServer } = require('node:http');
const { join } = require('node:path');

const clients = [
  ['chatgpt', 'ChatGPT'],
  ['claude', 'Claude Code'],
  ['grok', 'Grok CLI'],
  ['kiro', 'Kiro CLI'],
  ['cursor', 'Cursor'],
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
    capabilities: { manual: true, automatic: automaticSupported, reorder: automaticSupported, register: true },
    ...(automaticSupported ? { automatic: false } : {}),
  };
}

async function launchBrowser() {
  const spawn = childProcess.spawn;
  childProcess.spawn = (command, args, options) => spawn(command, args, { ...options, windowsHide: true });
  require('node:module').syncBuiltinESMExports();
  const puppeteer = require(process.env.LINGER_PUPPETEER_MODULE ||
    '/tmp/linger-mobile-probe/node_modules/puppeteer-core');
  return puppeteer.launch({
    executablePath: process.env.LINGER_TEST_CHROME || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
    headless: true,
    protocolTimeout: 10000,
    timeout: 10000,
  });
}

async function openFixture({ automaticClaude = false, discoverCurrent = false, layoutFixture = false } = {}) {
  const states = new Map(clients.map(([id]) => [id, fixtureAccounts(id, id === 'chatgpt' || (id === 'claude' && automaticClaude))]));
  const requests = [];
  const reject = new Set();
  const foreign = new Set();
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
      });
      if (command.action === 'loginStatus') return json(200, { state: 'idle' });
      if (command.revision !== state.revision) return json(409, { error: '账号列表已改变，请刷新' });
      if (discoverCurrent && surface === 'desktop' && command.action === 'detectCurrent') {
        const delay = detectionDelays.get(clientId);
        if (delay) await delay;
        if (command.revision !== state.revision) return json(409, { error: '账号列表已改变，请刷新' });
        if (state.fixtureDetectionError) return json(409, { error: state.fixtureDetectionError });
        const label = `${clientId} fixture D`;
        return json(200, state.accounts.some(row => row.id === 'D')
          ? { status: 'registered', currentId: 'D', label, revision: state.revision }
          : { status: state.automatic ? 'confirmBackup' : 'available', candidateId: clientId,
            label, revision: state.revision });
      } else if (discoverCurrent && surface === 'desktop' && command.action === 'registerCurrent') {
        if (command.candidateId !== clientId || (state.automatic && !command.confirmed)) {
          return json(400, { error: '无效的候选账号' });
        }
        const label = `${clientId} fixture D`;
        state.accounts.push({ id: 'D', label });
        if (clientId === 'chatgpt') state.desktopAccount = { id: 'D', label };
        state.revision++;
        return json(200, { status: 'added', currentId: 'D', label, revision: state.revision });
      } else if (command.action === 'select' && state.accounts.some(account => account.id === command.id)) {
        if (reject.has(clientId)) return json(409, { error: '执行进程身份与目标账号不一致' });
        state.activeId = command.id;
      } else if (command.action === 'auto' && state.capabilities.automatic && typeof command.enabled === 'boolean') {
        state.automatic = command.enabled;
      } else if (command.action === 'reorder' && state.capabilities.reorder && Array.isArray(command.ids)) {
        const accounts = [state.activeId, ...command.ids].map(id => state.accounts.find(account => account.id === id));
        if (accounts.length !== state.accounts.length || accounts.some(account => !account) ||
          new Set(accounts).size !== state.accounts.length) return json(400, { error: '无效的备用顺序' });
        state.accounts = accounts;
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
    for (const [surface, page] of [['desktop', desktop], ['phone', phone]]) {
      page.setDefaultTimeout(4000);
      await page.bringToFront();
      await page.goto(`${origin}/${surface}`, { waitUntil: 'domcontentloaded' });
      await ready(page);
    }
    return { browser, desktop, phone, states, requests, reject, foreign, detectionDelays, close };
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
