// 用户头像的真渲染冒烟：起静态服务托管 frontend/（真 chunk 真样式 真 SVG），把 Tauri IPC
// 桩在页面里，用 puppeteer-core 驱动 Edge，验两件事：
//   1. 对话里「你」那一侧的气泡头像，在 settings.avatar 四种取值下都真加载出来了：
//      空串（后端默认）/ 原版遗留 /avatars/avatar_29.jpeg / 内置 /avatars/linger-07.svg / data URI
//   2. 设置 → 会话设置：预览 = 已保存值；「更换头像」24 格全加载、active 落对；点一格 →
//      预览变、保存载荷对；「上传本地图片」→ 预览变成 data URI、体积在上限内、保存载荷带它
// 全程 /avatars/ 下不许有一个 404。截图落在 %TEMP%\linger-avatar-shots（或第一个参数）。
//
// 桩与 settings-smoke.cjs 同一套；这里的 get_state 多塞一条会话（一条 user + 一条 assistant），
// 不然主区是「等待 Agent 发起对话」的空态，看不到气泡。
'use strict';
const http = require('http');
const fs = require('fs');
const path = require('path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe', 'node_modules', 'puppeteer-core'));

const root = path.join(__dirname, '..', 'frontend');
const OUT = process.argv[2] || path.join(process.env.TEMP, 'linger-avatar-shots');
fs.mkdirSync(OUT, { recursive: true });
const PORT = 8933;

const DEFAULT_AVATAR = '/avatars/linger-01.svg';
const BUILTIN_COUNT = 24;
const builtin = (i) => '/avatars/linger-' + String(i).padStart(2, '0') + '.svg';

const baseSettings = {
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
  replySoundEnabled: true, replySoundPath: '',
};
const now = Date.now();
const session = {
  id: 'mcp-1-1', title: '头像冒烟', pinned: false, pin_origin: null, workspace: null, payload: null,
  messages: [
    { id: 'm1', role: 'user', ts: now - 60_000, body: '这一条是用户说的，左边（右侧）该有我的头像。' },
    { id: 'm2', role: 'assistant', ts: now - 30_000, body: '这一条是助手说的，头像是内联的 SVG。' },
  ],
};
const activation = {
  activated: true, recoverable: false, message: '', status: 'active', tier: 'pro',
  trialActive: false, expiresAt: null,
  identity: { id: 'dev', email: 'dev@local', displayName: 'Dev' },
};
const emptyWait = {
  queueLength: 0, activeSessionId: null, front: null, sessionMeta: null, pendingWaits: [],
  sessionQueueCounts: {}, sessionRuntimeStatuses: {}, cursorComposerStatuses: {},
};
function responsesFor(avatar) {
  const settings = { ...baseSettings, avatar };
  return {
    get_activation_status: activation,
    activation_redeem_invite_code: activation,
    recover_activation: activation,
    get_close_eligibility: { canClose: true },
    get_launch_color_theme: { mode: 'dark', theme: 'dark', accent: '#4f8cff' },
    get_state: {
      sessions: [session], activeSessionId: session.id, settings,
      bridgeConnected: false, waitSnapshot: emptyWait, rulesStatus: null,
    },
    get_local_settings: settings,
    update_settings: null,
    mobile_sync_status: {
      enabled: false, portSetting: 7802, running: false, boundPort: null,
      clientCount: 0, pairUrl: null, appUrl: null,
      relay: { configured: false, url: null, online: false, lastError: null, remoteUrl: null },
    },
    mobile_sync_open_pair: { opened: true, existed: false },
    pick_reply_sound_file: '',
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
}

const stubJs = (avatar) => `
window.__calls = [];
(function () {
  var responses = ${JSON.stringify(responsesFor(avatar))};
  var counter = 1;
  window.__TAURI_INTERNALS__ = {
    invoke: function (cmd, payload) {
      window.__calls.push([cmd, payload]);
      if (cmd === 'play_reply_sound') return Promise.resolve({ source: 'default' });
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

// 场景由 `/?avatar=…` 决定：同一进程里四种取值各起一次页面。
const server = http.createServer((req, res) => {
  const u = new URL(req.url, 'http://x');
  const p = decodeURIComponent(u.pathname);
  if (p === '/') {
    const avatar = u.searchParams.get('avatar') || '';
    let html = fs.readFileSync(path.join(root, 'index.html'), 'utf8');
    html = html.replace('<head>', '<head><script>' + stubJs(avatar) + '</script>');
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
const failures = [];
const check = (label, ok, detail) => {
  if (!ok) failures.push(label + (detail !== undefined ? '：' + (typeof detail === 'string' ? detail : JSON.stringify(detail)) : ''));
};

(async () => {
  await new Promise((r) => server.listen(PORT, '127.0.0.1', r));
  const browser = await puppeteer.launch({
    executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
    headless: 'new',
    args: ['--no-first-run', '--disable-gpu', '--window-size=1280,860'],
  });
  const page = await browser.newPage();
  await page.setViewport({ width: 1280, height: 820 });

  const problems = [];
  page.on('pageerror', (e) => problems.push('pageerror: ' + e.message));
  page.on('console', (m) => { if (m.type() === 'error') problems.push('console.error: ' + m.text()); });
  page.on('response', (r) => { if (r.status() >= 400) problems.push('http ' + r.status() + ' ' + r.url()); });
  page.on('requestfailed', (r) => problems.push('requestfailed: ' + r.url() + ' ' + (r.failure() || {}).errorText));
  const avatar404s = () => problems.filter((x) => /^http 4\d\d .*\/avatars\//.test(x) || /^requestfailed: .*\/avatars\//.test(x));

  const open = async (avatar) => {
    await page.goto('http://127.0.0.1:' + PORT + '/?avatar=' + encodeURIComponent(avatar), { waitUntil: 'networkidle2', timeout: 20000 }).catch(() => {});
    await sleep(900);
  };
  // 等图真的加载完（naturalWidth > 0），最多等 wait 毫秒。
  const imgState = (selector) => page.evaluate((sel) => {
    const img = document.querySelector(sel);
    if (!img) return null;
    return { src: img.getAttribute('src') || '', currentSrc: img.currentSrc || '', complete: img.complete, naturalWidth: img.naturalWidth };
  }, selector);
  const waitLoaded = async (selector, wait = 4000) => {
    const until = Date.now() + wait;
    let s = null;
    while (Date.now() < until) {
      s = await imgState(selector);
      if (s && s.complete && s.naturalWidth > 0) return s;
      await sleep(120);
    }
    return s;
  };
  const endsWith = (s, tail) => typeof s === 'string' && s.endsWith(tail);

  // ---- 1. 对话气泡：四种 settings.avatar ----------------------------------------
  const USER_IMG = '.linger-ui-msg-row.user img.linger-ui-avatar';
  const ASSISTANT_IMG = '.linger-ui-msg-row.assistant img.linger-ui-avatar';
  // data URI 场景用的图在页面里现画，不往仓库塞 base64。
  await open('');
  const tinyDataUri = await page.evaluate(() => {
    const c = document.createElement('canvas'); c.width = 16; c.height = 16;
    const x = c.getContext('2d'); x.fillStyle = '#e11d48'; x.fillRect(0, 0, 16, 16);
    x.fillStyle = '#fff'; x.fillRect(4, 4, 8, 8);
    return c.toDataURL('image/png');
  });
  const scenarios = [
    { name: '空串（后端默认）', avatar: '', expect: (s) => endsWith(s.currentSrc, DEFAULT_AVATAR) },
    { name: '原版遗留 avatar_29.jpeg', avatar: '/avatars/avatar_29.jpeg', expect: (s) => endsWith(s.currentSrc, DEFAULT_AVATAR) },
    { name: '内置 linger-07', avatar: builtin(7), expect: (s) => endsWith(s.currentSrc, builtin(7)) },
    { name: 'data URI', avatar: tinyDataUri, expect: (s) => s.src === tinyDataUri },
  ];
  for (const [i, sc] of scenarios.entries()) {
    await open(sc.avatar);
    const user = await waitLoaded(USER_IMG);
    const assistant = await imgState(ASSISTANT_IMG);
    console.log(`气泡场景 ${i + 1}「${sc.name}」 user =`, JSON.stringify(user && { ...user, src: user.src.slice(0, 60) }), '| assistant.src =', assistant && assistant.src.slice(0, 40));
    await page.screenshot({ path: path.join(OUT, `1-bubble-${i + 1}.png`) });
    check(`气泡场景「${sc.name}」用户头像没渲染出来`, !!user, user);
    if (user) {
      check(`气泡场景「${sc.name}」用户头像 src 不对`, sc.expect(user), user.currentSrc || user.src);
      check(`气泡场景「${sc.name}」用户头像没加载成功（naturalWidth=0）`, user.naturalWidth > 0, user);
    }
    check(`气泡场景「${sc.name}」助手头像被动了`, !!assistant && assistant.src.startsWith('data:image/svg+xml'), assistant && assistant.src.slice(0, 40));
  }
  check('对话阶段 /avatars/ 下有 404', avatar404s().length === 0, avatar404s());

  // ---- 2. 设置 → 会话设置 -------------------------------------------------------
  await open(builtin(7));
  const opened = await page.evaluate(() => {
    const nodes = [...document.querySelectorAll('button, [role="button"], [title], [aria-label]')];
    const hit = nodes.find((el) => ((el.getAttribute('title') || '') + (el.getAttribute('aria-label') || '')).includes('设置'));
    if (hit) { hit.click(); return true; }
    window.dispatchEvent(new CustomEvent('linger:open-settings')); return true;
  });
  const drawer = await page.waitForSelector('.settings-drawer', { timeout: 6000 }).then(() => true).catch(() => false);
  console.log('settings entry =', opened, '| drawer =', drawer);
  if (!drawer) throw new Error('设置抽屉没打开');
  await sleep(500);

  const PREVIEW = '.settings-drawer img.linger-avatar-preview';
  const preview0 = await waitLoaded(PREVIEW);
  console.log('预览（已保存 linger-07）=', JSON.stringify(preview0));
  check('预览没渲染', !!preview0);
  check('预览没显示已保存的那张（重开设置应看到 linger-07）', preview0 && endsWith(preview0.currentSrc, builtin(7)), preview0);
  check('预览没加载成功', preview0 && preview0.naturalWidth > 0, preview0);
  await page.screenshot({ path: path.join(OUT, '2-settings-preview.png') });

  const clickInDrawer = (label) => page.evaluate((label) => {
    const b = [...document.querySelectorAll('.settings-drawer button')].find((x) => x.textContent.includes(label));
    if (!b) return false;
    b.click();
    return true;
  }, label);
  // 选择框是另一个 modal，不在 .settings-drawer 里。
  const tiles = () => page.evaluate(() => [...document.querySelectorAll('img.linger-ui-avatar-option')].map((img) => ({
    src: img.getAttribute('src') || '', active: img.classList.contains('active'),
    custom: img.classList.contains('linger-avatar-picker__custom'), complete: img.complete, naturalWidth: img.naturalWidth,
  })));
  const pickerOpen = () => page.evaluate(() => document.querySelectorAll('img.linger-ui-avatar-option').length > 0);
  // 关选择框走 Transition 的 leave，DOM 要晚一两帧才拆；给它最多 1.5s。
  const waitPickerClosed = async () => {
    for (let t = 0; t < 10; t++) {
      if (!(await pickerOpen())) return true;
      await sleep(150);
    }
    return false;
  };
  const clickPickerButton = (label) => page.evaluate((label) => {
    const b = [...document.querySelectorAll('button')].find((x) => x.textContent.includes(label) && x.closest('.settings-drawer') === null);
    if (!b) return false;
    b.click();
    return true;
  }, label);

  check('没找到「更换头像」按钮', await clickInDrawer('更换头像'));
  await sleep(400);
  let grid = [];
  for (let t = 0; t < 30; t++) {
    grid = await tiles();
    if (grid.length === BUILTIN_COUNT && grid.every((g) => g.complete && g.naturalWidth > 0)) break;
    await sleep(120);
  }
  console.log('选择框格数 =', grid.length, '| 全加载 =', grid.every((g) => g.naturalWidth > 0), '| active =', grid.filter((g) => g.active).map((g) => g.src));
  await page.screenshot({ path: path.join(OUT, '3-picker.png') });
  check(`选择框不是 ${BUILTIN_COUNT} 格`, grid.length === BUILTIN_COUNT, grid.length);
  check('选择框里有格没加载出来', grid.every((g) => g.complete && g.naturalWidth > 0), grid.filter((g) => !(g.naturalWidth > 0)).map((g) => g.src));
  check('选择框里有格不是内置路径', grid.every((g, i) => g.src === builtin(i + 1)), grid.map((g) => g.src).slice(0, 5));
  check('active 没落在已保存的 linger-07 上', grid.filter((g) => g.active).map((g) => g.src).join() === builtin(7), grid.filter((g) => g.active).map((g) => g.src));
  check('已保存的是内置头像时不该出现自定义那一格', grid.every((g) => !g.custom));
  check('选择框里没有「上传本地图片」按钮', await page.evaluate(() =>
    [...document.querySelectorAll('button')].some((x) => x.textContent.includes('上传本地图片') && x.closest('.settings-drawer') === null)));
  check('选择框里没有格式提示', await page.evaluate(() => !!document.querySelector('.linger-avatar-picker__hint')));

  // 点第 3 格 → 关选择框 → 预览变。
  await page.evaluate((src) => {
    const img = [...document.querySelectorAll('img.linger-ui-avatar-option')].find((x) => x.getAttribute('src') === src);
    if (img) img.click();
  }, builtin(3));
  const closedAfterPick = await waitPickerClosed();
  const preview3 = await waitLoaded(PREVIEW);
  console.log('点第 3 格后 预览 =', JSON.stringify(preview3), '| 选择框已关 =', closedAfterPick);
  check('点了一格选择框没关', closedAfterPick);
  check('点第 3 格后预览没跟着变', preview3 && endsWith(preview3.currentSrc, builtin(3)), preview3);
  await page.screenshot({ path: path.join(OUT, '4-picked-03.png') });

  // 保存 → update_settings.avatar。
  await page.evaluate(() => {
    const save = [...document.querySelectorAll('.settings-drawer .linger-ui-drawer__footer button')].find((x) => x.textContent.includes('保存'));
    if (save) save.click();
  });
  await sleep(700);
  const lastSaved = () => page.evaluate(() => {
    const call = window.__calls.filter((c) => c[0] === 'update_settings').pop();
    if (!call) return null;
    const s = call[1] && (call[1].settings || call[1]);
    return s ? { avatar: s.avatar, chatNickname: s.chatNickname } : null;
  });
  const saved1 = await lastSaved();
  console.log('保存载荷 1 =', JSON.stringify(saved1));
  check('保存载荷里 avatar 不是刚点的 linger-03', saved1 && saved1.avatar === builtin(3), saved1);

  // ---- 3. 上传本地图片 ----------------------------------------------------------
  // 要一张真 PNG 文件：截当前页面一块下来就是。
  const pngPath = path.join(OUT, 'upload-source.png');
  await page.screenshot({ path: pngPath, clip: { x: 0, y: 0, width: 300, height: 180 } });
  const reopened = await page.evaluate(() => {
    const nodes = [...document.querySelectorAll('button, [role="button"], [title], [aria-label]')];
    const hit = nodes.find((el) => ((el.getAttribute('title') || '') + (el.getAttribute('aria-label') || '')).includes('设置'));
    if (hit) { hit.click(); return true; }
    window.dispatchEvent(new CustomEvent('linger:open-settings')); return true;
  });
  check('保存后重开设置失败', reopened && await page.waitForSelector('.settings-drawer', { timeout: 6000 }).then(() => true).catch(() => false));
  await sleep(500);
  check('重开后没找到「更换头像」', await clickInDrawer('更换头像'));
  await sleep(400);
  const fileInput = await page.$('input.linger-avatar-picker__file');
  check('选择框里没有隐藏的文件 input', !!fileInput);
  if (fileInput) {
    await fileInput.uploadFile(pngPath);
    // uploadFile 会派发 change；处理是异步的（解码 + canvas），等预览变成 data URI。
    let up = null;
    for (let t = 0; t < 40; t++) {
      up = await imgState(PREVIEW);
      if (up && up.src.startsWith('data:image/')) break;
      await sleep(150);
    }
    const upLoaded = await waitLoaded(PREVIEW);
    const closedAfterUpload = await waitPickerClosed();
    console.log('上传后 预览 src 前缀 =', up && up.src.slice(0, 30), '| 长度 =', up && up.src.length, '| naturalWidth =', upLoaded && upLoaded.naturalWidth, '| 选择框已关 =', closedAfterUpload);
    check('上传后预览没变成 data URI', up && up.src.startsWith('data:image/'), up && up.src.slice(0, 40));
    check('上传结果不是 webp 也不是 png', up && /^data:image\/(webp|png);base64,/.test(up.src), up && up.src.slice(0, 30));
    check('上传结果超过 40KB（没缩到 128px？）', up && up.src.length <= 40 * 1024, up && up.src.length);
    check('上传后的预览没加载成功', upLoaded && upLoaded.naturalWidth > 0, upLoaded);
    check('上传成功后选择框没关', closedAfterUpload);
    await page.screenshot({ path: path.join(OUT, '5-uploaded.png') });

    // 再开选择框：第一格该是当前这张自定义图，且 active。
    await clickInDrawer('更换头像');
    await sleep(400);
    const grid2 = await tiles();
    console.log('自定义后选择框格数 =', grid2.length, '| 首格 custom =', grid2[0] && grid2[0].custom, '| 首格 active =', grid2[0] && grid2[0].active);
    check(`自定义后选择框不是 ${BUILTIN_COUNT + 1} 格`, grid2.length === BUILTIN_COUNT + 1, grid2.length);
    check('自定义那一格没排在最前 / 没 active', grid2[0] && grid2[0].custom && grid2[0].active && grid2[0].src === (up && up.src));
    check('自定义那一格没加载出来', grid2[0] && grid2[0].naturalWidth > 0);
    check('有内置格被误标 active', grid2.slice(1).every((g) => !g.active));
    await page.screenshot({ path: path.join(OUT, '6-picker-with-custom.png') });
    await clickPickerButton('关闭');
    await sleep(300);

    await page.evaluate(() => {
      const save = [...document.querySelectorAll('.settings-drawer .linger-ui-drawer__footer button')].find((x) => x.textContent.includes('保存'));
      if (save) save.click();
    });
    await sleep(700);
    const saved2 = await lastSaved();
    console.log('保存载荷 2 avatar 前缀 =', saved2 && String(saved2.avatar).slice(0, 30));
    check('保存载荷里没带上传的 data URI', saved2 && saved2.avatar === (up && up.src));
    check('保存载荷里 data URI 被拼上了 /avatars/ 前缀', !(saved2 && String(saved2.avatar).startsWith('/avatars/data:')));

    // 用这个 data URI 当已保存值重开一页：气泡与预览都得是它。
    if (up && up.src) {
      await open(up.src);
      const bubble = await waitLoaded(USER_IMG);
      check('保存的自定义头像重开后气泡没显示它', bubble && bubble.src === up.src && bubble.naturalWidth > 0, bubble && { ...bubble, src: bubble.src.slice(0, 40) });
      await page.screenshot({ path: path.join(OUT, '7-bubble-custom.png') });
    }
  }

  check('设置阶段 /avatars/ 下有 404', avatar404s().length === 0, avatar404s());

  console.log('---- problems（/avatars/ 之外的是既有噪音，只列不判）----');
  console.log(problems.length ? problems.join('\n') : '（无）');
  await browser.close();
  server.close();

  if (failures.length) {
    console.error('AVATAR SMOKE FAIL:\n- ' + failures.join('\n- '));
    process.exit(1);
  }
  console.log('AVATAR SMOKE PASS');
  process.exit(0);
})().catch(async (e) => { console.error('SMOKE FAIL:', e.stack || e.message); process.exit(1); });
