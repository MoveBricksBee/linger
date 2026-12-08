// SettingsModal「手机同步」块的真渲染冒烟：
// 起一个静态服务托管 frontend/（真 chunk 真样式），把 Tauri IPC 桩在页面里，
// 用 puppeteer-core 驱动 Edge 启动真应用 → 开设置 → 切「手机同步」→ 开开关 → 保存，
// 断言 update_settings 收到 mobileSyncEnabled=true，并截屏。
// 顺带核对左栏 tab 的顺序，以及「手机同步 / 外观 / 其它」三页各自只显示本页的块。
'use strict';
const assert = require('node:assert/strict');
const http = require('http');
const fs = require('fs');
const path = require('path');
const runtime = require('./decision-test-runtime.cjs');
const puppeteer = runtime.puppeteer();

const root = path.join(__dirname, '..', 'frontend');
const inventoryOnly = process.argv.includes('--client-inventory');
const OUT = process.argv.slice(2).find(arg => !arg.startsWith('--')) || path.join(require('node:os').tmpdir(), 'linger-settings-shots');
fs.mkdirSync(OUT, { recursive: true });
const PORT = inventoryOnly ? 0 : 8932;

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
(function () {
  var responses = ${JSON.stringify(responses)};
  var counter = 1;
  window.__TAURI_INTERNALS__ = {
    invoke: function (cmd, payload) {
      window.__calls.push([cmd, payload]);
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
    res.setHeader('content-type', mime(fp)); res.end(fs.readFileSync(fp)); return;
  }
  res.statusCode = 404; res.end('nf');
});

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

let ownedBrowser;
(async () => {
  await new Promise((r) => server.listen(PORT, '127.0.0.1', r));
  const browser = await puppeteer.launch({
    executablePath: runtime.browserPath(),
    headless: 'new',
    args: ['--no-first-run', '--disable-gpu', '--window-size=1280,860'],
  });
  ownedBrowser=browser;
  const page = await browser.newPage();
  await page.setViewport({ width: 1280, height: 820 });

  const problems = [];
  page.on('pageerror', (e) => problems.push('pageerror: ' + e.message));
  page.on('console', (m) => { if (m.type() === 'error') problems.push('console.error: ' + m.text()); });
  page.on('response', (r) => { if (r.status() >= 400) problems.push('http ' + r.status() + ' ' + r.url()); });
  page.on('requestfailed', (r) => problems.push('requestfailed: ' + r.url() + ' ' + (r.failure() || {}).errorText));

  await page.goto('http://127.0.0.1:' + server.address().port + '/', { waitUntil: 'networkidle2', timeout: 20000 }).catch(() => {});
  if (inventoryOnly) {
    await require('./client-inventory-ui-check.cjs')(page, OUT);
    await browser.close();
    server.close();
    console.log('Client inventory UI smoke passed');
    return;
  }
  await sleep(1200);
  await page.screenshot({ path: path.join(OUT, '1-boot.png') });

  // 找设置入口：优先 title/aria 提及「设置」的可点元素。
  const opened = await page.evaluate(() => {
    const nodes = [...document.querySelectorAll('button, [role="button"], [title], [aria-label]')];
    const hit = nodes.find((el) => el.getClientRects().length > 0
      && [el.getAttribute('title'), el.getAttribute('aria-label')].some(label => label === '设置' || label === '打开设置'));
    if (hit) { hit.click(); return (hit.getAttribute('title') || hit.getAttribute('aria-label')); }
    window.dispatchEvent(new CustomEvent('linger:open-settings')); return 'profile settings event';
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

  const motion = await page.evaluate(async () => {
    const calls=[];const original=window.lingerInteractions?.view;
    if(original)window.lingerInteractions.view=(el,key,options)=>{const a=original(el,key,options);calls.push({class:el?.className,key,animated:!!a});return a;};
    const tabs=[...document.querySelectorAll('.settings-drawer .base-tabs__item')];
    const body=document.querySelector('.settings-drawer .linger-ui-drawer__body');
    tabs[1].click();await new Promise(requestAnimationFrame);await new Promise(requestAnimationFrame);
    const visible=()=>[...body.children].slice(1).find(el=>getComputedStyle(el).display!=='none');
    const target=visible(),a=target.getAnimations().find(a=>a.id==='linger-view');
    if(!a)throw Error('Settings tab must glide to the selected page: '+JSON.stringify({api:typeof original,calls,children:[...body.children].map(el=>({class:el.className,display:getComputedStyle(el).display,animations:el.getAnimations().map(a=>a.id)}))}));
    a.pause();a.currentTime=100;
    tabs[0].click();await new Promise(requestAnimationFrame);await new Promise(requestAnimationFrame);
    const b=visible().getAnimations().find(a=>a.id==='linger-view');
    const result={entered:!!b,cancelled:a.playState==='idle'};b?.finish();window.lingerInteractions.view=original;return result;
  });
  if(!motion.entered||!motion.cancelled)throw Error('Settings motion failed: '+JSON.stringify(motion));
  console.log('Settings tab motion: entered and reversed without stale animations');

  // ---- 「回复提醒音」块（默认的「会话设置」页，在「内容发送快捷键」之下）----
  const soundText = () => page.evaluate(() => {
    const g = document.querySelector('.settings-drawer .linger-reply-sound');
    if (!g) return null;
    const btn = (label) => [...g.querySelectorAll('button')].find((b) => b.textContent.includes(label));
    const reset = btn('恢复默认');
    return {
      label: (g.querySelector('label') || {}).textContent || '',
      pathText: (g.querySelector('.linger-reply-sound__path') || {}).textContent || '',
      status: ((g.querySelector('.linger-reply-sound__status') || {}).textContent || '').trim(),
      resetDisabled: reset ? (reset.disabled || reset.getAttribute('aria-disabled') === 'true' || reset.className.includes('disabled')) : null,
      hasSwitch: !!g.querySelector('.base-switch__core, .base-switch'),
    };
  });
  const clickSoundButton = (label) => page.evaluate((label) => {
    const g = document.querySelector('.settings-drawer .linger-reply-sound');
    const b = g && [...g.querySelectorAll('button')].find((x) => x.textContent.includes(label));
    if (!b) return false;
    b.click();
    return true;
  }, label);
  const playCalls = () => page.evaluate(() =>
    (window.__calls || []).filter((c) => c[0] === 'play_reply_sound').map((c) => (c[1] || {}).path));

  const sound0 = await soundText();
  console.log('回复提醒音块初始 =', JSON.stringify(sound0));
  await page.screenshot({ path: path.join(OUT, '1b-reply-sound.png') });
  if (!sound0) throw new Error('「回复提醒音」块没渲染出来');
  const soundInitialOk = sound0.label.trim() === '回复提醒音' && sound0.hasSwitch
    && sound0.pathText.includes('内置提示音') && sound0.resetDisabled === true && sound0.status === '';

  // 试听（未选文件）→ play_reply_sound 收到 path:''，状态行说的是内置音。
  const played1 = await clickSoundButton('试听');
  await sleep(300);
  const sound1 = await soundText();
  // 选文件 → 路径落到 span 上，且当场再试听一次（收到刚选的路径）。
  const picked = await clickSoundButton('选择 WAV 文件');
  await sleep(400);
  const sound2 = await soundText();
  // 恢复默认 → 路径回到内置音，按钮回到禁用。
  const reset = await clickSoundButton('恢复默认');
  await sleep(300);
  const sound3 = await soundText();
  // 再选一次，让保存载荷里带着路径；再拨一下开关，让载荷里 replySoundEnabled 变成 false。
  await clickSoundButton('选择 WAV 文件');
  await sleep(400);
  const soundToggled = await page.evaluate(() => {
    const g = document.querySelector('.settings-drawer .linger-reply-sound');
    const core = g && (g.querySelector('.base-switch__core') || g.querySelector('.base-switch'));
    if (!core) return false;
    core.click();
    return true;
  });
  await sleep(200);
  const plays = await playCalls();
  console.log('试听调用 path 序列 =', JSON.stringify(plays));
  console.log('试听后 =', JSON.stringify(sound1), '| 选文件后 =', JSON.stringify(sound2), '| 恢复默认后 =', JSON.stringify(sound3));
  await page.screenshot({ path: path.join(OUT, '1c-reply-sound-picked.png') });
  const soundFlowOk = played1 && picked && reset && soundToggled
    && sound1 && sound1.status === '已播放内置提示音'
    && sound2 && sound2.pathText.trim() === PICKED_WAV && sound2.status === '已播放所选文件' && sound2.resetDisabled === false
    && sound3 && sound3.pathText.includes('内置提示音') && sound3.resetDisabled === true && /已恢复内置提示音/.test(sound3.status)
    && plays.length === 3 && plays[0] === '' && plays[1] === PICKED_WAV && plays[2] === PICKED_WAV;
  if (!soundInitialOk || !soundFlowOk) console.log('回复提醒音断言失败：initial=' + soundInitialOk + ' flow=' + soundFlowOk);

  // ---- 左栏 tab 顺序：原「其它」页拆成「手机同步 / 外观 / 其它」三页 ----
  const EXPECTED_TABS = ['会话设置', 'Cursor 集成', '版本和服务', '账号管理', '客户端管理', '客户端账号', '手机同步', '外观'];
  const tabTexts = await page.evaluate(() =>
    [...document.querySelectorAll('.settings-drawer .base-tabs__item')].map((t) => t.textContent.trim()));
  console.log('tab 序列 =', JSON.stringify(tabTexts));
  const tabsOk = JSON.stringify(tabTexts) === JSON.stringify(EXPECTED_TABS);
  if (!tabsOk) console.log('tab 序列断言失败：期望 ' + JSON.stringify(EXPECTED_TABS));

  // 页面板全都在 DOM 里（v-show），所以「块在不在这一页」要看可见性，不能只查 label 存在。
  const clickTab = (name) => page.evaluate((name) => {
    const tabs = [...document.querySelectorAll('.settings-drawer .base-tabs__item')];
    const t = tabs.find((x) => x.textContent.trim() === name);
    if (!t) return false;
    t.click();
    return true;
  }, name);
  const visibleLabels = () => page.evaluate(() =>
    [...document.querySelectorAll('.settings-drawer label')]
      .filter((l) => l.getClientRects().length > 0)
      .map((l) => l.textContent.trim()));
  const activeTab = () => page.evaluate(() =>
    ((document.querySelector('.settings-drawer .base-tabs__item.active') || {}).textContent || '').trim());
  const pageOnlyHas = (labels, want, forbid) =>
    want.every((w) => labels.includes(w)) && forbid.every((f) => !labels.includes(f));

  // 切「手机同步」tab：只见手机同步块。
  await clickTab('手机同步');
  await sleep(500);
  const mobileLabels = await visibleLabels();
  console.log('「手机同步」页可见 label =', JSON.stringify(mobileLabels), '| active =', await activeTab());
  await page.screenshot({ path: path.join(OUT, '2-mobile-tab.png') });
  const hasBlock = mobileLabels.includes('手机同步');
  if (!hasBlock) throw new Error('「手机同步」块没渲染出来');
  const mobilePageOk = pageOnlyHas(mobileLabels, ['手机同步'],
    ['字体设置', '界面配色', '窗口背景', '显示广告推荐', 'Windows 中文乱码修复（UTF-8 码页）']);

  // 切「外观」tab：字体 / 配色 / 背景三块，手机同步与广告不在。
  await clickTab('外观');
  await sleep(400);
  const appearanceLabels = await visibleLabels();
  console.log('「外观」页可见 label =', JSON.stringify(appearanceLabels), '| active =', await activeTab());
  await page.screenshot({ path: path.join(OUT, '2b-appearance-tab.png') });
  const appearancePageOk = pageOnlyHas(appearanceLabels, ['字体设置', '界面配色', '窗口背景'],
    ['手机同步', '显示广告推荐', 'Windows 中文乱码修复（UTF-8 码页）']);
  const appearancePreviews = await page.evaluate(() => {
    const widthsFillCards = selector => [...document.querySelectorAll(selector)].every(preview => {
      const card = preview.parentElement;
      const style = getComputedStyle(card);
      const contentWidth = card.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight);
      return Math.abs(preview.getBoundingClientRect().width - contentWidth) < 2;
    });
    const palettes = [...document.querySelectorAll('.linger-ui-theme-option__swatches')].map(strip =>
      [...strip.children].map(swatch => getComputedStyle(swatch).backgroundColor));
    const backgrounds = [...document.querySelectorAll('.linger-ui-bg-option__preview')].map(preview => {
      const layer = getComputedStyle(preview, '::before');
      return { image: layer.backgroundImage, opacity: layer.opacity };
    });
    return {
      fillsCards: widthsFillCards('.linger-ui-theme-option__swatches') && widthsFillCards('.linger-ui-bg-option__preview'),
      palettes,
      backgrounds,
    };
  });
  assert.ok(appearancePreviews.fillsCards, 'Preview rows fill the cards');
  assert.equal(appearancePreviews.palettes.length, 7);
  assert.ok(appearancePreviews.palettes.every(colors => colors.length === 4 && colors.every(color => color.startsWith('rgb('))));
  assert.equal(new Set(appearancePreviews.palettes.map(colors => colors.join())).size, 7);
  const [noBackground, ...backgrounds] = appearancePreviews.backgrounds;
  const customBackground = backgrounds.pop();
  assert.equal(noBackground.image, 'none');
  assert.equal(customBackground.image, 'none');
  assert.equal(backgrounds.length, 4);
  assert.ok(backgrounds.every(({ image, opacity }) => image.startsWith('url(') && opacity === '1'));
  assert.equal(new Set(backgrounds.map(({ image }) => image)).size, 4);

  // Removed account management and promotion must stay absent even with showAd=true in old settings.
  const otherPageOk = !tabTexts.includes('其它') && !tabTexts.includes('Cursor 账号')
    && await page.$('.linger-ui-marquee-wrap') === null
    && !await page.evaluate(()=>document.querySelector('.settings-drawer').textContent.includes('显示广告推荐'));
  if (!mobilePageOk || !appearancePageOk || !otherPageOk) throw Error('Settings cleanup or panel ownership failed');

  // 回到「手机同步」页走原来的拨开关 / 配对 / 中继 / 保存流程。
  await clickTab('手机同步');
  await sleep(400);

  // 开开关（点我块里的 BaseSwitch），再点「打开配对页」（未运行 → 提示文案）。
  const toggled = await page.evaluate(() => {
    const labels = [...document.querySelectorAll('.settings-drawer label')];
    const group = labels.find((l) => l.textContent.trim() === '手机同步')?.parentElement;
    if (!group) return 'no-group';
    // BaseSwitch 渲染成 .base-switch > .base-switch__core（结构见上次 dump）。
    // 点一次 core；Vue 的 DOM 更新是异步的，翻没翻以 update_settings 载荷为准。
    const core = group.querySelector('.base-switch__core') || group.querySelector('.base-switch');
    if (!core) return 'no-switch';
    core.click();
    return 'clicked .base-switch__core';
  });
  console.log('toggle =', toggled);
  await sleep(200);
  const pairClick = await page.evaluate(() => {
    const btns = [...document.querySelectorAll('.settings-drawer button')];
    const b = btns.find((x) => x.textContent.includes('打开配对页'));
    if (!b) return false;
    b.click();
    return true;
  });
  console.log('pair button =', pairClick);
  await sleep(400);
  const statusText = await page.evaluate(() => {
    const labels = [...document.querySelectorAll('.settings-drawer label')];
    const group = labels.find((l) => l.textContent.trim() === '手机同步')?.parentElement;
    return group ? group.textContent.replace(/\s+/g, ' ').slice(0, 300) : '';
  });
  console.log('块内文案 =', statusText);
  await page.screenshot({ path: path.join(OUT, '3-toggled.png') });

  // 远程地址内置且不展示。保存时不应出现手填地址。
  const relayHidden = await page.evaluate(() => {
    const relay = document.querySelector('.settings-drawer .linger-mobile-relay');
    if (!relay) return 'no-relay-block';
    const urlInput = relay.querySelector('input[placeholder*="中继地址"]');
    if (!urlInput) return 'url-input-missing';
    return urlInput.hidden ? 'hidden' : 'visible';
  });
  console.log('relay url input =', relayHidden);
  // 「检查中继连接」在未运行时要给出可读提示，而不是报错。
  const checkClicked = await page.evaluate(() => {
    const btns = [...document.querySelectorAll('.settings-drawer .linger-mobile-relay button')];
    const b = btns.find((x) => x.textContent.includes('检查中继连接'));
    if (!b) return false;
    b.click();
    return true;
  });
  await sleep(400);
  const relayStatus = await page.evaluate(() => {
    const relay = document.querySelector('.settings-drawer .linger-mobile-relay');
    return relay ? relay.textContent.replace(/\s+/g, ' ').slice(0, 300) : '';
  });
  console.log('check button =', checkClicked, '| 中继块文案 =', relayStatus);
  await page.screenshot({ path: path.join(OUT, '3b-relay.png') });

  // 保存 → update_settings 必须带 mobileSyncEnabled:true、token 键还在、中继两键 trim 后透传。
  await page.evaluate(() => {
    const btns = [...document.querySelectorAll('.settings-drawer .linger-ui-drawer__footer button')];
    const save = btns.find((x) => x.textContent.includes('保存'));
    if (save) save.click();
  });
  await sleep(700);
  const saved = await page.evaluate(() => {
    const call = window.__calls.filter((c) => c[0] === 'update_settings').pop();
    if (!call) return null;
    const s = call[1] && (call[1].settings || call[1]);
    return {
      mobileSyncEnabled: s ? s.mobileSyncEnabled : undefined,
      mobileSyncPort: s ? s.mobileSyncPort : undefined,
      hasTokenKey: s ? Object.prototype.hasOwnProperty.call(s, 'mobileSyncToken') : false,
      mobileRelayUrl: s ? s.mobileRelayUrl : undefined,
      mobileRelaySecret: s ? s.mobileRelaySecret : undefined,
      mobileAccountEmail: s ? s.mobileAccountEmail : undefined,
      mobileAccountSession: s ? s.mobileAccountSession : undefined,
      hasPassword: s ? Object.prototype.hasOwnProperty.call(s, 'password') : false,
      replySoundEnabled: s ? s.replySoundEnabled : undefined,
      replySoundPath: s ? s.replySoundPath : undefined,
    };
  });
  console.log('update_settings 载荷 =', JSON.stringify(saved));
  await page.screenshot({ path: path.join(OUT, '4-saved.png') });

  console.log('---- problems ----');
  console.log(problems.length ? problems.join('\n') : '（无）');
  await browser.close();
  server.close();

  const relayOk = saved && saved.mobileRelayUrl === ''
    && relayHidden === 'hidden'
    && saved.mobileAccountEmail === 'owner@example.com'
    && saved.mobileAccountSession === 'session-smoke'
    && saved.hasPassword === false
    && checkClicked && /还没在运行|已连接|发送验证码/.test(relayStatus)
    && !/thinkerly|中继地址/.test(relayStatus);
  if (!relayOk) console.log('relay 断言失败：期望载荷带中继地址、邮箱和会话，且不带密码');
  // 开关被拨过一次（默认开 → 关），路径是第二次选的那个。
  const soundSavedOk = saved && saved.replySoundEnabled === false && saved.replySoundPath === PICKED_WAV;
  if (!soundSavedOk) console.log('回复提醒音载荷断言失败：期望 replySoundEnabled=false replySoundPath=' + PICKED_WAV);
  const pass = saved && saved.mobileSyncEnabled === true && saved.mobileSyncPort === 7802 && saved.hasTokenKey && relayOk
    && soundInitialOk && soundFlowOk && soundSavedOk
    && tabsOk && mobilePageOk && appearancePageOk && otherPageOk;
  console.log(pass ? 'SETTINGS SMOKE PASS' : 'SETTINGS SMOKE FAIL');
  process.exit(pass ? 0 : 1);
})().catch(async (e) => { console.error('SMOKE FAIL:', e.message); await ownedBrowser?.close(); server.closeAllConnections(); server.close(); process.exitCode=1; });
