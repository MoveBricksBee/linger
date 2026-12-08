// Isolated browser fixture: real desktop chunks/styles, mocked Tauri; no live chats.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
const root = path.resolve(__dirname, '../frontend');
const out = process.argv[2] && path.resolve(process.argv[2]);
if (out) fs.mkdirSync(out, { recursive: true });
const settings = {
  autoRenew: true, agentTimeoutMin: 10, renewBeforeMin: 1, backendTimeoutMin: 15,
  maxMessages: 200, deletedSessionsLimit: 50, composerModelPollMs: 5000,
  autoCollapseLongMessages: true, avatar: '', chatNickname: '', chatWsUrl: '',
  fontFamily: 'system', fontSize: 14, colorTheme: 'dark', sendShortcut: 'enter',
  messageBackgroundPreset: 'none', messageBackgroundOpacity: 1,
  autoReplyEnabled: false, autoReplySessions: {}, followupEnabled: true, followupInsertMode: 'replace',
  globalPayload: { enabled: false, position: 'suffix', text: '' }, mobileSyncEnabled: false,
  mobileSyncPort: 7802, replySoundEnabled: false,
  mobileAccountEmail: 'fixture@example.test', mobileAccountSession: 'fixture-session',
};
const session = {
  id: 'mcp-hold-fixture', title: '推荐指令长按', pinned: false, workspace: null,
  messages: [
    { id: 'u1', role: 'user', ts: Date.now() - 2000, body: '检查推荐指令交互' },
    { id: 'a1', role: 'assistant', ts: Date.now(), body: '已完成交互调整。',
      followups: ['检查长按填入效果', '运行推荐指令回归'] },
  ],
};
const otherSession = { ...session, id: 'mcp-hold-other', title: '另一条会话' };
const responses = {
  get_activation_status: { activated: true, status: 'active', tier: 'pro', trialActive: false,
    identity: { id: 'dev', email: 'dev@local', displayName: 'Dev' } },
  get_close_eligibility: { canClose: true },
  get_launch_color_theme: { mode: 'dark', theme: 'dark', accent: '#4f8cff' },
  get_state: { sessions: [session, otherSession], activeSessionId: session.id, settings, bridgeConnected: false,
    waitSnapshot: { queueLength: 0, activeSessionId: null, front: null, pendingWaits: [],
      sessionQueueCounts: {}, sessionRuntimeStatuses: {}, cursorComposerStatuses: {} } },
  get_local_settings: settings, get_recent_workspaces: [], cursor_list_accounts: [],
  list_modes: { modes: [] }, list_panel_config: { modes: [], appModes: [] },
  linger_list_models: { models: [], reason: '' }, auto_chat_get_progress: { clients: [], tasks: [] },
  auto_chat_get_port: 7801, auto_chat_get_confirm_fallback_seconds: 0,
  refund_get_state: { enabled: false, log: [] }, screen_get_state: { running: false },
  get_stable_machine_uid: 'fixture', linger_get_platform: 'windows', linger_get_encoding_status: { ok: true },
  overage_monitor_snapshot: { rows: [], enabled: 0 }, overage_monitor_enabled_count: 0,
  mobile_sync_status: { enabled: false, running: false, clientCount: 0,
    relay: { configured: false, online: false } }, submit_reply: true,
};
responses.get_access_identity_preview = responses.get_activation_status;
responses.recover_activation = responses.get_activation_status;
responses.get_access_auth_secret = { secret: '' };
const front = { requestId: 'hold-request', sessionId: session.id, message: '已完成交互调整。',
  followups: session.messages[1].followups, pendingCount: 1, expiresAt: Date.now() + 3600000 };
Object.assign(responses.get_state.waitSnapshot, { queueLength: 1, activeSessionId: session.id, front,
  pendingWaits: [front], sessionFronts: { [session.id]: front }, sessionQueueCounts: { [session.id]: 1 } });
const stub = `<script>
window.__calls = [];
window.__TAURI_INTERNALS__ = {
  invoke: async (cmd, args) => {
    window.__calls.push({cmd, args});
    const responses = ${JSON.stringify(responses)};
    return responses[cmd] ?? null;
  },
  transformCallback: (() => { let id = 0; return cb => { window['_cb' + ++id] = cb; return id; }; })(),
  metadata: {currentWindow:{label:'linger-authorized-main'},currentWebview:{label:'linger-authorized-main'}},
  plugins: {path:{sep:'/',delimiter:';'}}
};
</script>`;
const server = http.createServer((req, res) => {
  const pathname = decodeURIComponent(new URL(req.url, 'http://fixture').pathname);
  const file = path.resolve(root, '.' + (pathname === '/' ? '/index.html' : pathname));
  if (!file.startsWith(root + path.sep) || !fs.existsSync(file) || !fs.statSync(file).isFile()) {
    res.writeHead(404); res.end(); return;
  }
  const type = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.svg': 'image/svg+xml' };
  res.setHeader('Content-Type', (type[path.extname(file)] || 'application/octet-stream') + '; charset=utf-8');
  res.end(pathname === '/' ? fs.readFileSync(file, 'utf8').replace('<head>', '<head>' + stub) : fs.readFileSync(file));
});
(async () => {
  let browser;
  const errors = [], results = [];
  try {
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
      headless: true, args: ['--no-first-run', '--disable-gpu'] });
    const page = await browser.newPage();
    await page.setViewport({ width: 1280, height: 820 });
    page.setDefaultTimeout(8000);
    page.on('pageerror', error => errors.push(error.message));
    const chip = '.linger-ui-followup__chip';
    const input = '.linger-ui-composer__editable';
    const reset = async () => {
      await page.goto('http://127.0.0.1:' + server.address().port, { waitUntil: 'domcontentloaded' });
      await page.waitForSelector(chip, { visible: true });
      await page.$eval(input, el => { el.textContent = ''; el.dispatchEvent(new Event('input', { bubbles: true })); });
      await page.evaluate(() => { window.__calls.length = 0; });
    };
    const value = () => page.$eval(input, el => el.innerText);
    const sent = () => page.evaluate(() => window.__calls.filter(call => call.cmd === 'submit_reply').length);
    const start = async () => {
      await page.$eval(chip, el => el.scrollIntoView({ block: 'center', inline: 'nearest' }));
      const p = await page.$eval(chip, el => { const r = el.getBoundingClientRect();
        const x = r.x + r.width / 2, y = r.y + r.height / 2;
        return { x, y, hit: document.elementFromPoint(x, y)?.outerHTML.slice(0, 220) }; });
      assert.ok(p.hit?.includes('linger-ui-followup'), 'recommendation is clickable: ' + JSON.stringify(p));
      await page.mouse.move(p.x, p.y); await page.mouse.down(); return p;
    };
    const held = () => page.waitForSelector(chip + '.is-held');
    await reset();
    const text = await page.$eval(chip, el => el.textContent);
    await page.$eval(input, el => { el.textContent = '已有草稿'; el.dispatchEvent(new Event('input', { bubbles: true })); });
    await start();
    await pause(220);
    const progress = await page.$eval(chip, el => { const css = getComputedStyle(el, '::before');
      return { scale: new DOMMatrix(css.transform).a, animation: css.animationName, classes: el.className,
        perf: document.documentElement.dataset.perf }; });
    assert.ok(progress.scale > 0 && progress.scale < 1, 'hold shows partial progress: ' + JSON.stringify(progress));
    if (out) await page.screenshot({ path: path.join(out, 'desktop-holding.png') });
    await held(); await page.mouse.up();
    await page.waitForFunction((sel, text) => document.querySelector(sel).innerText === '已有草稿\n' + text, {}, input, text);
    assert.ok(await page.$eval(input, el => document.activeElement === el
      && el.closest('.linger-ui-composer__input-wrap').getAnimations().some(animation => animation.constructor === Animation)),
      'filled input focuses and plays completion feedback');
    assert.equal(await sent(), 0);
    await page.$eval(chip, el => el.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, detail: 1 })));
    assert.equal(await sent(), 0, 'compatibility click cannot send after a hold');
    results.push('mouse hold shows progress, preserves draft, focuses/animates input and suppresses release click');
    if (out) await page.screenshot({ path: path.join(out, 'desktop-filled.png') });

    await reset();
    const p = await start(); await page.mouse.move(p.x + 70, p.y); await pause(550); await page.mouse.up();
    assert.equal(await value(), ''); assert.equal(await sent(), 0);
    assert.equal(await page.$eval(chip, el => el.classList.contains('is-pressing')), false);
    results.push('drag cancels hold and never fills or sends');

    await reset(); await start(); await held();
    await page.$eval(chip, el => el.dispatchEvent(new PointerEvent('pointercancel', { bubbles: true })));
    await page.mouse.up(); assert.equal(await value(), ''); assert.equal(await sent(), 0);
    results.push('pointer cancellation cannot fill or send');

    await reset(); await start();
    await page.$eval('[data-session-id="mcp-hold-other"]', el => el.click());
    await pause(550); await page.mouse.up();
    assert.equal(await value(), ''); assert.equal(await sent(), 0);
    results.push('switching sessions while holding cannot fill or send into another conversation');

    await reset();
    await page.hover(chip);
    assert.ok(await page.$$eval(chip, buttons => buttons.every(el => el.matches('button')
      && el.childElementCount === 1 && el.firstElementChild.matches('.linger-ui-followup__text'))),
      'each recommendation is a single text button, including on hover');
    await page.focus(chip);
    await page.keyboard.down('Shift');
    await page.keyboard.press('Enter');
    await page.keyboard.up('Shift');
    await page.waitForFunction((sel, text) => document.querySelector(sel).innerText === text, {}, input, text);
    assert.equal(await sent(), 0);
    results.push('text-only buttons have no arrow; Shift+Enter fills the draft without sending');

    await reset(); await start(); await held(); await page.mouse.up();
    await page.focus(chip); await page.keyboard.press('Enter');
    await page.waitForFunction(() => window.__calls.some(call => call.cmd === 'submit_reply'));
    assert.equal(await sent(), 1);
    results.push('keyboard activation after a hold sends exactly once');

    await reset(); await page.click(chip);
    await page.waitForFunction(() => window.__calls.some(call => call.cmd === 'submit_reply'));
    assert.equal(await sent(), 1);
    results.push('short click sends immediately, exactly once');

    await reset(); await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
    await start();
    assert.equal(await page.$eval(chip, el => getComputedStyle(el, '::before').animationName), 'none');
    await held(); await page.mouse.up();
    await page.waitForFunction((sel, text) => document.querySelector(sel).innerText === text, {}, input, text);
    assert.equal(await page.$eval(input, el => el.closest('.linger-ui-composer__input-wrap').getAnimations()
      .filter(animation => animation.constructor === Animation).length), 0);
    assert.equal(await sent(), 0);
    results.push('reduced motion keeps hold functional without progress or completion animation');
    assert.deepEqual(errors, []);
    console.log(JSON.stringify({ ok: true, results }, null, 2));
  } finally {
    if (browser) await browser.close();
    await new Promise(resolve => server.close(resolve));
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
