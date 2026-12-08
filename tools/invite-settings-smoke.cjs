// Removed invite-settings regression with real Vue bundles and mocked IPC/network.
// Injects the chat restriction event; never calls an external service or exits an app.
'use strict';
const http = require('http');
const fs = require('fs');
const path = require('path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe', 'node_modules', 'puppeteer-core'));

const root = path.join(__dirname, '..', 'frontend');
const OUT = process.argv[2] || path.join(process.env.TEMP, 'linger-invite-settings-shots');
fs.mkdirSync(OUT, { recursive: true });
const PORT = 8937;
const assert = require('node:assert/strict');
const inviteRequests = [];

const settingsJson = {
  autoRenew: true, agentTimeoutMin: 10, renewBeforeMin: 1, backendTimeoutMin: 15, forceRenewMin: 0,
  maxMessages: 200, deletedSessionsLimit: 50, composerModelPollMs: 5000,
  autoCollapseLongMessages: true, disableSubagents: false, disablePlan: false, showAd: true,
  cursorDataDir: '', sendShortcut: 'enter', avatar: '', chatNickname: '', chatWsUrl: '',
  fontFamily: 'system', fontCustomFamily: '', fontSmoothing: 'auto', fontSize: 14, colorTheme: 'dark',
  messageBackgroundPreset: 'none', messageBackgroundCustom: '', messageBackgroundOpacity: 1,
  transferContextExportDir: '', autoReplyEnabled: false, autoReplyText: '', autoReplyDelayMs: 2000,
  autoReplyMaxCount: 3, autoReplySessionId: null, followupEnabled: true, followupInsertMode: 'append',
  autoReplySessions: {}, globalPayload: { enabled: false, position: 'suffix', text: '' },
  mobileSyncEnabled: false, mobileSyncPort: 7802, mobileSyncToken: '',
  mobileRelayUrl: '', mobileRelaySecret: '',
  mobileAccountEmail: 'owner@example.com', mobileAccountSession: 'session-smoke',
  replySoundEnabled: true, replySoundPath: '',
};
// 「选择 WAV 文件…」的桩返回值；试听桩按 path 有无回 source，模拟后端的两种回答。
const PICKED_WAV = 'C:/Windows/Media/Alarm01.wav';
const activation = {
  activated: true, recoverable: false, message: '', status: 'active', tier: 'pro',
  trialActive: false, expiresAt: null,
  identity: { id: 'dev', email: 'dev@local', displayName: 'Dev' },
};
const emptyWait = {
  queueLength: 0, activeSessionId: null, front: null, sessionMeta: null, pendingWaits: [],
  sessionQueueCounts: {}, sessionRuntimeStatuses: {}, cursorComposerStatuses: {},
};
const responses = {
  get_activation_status: activation,
  activation_redeem_invite_code: activation,
  recover_activation: activation,
  get_close_eligibility: { canClose: true },
  get_launch_color_theme: { mode: 'dark', theme: 'dark', accent: '#4f8cff' },
  get_state: {
    sessions: [], activeSessionId: null, settings: settingsJson,
    bridgeConnected: false, waitSnapshot: emptyWait, rulesStatus: null,
  },
  get_local_settings: settingsJson,
  update_settings: null,
  mobile_sync_status: {
    enabled: false, portSetting: 7802, running: false, boundPort: null,
    clientCount: 0, pairUrl: null, appUrl: null,
    relay: { configured: false, url: null, online: false, lastError: null, remoteUrl: null },
  },
  mobile_sync_open_pair: { opened: true, existed: false },
  pick_reply_sound_file: PICKED_WAV,
  get_recent_workspaces: [], cursor_list_accounts: [],
  list_modes: { modes: [] }, list_panel_config: { modes: [], appModes: [] },
  linger_list_models: { models: [], clientId: null, reason: '' },
  check_mcp_installed: { installed: false }, check_mcp_session_patch_installed: { installed: false },
  linger_hook_get_status: { installed: false }, linger_hook_check_status: { installed: false },
  auto_chat_hook_status: { installed: false }, auto_chat_hook_check: { installed: false },
  auto_chat_get_progress: { clients: [], tasks: [] },
  auto_chat_get_port: { port: 7801 }, auto_chat_get_confirm_fallback_seconds: { seconds: 0 },
  refund_get_state: { enabled: false, log: [] },
  screen_get_state: { running: false },
  get_stable_machine_uid: 'dev-machine', linger_get_platform: 'windows',
  linger_get_encoding_status: { ok: true }, get_access_identity_preview: activation,
  get_access_auth_secret: { secret: '' },
  cursor_get_custom_path: null, cursor_get_default_path: 'C:/cursor.exe',
  cursor_check_install_path: { ok: true }, cursor_check_auto_update_disabled: { disabled: false },
  overage_monitor_snapshot: { rows: [], enabled: 0 }, overage_monitor_enabled_count: 0,
};

const stubJs = `
window.__calls = [];
window.__sockets = [];
window.WebSocket = class {
  static CONNECTING = 0; static OPEN = 1; static CLOSING = 2; static CLOSED = 3;
  constructor(url) { this.url=url; this.readyState=0; window.__sockets.push(this); }
  send() {} close() { this.readyState=3; }
};
(function () {
  var responses = ${JSON.stringify(responses)};
  var counter = 1;
  window.__TAURI_INTERNALS__ = {
    invoke: function (cmd, payload) {
      window.__calls.push([cmd, payload]); if(cmd==='linger_force_exit') window.__exitTrace = new Error('force exit').stack;
      if (cmd === 'play_reply_sound') {
        return Promise.resolve({ source: payload && payload.path ? 'file' : 'default' });
      }
      var r = Object.prototype.hasOwnProperty.call(responses, cmd) ? responses[cmd] : null;
      return Promise.resolve(r === undefined ? null : JSON.parse(JSON.stringify(r)));
    },
    transformCallback: function (cb) { var id = counter++; window['_cb' + id] = cb; return id; },
    metadata: { currentWindow: { label: 'linger-authorized-main' }, currentWebview: { label: 'linger-authorized-main' } },
    plugins: { path: { sep: '\\\\', delimiter: ';' } },
  };
})();
`;

const mime = (f) => f.endsWith('.html') ? 'text/html; charset=utf-8'
  : f.endsWith('.css') ? 'text/css; charset=utf-8'
  : f.endsWith('.js') ? 'text/javascript; charset=utf-8'
  : f.endsWith('.png') ? 'image/png'
  : f.endsWith('.svg') ? 'image/svg+xml'
  : f.endsWith('.woff2') ? 'font/woff2' : f.endsWith('.woff') ? 'font/woff' : f.endsWith('.ttf') ? 'font/ttf'
  : 'application/octet-stream';

const server = http.createServer((req, res) => {
  const u = new URL(req.url, 'http://x');
  let p = decodeURIComponent(u.pathname);
  if (p.startsWith('/audio/')) { res.writeHead(204); res.end(); return; }
  if (p === '/tauri-stub.js') { res.setHeader('content-type', 'text/javascript'); res.end(stubJs); return; }
  if (p === '/') {
    let html = fs.readFileSync(path.join(root, 'index.html'), 'utf8');
    // 桩必须先于模块入口执行：经典脚本插在最前，模块脚本天然后执行。
    html = html.replace('<head>', '<head><script src="/tauri-stub.js"></script>');
    // 关动效：截图要的是稳定态。
    html = html.replace('</head>', '<style>*,*::before,*::after{transition:none!important;animation:none!important}</style></head>');
    res.setHeader('content-type', 'text/html; charset=utf-8');
    res.end(html);
    return;
  }
  const fp = path.join(root, p.slice(1));
  if (fp.startsWith(root) && fs.existsSync(fp) && fs.statSync(fp).isFile()) {
    res.setHeader('content-type', mime(fp));
    let source = fs.readFileSync(fp);
    if (p.endsWith('/BaseTooltip-BlQKuGEo.js')) {
      if (process.env.LINGER_INVITE_BUNDLE) source = fs.readFileSync(process.env.LINGER_INVITE_BUNDLE);
      // Expose the existing transport receiver and decode a real login_ok frame
      // inside its closure. No production function is replaced.
      source = source.toString().replace("'createAccessInviteCode':_0x28da11", "'__testBannedFrame':()=>({type:_0x550e71(_0x14fb97._0x56cbd2,_0x14fb97._0x41c4cf-0xde)+'ed'}),'__testReceive':_0x3ce998,'__testBlockedFrame':()=>({type:_0x550e71(0x25c,0x2b9),[_0x550e71(_0x14fb97._0x370f03,0x2bb)+'ed']:0}),'createAccessInviteCode':_0x28da11");
    }
    res.end(source); return;
  }
  res.statusCode = 404; res.end('nf');
});

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
let browser;

(async () => {
  await new Promise((r) => server.listen(PORT, '127.0.0.1', r));
  browser = await puppeteer.launch({
    executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
    headless: 'new',
    args: ['--no-first-run', '--disable-gpu', '--window-size=1280,860'],
  });
  const page = await browser.newPage();
  await page.setViewport({ width: 1280, height: 820 });

  await page.setRequestInterception(true);
  page.on('request', request => {
    if (request.url().startsWith('http://127.0.0.1:')) return request.continue();
    if (request.url().includes('/api/access/invite/')) inviteRequests.push(request.url());
    const reply = request.method()==='OPTIONS' ? {status:204,body:{}} : {status:200,body:{}};
    return request.respond({status:reply.status, contentType:'application/json', headers:{'Access-Control-Allow-Origin':'*','Access-Control-Allow-Methods':'POST, OPTIONS','Access-Control-Allow-Headers':'content-type'}, body:JSON.stringify(reply.body)});
  });
  const problems = [];
  page.on('pageerror', (e) => problems.push('pageerror: ' + e.message));
  page.on('console', async m => { if (m.type() === 'error') { const detail = await Promise.all(m.args().map(arg=>arg.evaluate(value=>value?.stack||String(value)).catch(()=>''))); problems.push('console.error: ' + detail.join(' ')); } });
  page.on('response', (r) => { if (r.status() >= 400) problems.push('http ' + r.status() + ' ' + r.url()); });
  page.on('requestfailed', (r) => problems.push('requestfailed: ' + r.url() + ' ' + (r.failure() || {}).errorText));

  await page.goto('http://127.0.0.1:' + PORT + '/', { waitUntil: 'networkidle2', timeout: 20000 }).catch(() => {});
  await sleep(1200);


  // 找设置入口：优先 title/aria 提及「设置」的可点元素。
  await page.waitForSelector('[aria-label="设置"]', {timeout:20000});
  await page.evaluate(() => { window.__lingerSettingsTab = 'invite'; });
  const opened = await page.evaluate(() => {
    const nodes = [...document.querySelectorAll('button, [role="button"], [title], [aria-label]')];
    const hit = nodes.find((el) => ((el.getAttribute('title') || '') + (el.getAttribute('aria-label') || '')).includes('设置'));
    if (hit) { hit.click(); return (hit.getAttribute('title') || hit.getAttribute('aria-label')); }
    return null;
  });
  console.log('settings entry =', opened);
  await sleep(600);
  const drawerReady = await page.waitForSelector('.settings-drawer', { timeout: 6000 }).then(() => true).catch(() => false);
  console.log('drawer open =', drawerReady);
  if (!drawerReady) {
    const candidates = await page.evaluate(() =>
      [...document.querySelectorAll('[title],[aria-label]')].map((el) => (el.getAttribute('title') || '') + '|' + (el.getAttribute('aria-label') || '')).slice(0, 60));
    console.log('candidates:', JSON.stringify(candidates));
    const calls = await page.evaluate(() => (window.__calls || []).map((c) => c[0]));
    console.log('invokes:', JSON.stringify(calls));
    const appLen = await page.evaluate(() => ((document.getElementById('app') || {}).innerHTML || '').length);
    console.log('#app html len =', appLen);
    console.log('---- problems ----');
    console.log(problems.length ? problems.join('\n') : '（无）');
    await page.screenshot({ path: path.join(OUT, 'fail-no-drawer.png') });
    throw new Error('设置抽屉没打开');
  }


  const tabs = await page.evaluate(() => [...document.querySelectorAll('.settings-drawer .base-tabs__item')].map(el=>el.textContent.trim()));
  assert.deepEqual(tabs, ['会话设置','Cursor 集成','版本和服务','手机同步','外观']);
  assert.equal(await page.evaluate(()=>document.querySelector('.settings-drawer .base-tabs__item.active')?.textContent.trim()), '会话设置', 'Removed invite deep link falls back to session settings');
  assert.equal(await page.$('[class*="linger-ui-invite-"]'), null, 'Invite controls are removed from the DOM');
  for (const tab of ['版本和服务','手机同步','外观','会话设置']) {
    await page.evaluate(name => [...document.querySelectorAll('.settings-drawer .base-tabs__item')].find(el=>el.textContent.trim()===name).click(), tab);
    await page.waitForFunction(name=>document.querySelector('.settings-drawer .base-tabs__item.active')?.textContent.trim()===name, {}, tab);
  }
  assert.equal(await page.$('.linger-ui-marquee-wrap'), null, 'Promotion is removed even when legacy showAd is true');
  assert.equal(await page.$('.linger-account-host'), null, 'Account shell is removed');
  assert.equal(inviteRequests.length, 0, 'Settings no longer requests the legacy invite API');

  const restricted = await page.evaluate(async()=>{
    const store = (await import('/assets/BaseTooltip-BlQKuGEo.js')).n();
    const frame = store.__testBlockedFrame(), banned=store.__testBannedFrame();
    store.__testReceive(frame);
    store.__testReceive(banned);
    return {frame, banned, invalid:store.access_auth_invalid, message:store.access_auth_invalid_message, connected:store.connected, forceExits:window.__calls.filter(c=>c[0]==='linger_force_exit').length,revokes:window.__calls.filter(c=>c[0]==='revoke_local_activation_and_show_access').length};
  });
  await sleep(500); // The Tauri wrapper resolves asynchronously.
  restricted.forceExits = await page.evaluate(()=>window.__calls.filter(c=>c[0]==='linger_force_exit').length);
  console.log('restricted',JSON.stringify(restricted));
  assert.equal(restricted.forceExits,0, 'Chat restriction must not terminate the desktop');
  assert.equal(restricted.revokes,0,'Chat restriction must not revoke the desktop license');
  assert.equal(restricted.invalid,true,'Chat service remains restricted');
  assert.equal(restricted.connected,false,'Restricted chat stays disconnected');
  assert(await page.$('.settings-drawer'), 'Settings remains mounted');
  assert.equal(await page.evaluate(()=>[...document.querySelectorAll('.settings-drawer .base-tabs__item')].find(el=>el.classList.contains('active'))?.textContent.trim()),'会话设置');
  assert.equal(problems.filter(p=>p.startsWith('pageerror:')).length,0,problems.join('\n'));
  await page.screenshot({path:path.join(OUT,'invite-removed.png')});
  console.log('PASS: invite tab/controls/requests removed, stale deep link safe, other tabs work; chat restrictions preserve desktop');
})().catch(error => { console.error(error); process.exitCode = 1; }).finally(async () => {
  await browser?.close();
  server.close();
});
