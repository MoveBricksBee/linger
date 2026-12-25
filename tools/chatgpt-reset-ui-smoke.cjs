// Desktop quota and the real phone page in separate browser viewports.
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const { randomUUID } = require('node:crypto');
const childProcess = require('node:child_process');
const spawn = childProcess.spawn;
childProcess.spawn = (command, args, options) => spawn(command, args, { ...options, windowsHide: true });
require('node:module').syncBuiltinESMExports();

const root = path.join(__dirname, '..');
const desktopRoot = path.join(root, 'frontend');
const assetsPath = path.join(desktopRoot, 'assets');
const puppeteer = require(process.env.LINGER_PUPPETEER_MODULE ||
  path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const cards = ['fixture-card-111111', 'fixture-card-222222'].map((id, i) => ({
  id, title: 'Full reset', resetType: 'codexRateLimits', status: 'available',
  expiresAt: Math.floor(Date.now() / 1000) + (i + 2) * 86400,
}));
const updatedAt = Date.now();
const a = {
  accountId: 'account-a', email: 'account-a@example.invalid', plan: 'plus',
  authMode: 'chatgpt', resetAccountTag: 'same-user', resetRevision: 'revision-1', updatedAt,
  rateLimitResetCredits: { availableCount: 2, credits: cards },
  primary: { usedPercent: 92, windowDurationMins: 10080, resetsAt: Math.floor(updatedAt / 1000) + 86400 },
  secondary: { usedPercent: 33, windowDurationMins: 300, resetsAt: Math.floor(updatedAt / 1000) + 3600 },
};
const captureDir = process.env.LINGER_RESET_DIALOG_CAPTURE;
const quotaCaptureDir = process.env.LINGER_QUOTA_PANEL_CAPTURE;
const accountSwitch = process.argv.includes('--client-accounts');
const grokCurrentQuota = process.argv.includes('--grok-current-quota');

async function capture(page, filename, output = captureDir, selector = '.linger-reset-dialog[open]') {
  if (!output) return;
  fs.mkdirSync(output, { recursive: true });
  await page.evaluate(async selector => {
    const surface = document.querySelector(selector);
    await document.fonts.ready;
    await Promise.allSettled(surface.getAnimations({ subtree: true }).filter(animation => animation.effect.getTiming().iterations !== Infinity)
      .map(animation => animation.finished));
  }, selector);
  await page.screenshot({ path: path.join(output, filename), captureBeyondViewport: false });
}

async function assertMatchingFontSizes(page, pairs) {
  const measured = await page.evaluate(pairs => pairs.map(pair => pair.map(selector =>
    getComputedStyle(document.querySelector(selector)).fontSize)), pairs);
  measured.forEach(([actual, reference], index) => {
    assert.equal(actual, reference, pairs[index].join(' should match '));
  });
}

async function textContrast(selectors) {
  const nodes = selectors.map(selector => document.querySelector(selector));
  // Theme changes can still be transitioning the button foreground and background.
  await Promise.allSettled(nodes.flatMap(node => node.getAnimations())
    .filter(animation => animation.effect.getTiming().iterations !== Infinity)
    .map(animation => animation.finished));
  const canvas = document.createElement('canvas');
  canvas.width = canvas.height = 1;
  const pixel = canvas.getContext('2d', { willReadFrequently: true });
  function luminance() {
    const rgb = [...pixel.getImageData(0, 0, 1, 1).data].slice(0, 3).map(channel => {
      const value = channel / 255;
      return value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
    });
    return rgb[0] * .2126 + rgb[1] * .7152 + rgb[2] * .0722;
  }
  function paint(color) {
    pixel.fillStyle = color;
    pixel.fillRect(0, 0, 1, 1);
  }
  return nodes.map(node => {
    const backgrounds = [];
    for (let layer = node; layer; layer = layer.parentElement) {
      backgrounds.push(getComputedStyle(layer).backgroundColor);
    }
    paint('#fff');
    backgrounds.reverse().forEach(paint);
    const background = luminance();
    paint(getComputedStyle(node).color);
    const foreground = luminance();
    return (Math.max(foreground, background) + .05) / (Math.min(foreground, background) + .05);
  });
}

const quotaText = ['.linger-usage-title strong', '.linger-usage-account', '.linger-usage-plan',
  '.linger-usage-window-details', '.linger-usage-meta',
  '.linger-usage-window:first-child .linger-usage-amount strong',
  '.linger-usage-window + .linger-usage-window .linger-usage-amount strong',
  '.linger-reset-heading > span', '.linger-reset-card strong', '.linger-reset-card > span',
  '.linger-reset-row button:enabled', '.linger-reset-footer button', '.linger-reset-footer a',
  '.linger-client-accounts-entry'];

async function lowContrast(page, appearance, selectors) {
  const ratios = await page.evaluate(textContrast, selectors);
  return ratios.flatMap((ratio, index) => ratio >= 4.5 ? [] :
    [`${appearance} ${selectors[index]}: ${ratio.toFixed(2)}`]);
}

async function main() {
  const { phoneSourceFiles } = await import('../relay/phone-shell.mjs');
  const files = phoneSourceFiles();
  const state = structuredClone(a);
  const uploads = [];
  const drafts = new Map();
  const streams = new Set();
  let latest = null;
  let statusReads = 0;
  let firstStatus = 'queued';
  let rejectPrepare = false;
  let pausePrepare = null;
  let finishConfirm = null;
  const registry = { accounts: [], activeId: null, revision: 0, automatic: false, note: '' };
  const claudeAccounts = { clientId: 'claude', accounts: [], activeId: null, revision: 0, note: '' };
  let desktopLogin = { id: 'outside', label: 'Desktop account' };
  function accountView() {
    const match = registry.accounts.find(row => row.id === desktopLogin?.id);
    return { ...registry, activeId: registry.activeId ?? match?.id ?? null, silentDefaultId: registry.activeId,
      desktopAccount: desktopLogin && { id: match?.id ?? null, label: desktopLogin.label } };
  }
  let loginState = 'idle';
  let loginOutcome;
  let desktopUnavailable = false;
  let dropAccountReply;
  let nativeQuotaSupported = true;
  const nativeQuotaRequests = [];
  function clientAccounts(request, desktop) {
    if (grokCurrentQuota && ['grok', 'cursor'].includes(request.clientId)) {
      const clientId = request.clientId;
      if (request.action === 'list') return {
        clientId, revision: 0, accounts: [], activeId: null, automatic: false,
        capabilities: { manual: true, register: true, remove: true, automatic: false, reorder: false },
        ...(nativeQuotaSupported ? {currentQuotaSupported:true} : {}),
      };
      assert.equal(desktop, false);
      assert.equal(request.action, 'readCurrentQuota');
      assert.deepEqual(Object.keys(request).sort(), ['action','clientId','revision']);
      assert.equal(request.revision, 0);
      assert.equal(nativeQuotaSupported, true);
      nativeQuotaRequests.push(request);
      return { clientId, revision: 0, status: 'observedOnly', label: 'verified@example.invalid',
        message: '核验配对电脑当前原生登录；额度仅展示',
        currentQuota: { status:'observed', checkedAt:Date.now(), windows:[{
          label:'共享周额度',remainingPercent:73.5,durationSeconds:604800,resetsAt:Math.floor(Date.now()/1000)+3600,
        }],note:'Grok Build 与 Grok CLI 共用首方模型周额度；只读展示，不参与账号切换。' }
      };
    }
    if (request.clientId === 'claude') {
      if (request.action === 'list') return claudeAccounts;
      if (request.action === 'loginStatus' && desktop) return { state: 'idle' };
      assert.equal(request.revision, claudeAccounts.revision, '账号列表已改变，请刷新后重试');
      if (request.action === 'register' && desktop) {
        const letter = { 'fixture-claude-a': 'A', 'fixture-claude-b': 'B' }[request.path];
        assert.ok(letter);
        claudeAccounts.accounts.push({ id: 'claude-' + letter, label: 'Claude ' + letter });
        claudeAccounts.note = '已添加 Claude Code 账号';
      } else if (request.action === 'select') {
        assert.ok(claudeAccounts.accounts.some(row => row.id === request.id));
        claudeAccounts.activeId = request.id;
        claudeAccounts.note = '已切换至 ' + request.id;
      } else throw Error('Unexpected Claude account operation');
      claudeAccounts.revision++;
      return claudeAccounts;
    }
    assert.ok(request.clientId === undefined || request.clientId === 'chatgpt');
    if (request.action === 'list') return accountView();
    if (request.action === 'loginStatus' && desktop) {
      if (loginState === 'pending' && loginOutcome) {
        loginState = loginOutcome;
        if (loginState === 'complete') {
          registry.accounts.push({ id: 'a', label: 'Account A' });
          registry.revision++;
        }
      }
      return loginState === 'failed' ? { state: 'failed', error: '测试登录失败' } : { state: loginState };
    }
    assert.equal(request.revision, registry.revision, '账号列表已改变，请刷新后重试');
    if (request.action === 'login' && desktop) {
      loginState = 'pending';
      loginOutcome = undefined;
      return { ok: true }; // Older hosts acknowledged login without a state.
    }
    if (request.action === 'register' && desktop) {
      assert.ok(['fixture-profile', 'fixture-profile-c'].includes(request.path));
      const isThird = request.path.endsWith('-c');
      registry.accounts.push({ id: isThird ? 'c' : 'b', label: isThird ? 'Account C' : 'Account B' });
    } else if (request.action === 'select') {
      const account = registry.accounts.find(row => row.id === request.id);
      assert.ok(account);
      registry.activeId = request.id;
      registry.note = '已切换至 ' + account.label;
    } else if (request.action === 'auto') {
      registry.automatic = request.enabled;
    } else if (request.action === 'reorder') {
      const activeId = accountView().activeId;
      const inactive = registry.accounts.filter(account => account.id !== activeId);
      assert.deepEqual([...request.ids].sort(), inactive.map(account => account.id).sort());
      const reordered = request.ids.map(id => inactive.find(account => account.id === id));
      registry.accounts = registry.accounts.map(account => account.id === activeId ? account : reordered.shift());
      registry.note = '已保存备用账号顺序';
    } else throw Error('Unexpected account operation');
    registry.revision++;
    return accountView();
  }

  function frame() {
    return { sessions: [], activeSession: null, accountQuota: accountSwitch ? null : { chatgpt: state },
      waitSnapshot: { sessionRuntimeStatuses: {} }, updatedAt: Date.now(), ts: Date.now(),
      outbox: [], outboxCounts: {}, composerLive: {}, bridgeConnected: true, cdpConnected: true };
  }

  function pushPhone() {
    for (const stream of streams) stream.write('event: state\ndata: ' + JSON.stringify(frame()) + '\n\n');
  }

  async function api(action, body) {
    if (action === 'status') {
      statusReads++;
      return { receipt: body.requestId ? drafts.get(body.requestId) : latest,
        blocked: ['queued', 'unknown'].includes(latest?.status),
        usedCreditIds: latest?.status === 'redeemed' ? [latest.credit.id] : [] };
    }
    if (action === 'prepare') {
      if (pausePrepare) await pausePrepare;
      if (rejectPrepare) throw Error('暂时无法核对重置卡');
      const credit = state.rateLimitResetCredits.credits.find(row => row.id === body.creditId);
      assert.ok(credit);
      assert.equal(body.revision, state.resetRevision);
      const draft = { status: 'prepared', credit, requestId: randomUUID(), displayName: state.email,
        windows: [{ durationMinutes: 10080 }] };
      drafts.set(draft.requestId, draft);
      return draft;
    }
    if (action === 'cancel') {
      const draft = drafts.get(body.requestId);
      draft.status = 'cancelled';
      return draft;
    }
    if (action === 'confirm' || action === 'retry') {
      assert.deepEqual(Object.keys(body), ['requestId']);
      latest = drafts.get(body.requestId);
      uploads.push({ action, requestId: body.requestId, credit: latest.credit.id });
      latest.status = action === 'confirm' ? firstStatus : 'queued';
      if (finishConfirm) await finishConfirm;
      return latest;
    }
    if (action === 'refresh') return { refreshing: true };
    throw Error(action);
  }

  const server = http.createServer(async (req, res) => {
    const url = new URL(req.url, 'http://localhost');
    const route = url.pathname;
    const json = (value, status = 200) => {
      res.writeHead(status, { 'Content-Type': 'application/json' }).end(JSON.stringify(value));
    };
    try {
      if (route === '/desktop') {
        return res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' }).end(
          '<!doctype html><body><div class="linger-ui-titlebar"><div class="linger-client-quota"></div></div>' +
          '<link rel="stylesheet" href="/desktop-assets/linger-quota.css">' +
          '<link rel="stylesheet" href="/desktop-assets/linger-chatgpt-reset.css">' +
          '<link rel="stylesheet" href="/desktop-assets/linger-client-accounts.css">' +
          '<script src="/desktop-assets/linger-client-accounts.js"></script>' +
          '<script src="/desktop-assets/linger-chatgpt-reset.js"></script>' +
          '<script src="/desktop-assets/linger-quota.js"></script>');
      }
      if (route === '/api/connection') {
        return json({ ok: true, workspaceId: 'fixture-workspace', userId: 'fixture-linger',
          generation: 1, capabilities: ['workspace-guard-v1'] });
      }
      if (route === '/api/events') {
        res.writeHead(200, { 'Content-Type': 'text/event-stream', 'Cache-Control': 'no-cache' });
        streams.add(res);
        res.on('close', () => streams.delete(res));
        return pushPhone();
      }
      if (route === '/api/state' || route === '/api/view') return json(frame());
      if (route === '/api/client-accounts' || route === '/desktop-accounts') {
        assert.equal(req.method, 'POST');
        const desktop = route === '/desktop-accounts';
        if (!desktop) assert.equal(url.searchParams.get('k'), 'fixture');
        let raw = '';
        for await (const part of req) raw += part;
        const request = JSON.parse(raw);
        if (desktop && desktopUnavailable && request.action === 'list') return json({ error: 'offline' }, 503);
        const updated = clientAccounts(request, desktop);
        if (dropAccountReply === request.action) {
          dropAccountReply = undefined;
          // Start the response before dropping its body so the browser cannot replay the POST.
          res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': 64, Connection: 'close' });
          res.end('{"accounts":');
          return;
        }
        return json(updated);
      }
      if (route.startsWith('/api/chatgpt/reset-credits/') || route === '/desktop-ipc') {
        const tail = route.split('/').slice(4);
        let body = '';
        for await (const part of req) body += part;
        if (route === '/desktop-ipc') {
          const data = JSON.parse(body);
          const { action, ...args } = data;
          return json(await api(action, args));
        }
        assert.equal(url.searchParams.get('k'), 'fixture');
        const action = tail[0] === 'consume' ? 'confirm' : tail[0] === 'requests' ? 'status' : tail[0];
        return json(await api(action, body ? JSON.parse(body) : { requestId: tail[1] }),
          waitingMethods.has(action) ? 202 : 200);
      }
      if (route.startsWith('/api/')) return json({ ok: true });
      if (route === '/manifest.webmanifest') return json({ name: 'Linger fixture', start_url: '/' });
      const file = route === '/desktop-settings' ? path.join(desktopRoot, 'index.html')
        : route.startsWith('/assets/') ? path.join(assetsPath, route.slice('/assets/'.length))
        : route.startsWith('/desktop-assets/') ? path.join(assetsPath, path.basename(route))
        : files.get(route === '/' ? '/index.html' : route);
      if (!file || !fs.existsSync(file) || !fs.statSync(file).isFile()) return res.writeHead(404).end();
      const type = file.endsWith('.js') ? 'text/javascript' : file.endsWith('.css') ? 'text/css' :
        file.endsWith('.html') ? 'text/html' : file.endsWith('.svg') ? 'image/svg+xml' :
        file.endsWith('.woff2') ? 'font/woff2' : 'application/octet-stream';
      res.writeHead(200, { 'Content-Type': type + '; charset=utf-8' }).end(fs.readFileSync(file));
    } catch (error) {
      json({ error: String(error) }, 500);
    }
  });
  const waitingMethods = new Set(['confirm', 'retry']);
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const origin = 'http://127.0.0.1:' + server.address().port;
  let browser;
  let desktop;
  let phone;
  let settings;
  const errors = [];
  const phoneRequests = [];
  const consoleErrors = [];
  const dialog = 'dialog.linger-reset-dialog[open]';
  const panel = '.linger-chatgpt-usage-popover';
  const second = '.linger-reset-section [data-reset-focus="fixture-card-222222"]';
  try {
    const browserPath = process.env.LINGER_BROWSER_PATH || 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe';
    browser = await puppeteer.launch({ executablePath: browserPath, headless: true });
    desktop = await browser.newPage();
    phone = await browser.newPage();
    phone.on('response', response => {
      const route = new URL(response.url()).pathname;
      if (route.startsWith('/api/')) phoneRequests.push([route, response.status()]);
    });
    phone.on('console', message => {
      if (message.type() === 'error') consoleErrors.push(message.text());
    });
    for (const page of [desktop, phone]) page.on('pageerror', error => errors.push(error.message));
    const settingsSource = accountSwitch ? fs.readFileSync(path.join(__dirname, 'settings-smoke.cjs'), 'utf8') : '';
    const defaultResponses = accountSwitch ? new Function(
      settingsSource.slice(settingsSource.indexOf('const settingsJson ='), settingsSource.indexOf('const stubJs =')) +
      '\nreturn responses;')() : {};
    if (accountSwitch) defaultResponses.mobile_account_list = {
      revision: 1, activeAccountId: 'linger-profile', recoveryRequired: false, accounts: [
        { id: 'linger-profile', userId: 'linger-user', email: 'linger-profile@example.invalid', status: 'saved', lastUsedAt: 1 },
      ],
    };
    const installDesktopBridge = page => page.evaluateOnNewDocument((snapshot, responses) => {
      window.testQuota = snapshot ? { chatgpt: snapshot } : {};
      localStorage.setItem('linger:client-engine', 'chatgpt');
      let nextId = 1;
      window.__TAURI_INTERNALS__ = {
        async invoke(cmd, args) {
          if (cmd === 'linger_account_quota') return window.testQuota;
          if (cmd === 'linger_client_accounts') {
            const res = await fetch('/desktop-accounts', { method: 'POST', body: JSON.stringify(args.request) });
            const data = await res.json();
            if (!res.ok) throw Error(data.error);
            return data;
          }
          if (cmd === 'linger_chatgpt_reset_credit') {
            const res = await fetch('/desktop-ipc', { method: 'POST', body: JSON.stringify(args.payload) });
            const data = await res.json();
            if (!res.ok) throw Error(data.error);
            return data;
          }
          return structuredClone(responses[cmd] ?? null);
        },
        transformCallback(callback) {
          const id = nextId++;
          window['_cb' + id] = callback;
          return id;
        },
        metadata: { currentWindow: { label: 'linger-authorized-main' }, currentWebview: { label: 'linger-authorized-main' } },
        plugins: { path: { sep: '\\', delimiter: ';' } },
      };
    }, accountSwitch ? null : a, defaultResponses);
    await installDesktopBridge(desktop);
    await phone.setViewport({ width: 320, height: 730, isMobile: true, hasTouch: true, deviceScaleFactor: 1 });
    await phone.evaluateOnNewDocument(() => localStorage.setItem('linger.mobile.clientEngine.v1', 'chatgpt'));
    await Promise.all([
      desktop.goto(origin + '/desktop', { waitUntil: 'domcontentloaded' }),
      phone.goto(origin + '/#k=fixture', { waitUntil: 'domcontentloaded' }),
    ]);
    await desktop.bringToFront();
    await desktop.waitForSelector('.linger-quota__btn[aria-expanded="false"]');
    if (grokCurrentQuota) {
      // Actual mobile application entry (account menu), real phone shell
      // assets and authenticated fixture HTTP routing; no production calls.
      await phone.bringToFront();
      await phone.waitForSelector('#mobile-account-entry', {visible:true});
      await phone.tap('#mobile-account-entry');
      await phone.waitForSelector('#mobile-account-panel[open] #client-accounts-btn', {visible:true});
      await phone.tap('#client-accounts-btn');
      const view = '#client-accounts-page';
      const pick = async name => {
        await phone.waitForSelector(view + '[aria-busy="false"]');
        await phone.tap(view + ' .linger-account-picker-trigger');
        const buttons = await phone.$$(view + ' [role="menuitemradio"]');
        let found;
        for (const item of buttons) if (await item.evaluate(n=>n.textContent.trim()) === name) { found=item;break; }
        assert.ok(found, name);
        await found.click();
        await phone.waitForSelector(view + '[aria-busy="false"]');
      };
      const quota = view + ' .linger-account-current-quota';
      for (const [clientId, name] of [['grok', 'Grok CLI'],['cursor', 'Grok Build']]) {
        await pick(name);
        await phone.waitForSelector(quota + ' [role="meter"][aria-valuenow="73.5"]', {visible:true});
        assert.match(await phone.$eval(quota, n=>n.innerText), /共享周额度/);
        assert.match(await phone.$eval(quota, n=>n.innerText), /更新于/);
        assert.doesNotMatch(await phone.$eval(quota, n=>n.innerText), /5 小时/);
        assert.equal(nativeQuotaRequests.at(-1).clientId, clientId);
        for (const width of [320,390,430]) {
          await phone.setViewport({width,height:730,isMobile:true,hasTouch:true,deviceScaleFactor:1});
          assert.ok(await phone.$eval(quota, n=>{
            const rect=n.getBoundingClientRect();
            return n.scrollWidth <= n.clientWidth + 1 && rect.left >= 0 && rect.right <= innerWidth + 1;
          }), 'shared quota fits phone width ' + width);
        }
      }
      // A shell may be updated before an older desktop. Missing capability
      // means no quota request, no misleading placeholder and no stale meter.
      const count = nativeQuotaRequests.length;
      await phone.tap('#account-menu-back');
      await phone.waitForSelector(view, {hidden:true});
      nativeQuotaSupported = false;
      await phone.tap('#client-accounts-btn');
      await pick('Grok CLI');
      assert.equal(await phone.$eval(view + ' .linger-account-detection', n=>n.hidden), true);
      assert.equal(nativeQuotaRequests.length, count);
      assert.deepEqual(errors, []);
      console.log('Grok shared quota actual phone shell entry passed (320/390/430px, scoped POST, older desktop graceful degradation); fixture data only');
      return;
    }
    if (process.argv.includes('--quota-warning')) {
      // Reproduce weekly=0% and 5h=100% without touching a real account.
      state.primary.usedPercent = 100;
      state.secondary.usedPercent = 0;
      const updateDesktop = async () => desktop.evaluate(snapshot => {
        window.testQuota.chatgpt = snapshot; window.__lingerUpdateQuota(window.testQuota);
      }, state);
      await updateDesktop();
      await desktop.waitForSelector('.linger-quota__btn .linger-usage-alert-icon');
      assert.equal(await desktop.$eval('.linger-quota__summary', n => n.textContent), '额度受限');
      await desktop.hover('.linger-quota__btn');
      await desktop.waitForSelector(panel + ' .linger-usage-alert', { visible: true });
      async function checkPanel(page) {
        assert.match(await page.$eval(panel + ' .linger-usage-alert-copy', n => n.textContent), /每周额度已耗尽/);
        assert.deepEqual(await page.$$eval(panel + ' [role="meter"]', nodes => nodes.map(n =>
          [n.getAttribute('aria-label'), n.getAttribute('aria-valuenow')])), [['每周剩余额度','0'],['5 小时剩余额度','100']]);
        assert.equal(await page.$eval(panel + ' [data-restricted="true"] [role="meter"]', n => n.getAttribute('aria-valuenow')), '100');
        assert.match(await page.$eval(panel + ' .linger-usage-alert-copy', n => n.textContent), /预计恢复/);
      }
      await checkPanel(desktop);
      if (quotaCaptureDir) await capture(desktop, "desktop-warning.png", quotaCaptureDir, panel);
      await phone.bringToFront();
      await phone.waitForSelector('#engine-more');
      await phone.tap('#engine-more');
      await phone.waitForSelector('#engine-more-menu [data-engine="chatgpt"]', { visible: true });
      await phone.tap('#engine-more-menu [data-engine="chatgpt"]');
      pushPhone();
      await phone.waitForSelector('#quota-bar .quota-icon .linger-usage-alert-icon');
      await phone.tap('#quota-bar .quota-icon');
      await phone.waitForSelector(panel + ' .linger-usage-alert', { visible: true });
      await checkPanel(phone);
      for (const width of [320,390,430]) {
        await phone.setViewport({width,height:730,isMobile:true,hasTouch:true,deviceScaleFactor:1});
        await phone.waitForFunction(selector => {
          const n = document.querySelector(selector), rect = n.getBoundingClientRect();
          return rect.left >= 0 && rect.right <= innerWidth + 1 && n.scrollWidth <= n.clientWidth + 1;
        }, {},panel);
        await checkPanel(phone);
        if (quotaCaptureDir && width === 320) await capture(phone, "phone-warning.png", quotaCaptureDir, panel);
      }
      // When the weekly allowance actually recovers, the warning is removed.
      state.primary.usedPercent = 25;
      await updateDesktop(); pushPhone();
      await desktop.waitForFunction(() => !document.querySelector('.linger-quota__btn .linger-usage-alert-icon'));
      await phone.waitForFunction(() => !document.querySelector('#quota-bar .linger-usage-alert-icon'));
      assert.equal(await desktop.$eval('.linger-quota__summary', n => n.textContent), '剩余 100%');
      assert.equal(await phone.$eval('#quota-bar .quota-summary-value', n => n.textContent), '100%');
      assert.equal(uploads.length, 0);
      assert.deepEqual(errors, []);
      console.log('Quota warning desktop and mobile passed (weekly 0%, 5h 100%, recovery, 320/390/430px); no real calls');
      return;
    }
    if (accountSwitch) {
      const surface = '.linger-client-accounts[open]';
      const automatic = surface + ' input[type="checkbox"]';
      const close = surface + ' header button';
      const importTrigger = ' .linger-account-import-trigger';
      const importForm = ' .linger-account-import[data-open] form';
      const add = surface + ' .linger-account-primary';
      const row = (id) => surface + ' [aria-label="新静默会话默认设为 Account ' + id + '"]';
      async function openAccounts(page, trigger) {
        const activate = selector => page === phone ? page.tap(selector) : page.click(selector);
        await activate(trigger);
        await page.waitForSelector('.linger-client-accounts-entry', { visible: true });
        await activate('.linger-client-accounts-entry');
        await page.waitForSelector(surface + '[aria-busy="false"]', { visible: true });
      }
      async function current(page, label) {
        await page.waitForFunction(label =>
          document.querySelector('.linger-client-accounts .is-current')?.parentElement.querySelector('strong')?.textContent === label,
        {}, label);
      }
      await openAccounts(desktop, '.linger-quota__btn');
      assert.match(await desktop.$eval(surface + ' ul', el => el.textContent), /尚未添加账号/);
      assert.equal(await desktop.$eval(automatic, el => el.disabled), true);
      async function startLogin(dropReply = false) {
        if (dropReply) dropAccountReply = 'login';
        await desktop.click(add);
        await desktop.waitForSelector(surface + '[aria-busy="false"]');
        await desktop.waitForFunction((selector) => document.querySelector(selector)?.disabled &&
          document.querySelector('.linger-client-accounts [role="status"]')?.textContent.includes('浏览器'), { timeout: 8000 }, add);
      }
      await startLogin(true);
      loginOutcome = 'complete';
      await desktop.waitForSelector(row('A') + ':enabled');
      assert.equal(await desktop.$(surface + ' .is-current'), null, 'Adding the first profile must not select it');
      assert.equal(await desktop.$(surface + ' [data-desktop-current]'), null);
      assert.match(await desktop.$eval(surface + ' .linger-account-desktop-status', node => node.textContent), /Desktop account（尚未登记）/);
      const refreshDesktop = async () => {
        await desktop.click(surface + ' .linger-account-refresh');
        await desktop.waitForSelector(surface + '[aria-busy="false"]');
      };
      desktopLogin = { id: 'a', label: 'Account A' };
      await refreshDesktop();
      await current(desktop, 'Account A');
      assert.equal(await desktop.$eval(surface + ' [data-desktop-current] strong', el => el.textContent), 'Account A');
      desktopLogin = null;
      await refreshDesktop();
      assert.equal(await desktop.$(surface + ' .is-current'), null);
      assert.match(await desktop.$eval(surface + ' .linger-account-desktop-status', el => el.textContent), /无法确认/);
      desktopLogin = { id: 'a', label: 'Account A' };
      await refreshDesktop();
      await desktop.waitForSelector(add + ':enabled');
      for (const dropReply of [true, false]) {
        await startLogin(dropReply);
        loginOutcome = 'failed';
        await desktop.waitForFunction(() => document.querySelector('.linger-client-accounts [role="status"]')?.textContent === '测试登录失败');
        await desktop.waitForSelector(add + ':enabled');
      }
      loginState = 'idle';
      await desktop.locator(surface + importTrigger).click();
      await desktop.locator(surface + importForm + ' input').fill('fixture-profile');
      await desktop.keyboard.press('Enter');
      await desktop.waitForSelector(row('B') + ':enabled');
      await desktop.click(row('B'));
      await current(desktop, 'Account B');
      assert.equal(await desktop.$eval(surface + ' [data-desktop-current] strong', el => el.textContent), 'Account A');
      assert.equal(await desktop.$eval(surface + ' .linger-account-list li:first-child strong', el => el.textContent), 'Account A');
      await phone.bringToFront();
      await phone.waitForSelector('#engine-more');
      await phone.tap('#engine-more');
      const picker = '#engine-more-menu [data-engine="chatgpt"]';
      await phone.waitForSelector(picker, { visible: true });
      await phone.tap(picker);
      await phone.waitForSelector('#quota-bar [aria-label^="ChatGPT Work 额度"]', { visible: true });
      await openAccounts(phone, '#quota-bar .quota-icon');
      await current(phone, 'Account B');
      assert.equal(await phone.$eval(surface + ' [data-desktop-current] strong', el => el.textContent), 'Account A');
      assert.equal(await phone.$(surface + importTrigger), null);
      await phone.tap(row('A'));
      await current(phone, 'Account A');
      await phone.tap(automatic);
      await phone.waitForSelector(automatic + ':checked:enabled');
      assert.ok(await phone.$eval(surface, el => el.scrollWidth <= el.clientWidth &&
        el.getBoundingClientRect().right <= innerWidth), 'Account actions fit a 320px phone');
      if (captureDir) await capture(phone, 'account-switch-phone.png', captureDir, surface);
      await phone.tap(close);
      await phone.waitForSelector(surface, { hidden: true });
      await desktop.bringToFront();
      await desktop.click(automatic);
      await desktop.waitForFunction(() => document.querySelector('.linger-client-accounts [role="status"]')?.textContent.includes('已改变'));
      await current(desktop, 'Account A');
      assert.equal(registry.automatic, true, 'Stale desktop write preserves phone preference');
      await desktop.click(automatic);
      await desktop.waitForSelector(automatic + ':not(:checked):enabled');
      assert.equal(registry.automatic, false);
      if (captureDir) await capture(desktop, 'account-switch-desktop.png', captureDir, surface);
      await desktop.keyboard.press('Escape');
      await desktop.waitForSelector(surface, { hidden: true });

      settings = await browser.newPage();
      settings.on('pageerror', error => errors.push(error.message));
      await settings.setViewport({ width: 1440, height: 900 });
      await installDesktopBridge(settings);
      await settings.goto(origin + '/desktop-settings', { waitUntil: 'domcontentloaded' });
      await settings.waitForSelector('.linger-ui-titlebar');
      await settings.waitForFunction(() => {
        if (document.querySelector('.settings-drawer .base-tabs__item')) return true;
        window.dispatchEvent(new CustomEvent('linger:open-settings'));
        return false;
      }, { polling: 150 });
      await settings.$$eval('.settings-drawer .base-tabs__item', tabs => {
        tabs.find(tab => tab.textContent.trim() === '客户端账号').click();
      });
      const settingsPage = '.settings-drawer .linger-client-accounts-page';
      const phonePage = '#client-accounts-page';
      const edit = ' .linger-account-adjust';
      const save = ' ::-p-text(保存顺序)';
      const refresh = ' .linger-account-refresh';
      const orderRows = ' .linger-account-order li > span';
      const orderLabels = (page, selector) => page.$$eval(selector + orderRows, rows => rows.map(row => row.textContent));
      const savedStatus = (page, selector, text) => page.waitForFunction((selector, text) => {
        const feedback = document.querySelector(selector + ' [role="status"]');
        return feedback?.dataset.tone === 'saved' && feedback.textContent === text;
      }, {}, selector, text);
      async function openAccountSettings() {
        await settings.waitForFunction(() => {
          if (document.querySelector('.settings-drawer .base-tabs__item')?.getClientRects().length) return true;
          window.__lingerSettingsTab = 'client-accounts';
          window.dispatchEvent(new CustomEvent('linger:open-settings'));
          return false;
        }, { polling: 150 });
        await settings.waitForSelector('.linger-client-accounts-drawer', { visible: true });
        await settings.waitForSelector(settingsPage + '[aria-busy="false"] .is-current', { visible: true });
      }
      const clientTrigger = ' .linger-account-picker-trigger';
      const clientMenu = ' .linger-account-picker[data-open] [role="menu"]';
      const activeClient = clientMenu + ' [aria-checked="true"]';
      const expandedClient = (page, view) => page.$eval(view + clientTrigger, node => node.getAttribute('aria-expanded'));
      await settings.waitForSelector(settingsPage + '[aria-busy="false"] .is-current', { visible: true });
      await settings.waitForSelector('.linger-client-accounts-drawer');
      await settings.$eval(settingsPage, async node => {
        await new Promise(resolve => requestAnimationFrame(resolve));
        const drawer = node.closest('.linger-ui-drawer-overlay') || node.closest('.settings-drawer');
        await Promise.allSettled(drawer.getAnimations({ subtree: true })
          .filter(animation => animation.effect.getTiming().iterations !== Infinity)
          .map(animation => animation.finished));
      });
      const accountManagement = '.settings-drawer .linger-account-management-page';
      await settings.waitForSelector(accountManagement + ' strong');
      await assertMatchingFontSizes(settings, [
        [settingsPage + ' h2', accountManagement + ' h2'],
        [settingsPage + ' .linger-account-identity strong', accountManagement + ' strong'],
        [settingsPage + clientTrigger, accountManagement + ' strong'],
        [settingsPage + ' .linger-account-scope', accountManagement + ' .account-management-hint'],
        [settingsPage + ' .linger-account-priority', accountManagement + ' .account-management-identity span'],
        [settingsPage + ' .linger-account-primary', accountManagement + ' button'],
        [settingsPage + ' .linger-account-select', accountManagement + ' button'],
      ]);
      assert.equal(await settings.$(settingsPage + ' :is(select, details)'), null);
      await settings.focus(settingsPage + clientTrigger);
      await settings.keyboard.press('ArrowDown');
      await settings.waitForSelector(settingsPage + activeClient + ':focus');
      await settings.keyboard.press('ArrowDown');
      const pickerItems = clientMenu + ' [role="menuitemradio"]';
      const focusedClient = () => settings.$eval(settingsPage + pickerItems + ':focus', node => node.textContent);
      assert.equal(await focusedClient(), 'Claude Code');
      await settings.keyboard.press('ArrowDown');
      assert.equal(await focusedClient(), 'Grok CLI');
      assert.equal(await settings.$$eval(settingsPage + pickerItems, rows => rows.filter(row => !row.disabled && row.getAttribute('aria-disabled') !== 'true').length), 7);
      await settings.keyboard.press('End');
      assert.equal(await settings.evaluate(() => document.activeElement.textContent), 'Grok Bot');
      await settings.keyboard.press('Home');
      await settings.waitForSelector(settingsPage + activeClient + ':focus');
      await settings.keyboard.press('Escape');
      await settings.waitForSelector(settingsPage + clientTrigger + '[aria-expanded="false"]:focus');
      await settings.keyboard.press('Enter');
      await settings.waitForSelector(settingsPage + activeClient + ':focus', { timeout: 5000 });
      await settings.keyboard.press('Tab');
      assert.ok(await settings.$eval(settingsPage + refresh, button => button === document.activeElement));

      await settings.$eval('.settings-drawer .linger-ui-drawer__header button', button => button.click());
      await settings.waitForSelector('.settings-drawer', { hidden: true });
      await openAccountSettings();

      await settings.locator(settingsPage + importTrigger).click();
      const pathInput = settingsPage + importForm + ' input[type="text"]';
      await settings.waitForSelector(pathInput, { visible: true });
      await assertMatchingFontSizes(settings, [[pathInput, accountManagement + ' strong']]);
      await settings.focus(pathInput);
      await settings.keyboard.type('fixture-profile-c');
      assert.equal(await settings.$eval(pathInput, node => node.value), 'fixture-profile-c');
      await settings.keyboard.press('Enter');
      await settings.waitForSelector(settingsPage + ' [aria-label="新静默会话默认设为 Account C"]:enabled');
      await settings.locator(settingsPage + importTrigger).click();
      await settings.locator(settingsPage + edit).click();
      assert.deepEqual(await orderLabels(settings, settingsPage), ['Account B', 'Account C']);

      await phone.bringToFront();
      await phone.tap('#mobile-account-entry');
      await phone.waitForSelector('#mobile-account-panel[open] #client-accounts-btn', { visible: true });
      await phone.$eval('#mobile-account-panel', panel =>
        Promise.allSettled(panel.getAnimations().map(animation => animation.finished)));
      const phoneHeadingSize = await phone.$eval('#mobile-account-title', node => getComputedStyle(node).fontSize);
      await phone.tap('#client-accounts-btn');
      await phone.waitForSelector(phonePage + ' .is-current', { visible: true });
      assert.equal(await phone.$eval('#mobile-account-title', node => getComputedStyle(node).fontSize), phoneHeadingSize);
      await assertMatchingFontSizes(phone, [
        [phonePage + clientTrigger, '#account-switch-btn'],
        [phonePage + ' .linger-account-identity strong', '#account-switch-btn'],
        [phonePage + ' .linger-account-scope', '#mobile-account-description'],
        [phonePage + ' .linger-account-priority', '#mobile-account-description'],
        [phonePage + ' .linger-client-accounts-auto', '#mobile-account-panel .account-menu-identity'],
      ]);
      assert.ok(await phone.$eval(phonePage + ' .linger-account-select', node => {
        const style = getComputedStyle(node);
        return style.fontSize === style.getPropertyValue('--account-sheet-action-size').trim();
      }));
      assert.equal(await phone.$(phonePage + ' :is(select, details)'), null);
      assert.equal(await phone.$(phonePage + importTrigger), null);
      await phone.tap(phonePage + clientTrigger);
      assert.equal(await phone.$eval(phonePage + activeClient, el => el.textContent), 'ChatGPT');
      assert.equal(await phone.$$eval(phonePage + pickerItems, rows => rows.filter(row => !row.disabled && row.getAttribute('aria-disabled') !== 'true').length), 7);
      assert.ok(await phone.$eval(phonePage + clientMenu, el => {
        const rect = el.getBoundingClientRect();
        return rect.left >= 0 && rect.right <= innerWidth && rect.bottom <= innerHeight;
      }), 'Custom picker fits inside a 320px phone');
      await capture(phone, 'client-accounts-picker-phone.png', captureDir, phonePage + clientMenu);
      await phone.tap('#mobile-account-title');
      assert.equal(await expandedClient(phone, phonePage), 'false', 'Tapping outside dismisses the picker');
      await phone.tap(phonePage + clientTrigger);
      await phone.keyboard.press('Escape');
      await phone.waitForSelector(phonePage + clientTrigger + '[aria-expanded="false"]:focus');
      assert.equal(await phone.$eval('#mobile-account-panel', el => el.open), true);
      await phone.tap(phonePage + clientTrigger);
      await phone.tap(phonePage + activeClient);
      assert.equal(await expandedClient(phone, phonePage), 'false');
      await phone.tap(phonePage + edit);
      await phone.tap(phonePage + ' [aria-label="上移 Account C"]');
      assert.deepEqual(await orderLabels(phone, phonePage), ['Account C', 'Account B']);
      dropAccountReply = 'reorder';
      await phone.tap(phonePage + save);
      await phone.waitForFunction(selector => document.querySelector(selector + ' .linger-account-preview')
        ?.textContent === 'Account C → Account B', {}, phonePage);
      await phone.waitForSelector(phonePage + ' .linger-account-preview', { visible: true });
      await savedStatus(phone, phonePage, '当前备用顺序为 Account C → Account B。');
      await phone.tap('#account-menu-back');
      await phone.waitForSelector(phonePage, { hidden: true });
      await phone.tap('#client-accounts-btn');
      await phone.waitForSelector(phonePage + '[aria-busy="false"]');
      await phone.waitForSelector(phonePage + ' .linger-account-preview', { visible: true });
      assert.equal(await phone.$eval(phonePage + ' .linger-account-preview', el => el.textContent), 'Account C → Account B');

      await settings.bringToFront();
      await settings.locator(settingsPage + save).click();
      await settings.waitForFunction(selector => document.querySelector(selector + ' [role="status"]')
        ?.textContent.includes('已改变'), {}, settingsPage);
      assert.equal(await settings.$eval(settingsPage + ' .linger-account-preview', el => el.textContent), 'Account C → Account B');
      await settings.locator(settingsPage + edit).click();
      const moveDown = settingsPage + ' [aria-label="下移 Account C"]';
      await settings.focus(moveDown);
      await settings.keyboard.press('Enter');
      assert.deepEqual(await orderLabels(settings, settingsPage), ['Account B', 'Account C']);
      assert.equal(await settings.evaluate(() => document.activeElement.getAttribute('aria-label')), '上移 Account C');
      await settings.locator(settingsPage + ' .linger-account-order ::-p-text(取消)').click();
      assert.equal(await settings.$eval(settingsPage + ' .linger-account-preview', el => el.textContent), 'Account C → Account B');
      dropAccountReply = 'select';
      await settings.locator(settingsPage + ' [aria-label="新静默会话默认设为 Account B"]').click();
      await settings.waitForFunction(selector => document.querySelector(selector + ' [data-current] strong')
        ?.textContent === 'Account B', {}, settingsPage);
      await settings.waitForSelector(settingsPage + '[aria-busy="false"]');
      assert.ok(await settings.$eval(settingsPage + ' .is-current', el => el === document.activeElement));
      await savedStatus(settings, settingsPage, '新静默会话默认使用 Account B。');
      await capture(settings, 'client-accounts-settings-desktop.png', captureDir, settingsPage);
      const revisionBeforeReadError = registry.revision;
      const focusedAccount = settingsPage + ' [aria-label="新静默会话默认设为 Account C"]';
      await settings.focus(focusedAccount);
      desktopUnavailable = true;
      const accountStatus = settingsPage + ' [role="status"]';
      await settings.waitForFunction(selector => document.querySelector(selector)?.textContent.includes('电脑已离线'), {}, accountStatus);
      desktopUnavailable = false;
      await settings.waitForFunction((selector, note) => document.querySelector(selector)?.textContent === note,
        {}, accountStatus, registry.note);
      assert.equal(registry.revision, revisionBeforeReadError);
      assert.equal(await settings.$eval(focusedAccount, node => node === document.activeElement), true);
      await settings.setViewport({ width: 768, height: 900 });
      assert.ok(await settings.$eval(settingsPage, el => el.scrollWidth <= el.clientWidth),
        '768px settings fits the account controls beside the settings navigation');
      const textSelectors = ['.linger-account-scope', '.linger-account-priority', '.is-current',
        '.linger-account-refresh', '.linger-account-select'];
      for (const theme of ['daylight', 'graphite']) {
        await settings.evaluate(theme => { window.__lingerThemePreview.value = theme; }, theme);
        await settings.waitForFunction(theme => document.documentElement.dataset.lingerTheme === theme, { timeout: 5000 }, theme);
        const contrast = await settings.evaluate(textContrast, [...textSelectors, '.linger-account-primary']
          .map(selector => settingsPage + ' ' + selector));
        assert.ok(contrast.every(value => value >= 4.5), `Desktop ${theme} account text contrast: ${contrast}`);
      }
      await capture(settings, 'client-accounts-settings-desktop-dark.png', captureDir, settingsPage);

      await phone.bringToFront();
      await phone.tap(phonePage + refresh);
      await phone.waitForFunction(selector => document.querySelector(selector + ' [data-current] strong')
        ?.textContent === 'Account B', {}, phonePage);
      await phone.waitForSelector(phonePage + '[aria-busy="false"]');
      assert.ok(await phone.$eval(phonePage, el => {
        const trigger = el.querySelector('.linger-account-list button');
        return el.scrollWidth <= el.clientWidth && trigger.getBoundingClientRect().height >= 44;
      }), '320px settings keeps account actions inside the screen');
      registry.automatic = true;
      registry.exhausted = true;
      registry.note = '没有已确认可用的备用工作区，当前账号的配额窗口预计在 60 分钟后恢复';
      registry.revision++;
      await phone.tap(phonePage + refresh);
      await phone.waitForSelector(phonePage + ' [data-tone="warning"]');
      await phone.waitForSelector(phonePage + '[aria-busy="false"]');
      await phone.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true, deviceScaleFactor: 1 });
      assert.ok(await phone.$eval(phonePage, el => el.scrollWidth <= el.clientWidth));
      await capture(phone, 'client-accounts-settings-phone.png', captureDir, phonePage);
      for (const theme of ['light', 'dark']) {
        for (const palette of ['classic', 'celadon', 'amber', 'mulberry']) {
          await phone.evaluate(appearance => Object.assign(document.documentElement.dataset, appearance), { theme, palette });
          const contrast = await phone.evaluate(textContrast, [...textSelectors, '[data-tone="warning"]']
            .map(selector => phonePage + ' ' + selector));
          assert.ok(contrast.every(value => value >= 4.5), `Phone ${theme}/${palette} account text contrast: ${contrast}`);
          if (theme === 'light' && palette === 'celadon') {
            await capture(phone, 'client-accounts-settings-phone-light.png', captureDir, phonePage);
          }
        }
      }

      await phone.setViewport({ width: 568, height: 270, isMobile: true, hasTouch: true, deviceScaleFactor: 1 });
      await phone.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
      await phone.tap(phonePage + clientTrigger);
      await phone.keyboard.press('End');
      assert.ok(await phone.$eval(phonePage + clientMenu, el => {
        const rect = el.getBoundingClientRect();
        return rect.bottom <= innerHeight && el.scrollTop > 0 && el.scrollWidth <= el.clientWidth
          && getComputedStyle(el).transitionDuration === '0s'
          && getComputedStyle(document.querySelector('.linger-account-switch-track'), '::after').transitionDuration === '0s';
      }), 'Landscape picker scrolls its own options and respects reduced motion');
      await phone.keyboard.press('Escape');
      await phone.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true, deviceScaleFactor: 1 });
      await phone.keyboard.press('Escape');
      await phone.waitForSelector(phonePage, { hidden: true });
      await phone.keyboard.press('Escape');
      await phone.waitForSelector('#mobile-account-panel[open]', { hidden: true });
      await openAccounts(phone, '#quota-bar .quota-icon');
      await current(phone, 'Account B');
      await phone.tap(close);
      await phone.waitForSelector(surface, { hidden: true });

      const chooseOtherClient = async (page, view, touch = false) => {
        const trigger = view + clientTrigger;
        if (touch) await page.tap(trigger);
        else await page.locator(trigger).click();
        const menu = await page.waitForSelector(view + clientMenu, { visible: true, timeout: 6000 });
        const option = (await menu.evaluateHandle(node => Array.from(node.querySelectorAll('[role="menuitemradio"]'))
          .find(row => row.textContent.trim() === 'Claude Code'))).asElement();
        assert.ok(option, 'Claude Code is available in the client menu');
        if (touch) await option.tap();
        else await option.click();
        await page.waitForSelector(view + '[aria-busy="false"]');
      };
      await settings.bringToFront();
      await chooseOtherClient(settings, settingsPage);
      assert.match(await settings.$eval(settingsPage + ' .linger-account-scope', el => el.textContent), /新建 Claude Code/);
      await settings.locator(settingsPage + importTrigger).click();
      await settings.waitForSelector(pathInput, { visible: true });
      for (const letter of ['A', 'B']) {
        await settings.locator(pathInput).fill('fixture-claude-' + letter.toLowerCase());
        await settings.keyboard.press('Enter');
        await settings.waitForSelector(settingsPage + ' [aria-label="Claude Code 切换至 Claude ' + letter + '"]:enabled');
      }
      await settings.locator(settingsPage + ' [aria-label="Claude Code 切换至 Claude A"]').click();
      await settings.waitForSelector(settingsPage + '[aria-busy="false"] .is-current', { visible: true });
      await phone.bringToFront();
      await phone.tap('#mobile-account-entry');
      await phone.waitForSelector('#client-accounts-btn', { visible: true });
      await phone.tap('#client-accounts-btn');
      await phone.waitForSelector(phonePage + '[aria-busy="false"]', { visible: true });
      await phone.$eval('#mobile-account-panel', panel => Promise.allSettled(panel.getAnimations({ subtree: true })
        .filter(animation => animation.effect.getTiming().iterations !== Infinity).map(animation => animation.finished)));
      await chooseOtherClient(phone, phonePage, true);
      assert.equal(await phone.$eval(phonePage + ' [data-current] strong', el => el.textContent), 'Claude A');
      assert.equal(await phone.$(phonePage + importTrigger), null);
      assert.equal(await phone.$eval(phonePage + ' .linger-client-accounts-auto', el => el.getClientRects().length), 0);
      await phone.tap(phonePage + ' [aria-label="Claude Code 切换至 Claude B"]');
      await phone.waitForFunction(page => document.querySelector(page + ' [data-current] strong')?.textContent === 'Claude B', {}, phonePage);
      await settings.bringToFront();
      await settings.locator(settingsPage + refresh).click();
      await settings.waitForFunction(page => document.querySelector(page + ' [data-current] strong')?.textContent === 'Claude B', {}, settingsPage);
      assert.equal(registry.activeId, 'b');
      assert.deepEqual(errors, []);
      console.log('Desktop and phone account settings passed: Codex login, switch and backup order, plus Claude Code import, switch and shared default.');
      return;
    }
    await desktop.hover('.linger-quota__btn');
    await desktop.waitForSelector(panel + '[role="tooltip"]', { visible: true });
    assert.match(await desktop.$eval('.linger-usage-preview-cards', node => node.textContent), /2 张可用/);
    assert.equal(await desktop.$(panel + ' .linger-reset-section'), null);
    assert.equal(statusReads, 0, 'Hover preview makes no reset-card request');
    assert.deepEqual(await desktop.$$eval(panel + ' [role="meter"]', meters => meters.map(meter => [
      meter.getAttribute('aria-label'), meter.getAttribute('aria-valuenow'),
    ])), [['每周剩余额度', '8'], ['5 小时剩余额度', '67']]);
    assert.equal(await desktop.$eval('.linger-usage-window time', time => Date.parse(time.dateTime)),
      a.primary.resetsAt * 1000);
    if (quotaCaptureDir) await capture(desktop, 'desktop-hover.png', quotaCaptureDir, panel);
    await desktop.focus('.linger-quota__btn');
    await desktop.keyboard.press('Enter');
    assert.equal(await desktop.$eval('.linger-quota__btn', node => node.getAttribute('aria-expanded')), 'true');
    await desktop.keyboard.press('Escape');
    await desktop.waitForSelector(panel, { hidden: true });
    assert.ok(await desktop.evaluate(() => document.activeElement.matches('.linger-quota__btn[aria-expanded="false"]')));
    await desktop.keyboard.press('Enter');
    await desktop.waitForSelector(second + ':enabled');
    const themes = await desktop.evaluate(async () => {
      const { n: applyTheme, t: themes } = await import('/assets/colorTheme-CIeXqpaX.js');
      window.applyQuotaTestTheme = applyTheme;
      return themes.map(theme => theme.id);
    });
    assert.ok(themes.includes('sageMist'), 'The desktop fixture uses the real theme catalog');
    const desktopContrastFailures = [];
    for (const theme of themes) {
      await desktop.evaluate(theme => window.applyQuotaTestTheme(theme), theme);
      await desktop.waitForFunction(theme => document.documentElement.dataset.lingerTheme === theme, {}, theme);
      desktopContrastFailures.push(...await lowContrast(desktop, theme, quotaText.map(selector => panel + ' ' + selector)));
    }
    assert.deepEqual(desktopContrastFailures, [], 'Desktop quota text contrast');
    await desktop.evaluate(() => window.applyQuotaTestTheme('sageMist'));
    if (quotaCaptureDir) await capture(desktop, 'desktop.png', quotaCaptureDir, panel);
    let releasePrepare;
    pausePrepare = new Promise(resolve => { releasePrepare = resolve; });
    rejectPrepare = true;
    await desktop.click(second);
    await desktop.waitForSelector(dialog + '[data-phase="verifying"] .is-primary:disabled');
    releasePrepare();
    pausePrepare = null;
    await desktop.waitForSelector(dialog + '[data-phase="error"] .is-primary:enabled');
    assert.match(await desktop.$eval(dialog + ' .linger-reset-feedback', n => n.textContent), /暂时无法核对/);
    for (const theme of themes) {
      await desktop.evaluate(theme => window.applyQuotaTestTheme(theme), theme);
      assert.deepEqual(await lowContrast(desktop, theme, [dialog + ' .linger-reset-feedback']), []);
    }
    assert.equal(uploads.length, 0);
    rejectPrepare = false;
    await desktop.click(dialog + ' .is-primary');
    await desktop.waitForSelector(dialog + '[data-phase="ready"] .is-primary:enabled');
    assert.match(await desktop.$eval(dialog, n => n.textContent), /222222.*account-a@example\.invalid/s);
    const reviewText = ['h2', '.linger-reset-ticket-summary span', '.linger-reset-review-row dt',
      '.linger-reset-review-row dd', '.linger-reset-impact', '.linger-reset-actions button:first-child', '.is-primary'];
    for (const theme of themes) {
      await desktop.evaluate(theme => window.applyQuotaTestTheme(theme), theme);
      assert.deepEqual(await lowContrast(desktop, theme, reviewText.map(selector => dialog + ' ' + selector)), []);
    }
    await desktop.evaluate(() => window.applyQuotaTestTheme('sageMist'));
    await capture(desktop, 'desktop.png');
    await desktop.focus(dialog + ' .linger-reset-actions button:first-child');
    await desktop.keyboard.press('Tab');
    assert.ok(await desktop.evaluate(() => document.activeElement.matches('.linger-reset-actions .is-primary')));
    await desktop.keyboard.press('Escape');
    assert.equal(await desktop.$(dialog), null);
    assert.equal(uploads.length, 0);
    await desktop.click(second);
    await desktop.waitForSelector(dialog + ' .is-primary:enabled');
    await desktop.evaluate(() => {
      window.testQuota.chatgpt.rateLimitResetCredits.credits.reverse();
      window.testQuota.chatgpt.updatedAt++;
      window.__lingerUpdateQuota(window.testQuota);
    });
    assert.match(await desktop.$eval(dialog, n => n.textContent), /222222/);
    let releaseConfirm;
    finishConfirm = new Promise(resolve => { releaseConfirm = resolve; });
    await desktop.$eval(dialog + ' .is-primary', node => { node.click(); node.click(); });
    await desktop.waitForSelector(dialog + '[data-phase="submitting"] .is-primary:disabled');
    releaseConfirm();
    finishConfirm = null;
    await desktop.waitForFunction(() => document.querySelector('.linger-reset-status')?.textContent.includes('已受理'));
    assert.equal(uploads.length, 1);
    assert.equal(uploads[0].credit, cards[1].id);

    const phoneTrigger = '#quota-bar [aria-label^="ChatGPT Work 额度"]';
    await phone.bringToFront();
    await phone.waitForSelector('#engine-more');
    await phone.tap('#engine-more');
    const chatgptEngine = '#engine-more-menu [data-engine="chatgpt"]';
    await phone.waitForSelector(chatgptEngine, { visible: true });
    await phone.tap(chatgptEngine);
    await phone.waitForSelector(phoneTrigger, { timeout: 6000 });
    await phone.tap(phoneTrigger);
    await phone.waitForFunction(() => document.querySelector('.linger-reset-status')?.textContent.includes('已受理'));
    assert.equal(await phone.$eval(second, node => node.disabled), true);
    assert.ok(await phone.$eval('#chatgpt-quota-panel', node => node.getBoundingClientRect().right <= innerWidth));
    await phone.setViewport({ width: 568, height: 270, isMobile: true, hasTouch: true, deviceScaleFactor: 1 });
    await phone.waitForFunction(selector => {
      const pop = document.querySelector(selector);
      const rect = pop.getBoundingClientRect();
      const trigger = document.querySelector('#quota-bar .quota-icon').getBoundingClientRect();
      return rect.left >= 0 && rect.right <= innerWidth && rect.top >= 0 && rect.bottom <= innerHeight
        && rect.top >= trigger.bottom && pop.scrollHeight > pop.clientHeight && pop.scrollWidth <= pop.clientWidth;
    }, {}, panel);
    await phone.setViewport({ width: 320, height: 730, isMobile: true, hasTouch: true, deviceScaleFactor: 1 });
    if (quotaCaptureDir) await capture(phone, 'phone.png', quotaCaptureDir, panel);
    latest.status = 'redeemed';
    latest.changes = [{ durationMinutes: 10080, beforeRemaining: 8, afterRemaining: 97 }];
    state.rateLimitResetCredits = { availableCount: 1, credits: [cards[0]] };
    state.resetRevision = 'revision-2';
    state.primary.usedPercent = 3;
    pushPhone();
    await desktop.evaluate(snapshot => {
      window.testQuota.chatgpt = snapshot;
      window.__lingerUpdateQuota(window.testQuota);
    }, state);
    for (const page of [desktop, phone]) {
      await page.bringToFront();
      await page.waitForFunction(() => document.querySelector('.linger-reset-status')?.textContent.includes('8% → 97%'),
        { polling: 100 });
      assert.match(await page.$eval('.linger-reset-heading', node => node.textContent), /1 张可用/);
    }

    const first = '.linger-reset-section [data-reset-focus="fixture-card-111111"]';
    await desktop.bringToFront();
    await desktop.click(first);
    await desktop.waitForSelector(dialog + ' .is-primary:enabled');
    await desktop.evaluate(() => {
      window.testQuota.chatgpt.resetAccountTag = 'different-user-same-visible-account';
      window.__lingerUpdateQuota(window.testQuota);
    });
    assert.equal(await desktop.$(dialog), null);
    assert.equal(uploads.length, 1);

    firstStatus = 'unknown';
    await phone.bringToFront();
    await phone.waitForSelector(first + ':enabled');
    if (quotaCaptureDir) {
      await phone.evaluate(() => Object.assign(document.documentElement.dataset, { theme: 'light', palette: 'celadon' }));
      await capture(phone, 'phone-light.png', quotaCaptureDir, panel);
    }
    await phone.focus(first);
    await phone.keyboard.press('Escape');
    assert.equal(await phone.$(panel), null);
    assert.ok(await phone.evaluate(() => document.activeElement.matches('#quota-bar .quota-icon[aria-expanded="false"]')));
    await phone.keyboard.press('Enter');
    await phone.waitForSelector(first + ':enabled');
    await phone.tap(first);
    await phone.waitForSelector(dialog + ' .is-primary:enabled');
    for (const theme of ['light', 'dark']) {
      for (const palette of ['classic', 'celadon', 'amber', 'mulberry']) {
        await phone.evaluate(({ theme, palette }) => {
          Object.assign(document.documentElement.dataset, { theme, palette });
        }, { theme, palette });
        const selectors = [...quotaText.map(selector => panel + ' ' + selector),
          ...reviewText.map(selector => dialog + ' ' + selector)];
        assert.deepEqual(await lowContrast(phone, `${theme}/${palette}`, selectors), []);
      }
    }
    await phone.evaluate(() => {
      document.documentElement.dataset.palette = 'celadon';
      document.documentElement.dataset.theme = 'light';
    });
    await phone.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
    await phone.waitForFunction(() => matchMedia('(prefers-reduced-motion: reduce)').matches);
    await capture(phone, 'phone.png');
    const phoneLayout = await phone.$eval(dialog, node => {
      const rect = node.getBoundingClientRect();
      const confirm = node.querySelector('.is-primary').getBoundingClientRect();
      return { rect: rect.toJSON(), confirm: confirm.toJSON(), width: innerWidth,
        height: innerHeight, animation: getComputedStyle(node).animationName };
    });
    assert.ok(Math.abs(phoneLayout.rect.left) <= 1 && Math.abs(phoneLayout.rect.right - phoneLayout.width) <= 1
      && Math.abs(phoneLayout.rect.bottom - phoneLayout.height) <= 1 && phoneLayout.confirm.height >= 44
      && phoneLayout.confirm.right < phoneLayout.width && phoneLayout.animation === 'none',
    'Narrow phone keeps the sheet and its full touch target within the viewport: ' + JSON.stringify(phoneLayout));
    await phone.evaluate(() => {
      const review = document.querySelector('.linger-reset-review-row dd');
      review.textContent = 'very.long.account-address-for-layout-verification-' + 'a'.repeat(170) + '@example.invalid';
    });
    await phone.setViewport({ width: 568, height: 270, isMobile: true, hasTouch: true, deviceScaleFactor: 1 });
    assert.ok(await phone.$eval(dialog, node => {
      const scroll = node.querySelector('.linger-reset-dialog-body');
      const confirm = node.querySelector('.is-primary').getBoundingClientRect();
      return scroll.scrollWidth <= scroll.clientWidth && confirm.bottom < innerHeight;
    }), 'Long account details scroll above an accessible confirmation footer');
    await phone.setViewport({ width: 320, height: 730, isMobile: true, hasTouch: true, deviceScaleFactor: 1 });
    await phone.tap(dialog + ' .is-primary');
    await phone.waitForSelector('[data-reset-focus="retry"]:enabled');
    const original = uploads[1];
    await phone.tap('[data-reset-focus="retry"]');
    await phone.waitForFunction(() => document.querySelector('.linger-reset-status')?.textContent.includes('已受理'));
    assert.deepEqual(uploads[2], { ...original, action: 'retry' });
    assert.equal(errors.length, 0, errors.join('\n'));
    console.log('Desktop and mobile quota UI passed: hover preview, per-cycle meters, narrow scrolling, contrast, keyboard, touch and selected-card receipts.');
  } catch (error) {
    if (errors.length) console.error('Page errors:', errors);
    if (desktop) console.error('Quick account feedback:', await desktop.evaluate(() =>
      document.querySelector('.linger-client-accounts[open] [role="status"]')?.textContent));
    if (settings) console.error('Desktop account feedback:', await settings.$eval(
      '.settings-drawer', drawer => drawer.querySelector('.linger-client-accounts-page [role="status"]')?.textContent
    ).catch(() => 'Settings drawer is closed'));
    if (phone) console.error('Phone state:', await phone.evaluate(() => ({
      href: location.pathname,
      accountError: document.querySelector('#account-err')?.textContent,
      visible: Array.from(document.querySelectorAll('.screen:not([hidden])'), element => element.id),
      quotaLabel: document.querySelector('#quota-bar button')?.getAttribute('aria-label'),
      resetCodeLoaded: Boolean(window.lingerChatgptReset),
      accountPanel: document.querySelector('#mobile-account-panel[open] #mobile-account-title')?.textContent,
      clientAccountFeedback: document.querySelector('#client-accounts-page [role="status"]')?.textContent,
    })), phoneRequests.slice(0, 20), consoleErrors.slice(0, 12));
    throw error;
  } finally {
    if (browser) await browser.close();
    for (const stream of streams) stream.end();
    await new Promise(resolve => server.close(resolve));
  }
}

main().catch(error => { console.error(error); process.exitCode = 1; });
