// 打开软件时的登录弹框：未登录要弹出，弹框里能切到注册，手机同步块里不能注册。
// 跑法：node tools/auth-gate-smoke.cjs
'use strict';
const http = require('http');
const fs = require('fs');
const path = require('path');
const TEMP = process.env.TEMP || require('node:os').tmpdir();
const puppeteer = require(process.env.LINGER_PUPPETEER_PATH || path.join(TEMP, 'linger-mobile-probe', 'node_modules', 'puppeteer-core'));

const front = path.join(__dirname, '..', 'frontend');
const phoneRoot = path.join(__dirname, '..', 'src-tauri', 'src', 'mobile', 'web');
const OUT = path.join(TEMP, 'linger-auth-gate');
fs.mkdirSync(OUT, { recursive: true });

const harness = `<!doctype html><html lang="zh-CN"><head><meta charset="utf-8">
<style>
:root {
  --linger-ui-text: #e8ecf8;
  --linger-ui-text-muted: #8b94ad;
  --linger-ui-border: #2a3348;
  --linger-ui-accent: #6ea8fe;
  --linger-ui-danger: #ff8b8b;
  --linger-ui-overlay: rgba(6, 8, 14, 0.62);
  --linger-ui-surface-elevated: #161b28;
  --linger-ui-bg: #0d111c;
  --linger-ui-ease: cubic-bezier(0.2, 0.8, 0.3, 1);
  --linger-ui-ease-inout: cubic-bezier(0.4, 0, 0.2, 1);
}
body { margin: 0; min-height: 100vh; background: #0d111c; color: #e8ecf8; font: 14px/1.5 "Segoe UI", sans-serif; }
.linger-mobile-relay { width: 360px; margin: 24px; }
</style>
<link rel="stylesheet" href="/assets/linger-auth.css">
<link rel="stylesheet" href="/assets/linger-account-menu.css">
</head><body>
<div class="linger-mobile-relay">
  <p>手机和电脑同步会话。</p>
  <input placeholder="中继地址">
  <input placeholder="中继密钥 RELAY_SECRET">
</div>
<script>
window.__calls = [];
window.__profileSettingsOpened=0;window.addEventListener('linger:open-settings',()=>window.__profileSettingsOpened++);
window.__loggedIn = location.search.indexOf('in=1') >= 0;
window.__revision = 1; window.__activeId = 'a'; window.__extraRows = [];
window.__recovery = new URLSearchParams(location.search).get('recovery');
window.__accountMetadata = function () {
  var rows = window.__loggedIn ? [{id:'a',userId:'ua',email:'owner@example.com',status:'saved',lastUsedAt:1}].concat(window.__extraRows) : [];
  rows.forEach(function(row){ row.active = row.id === window.__activeId; });
  return {ok:true, revision:window.__revision, activeAccountId:window.__loggedIn ? window.__activeId : null,
    recoveryRequired:!!window.__recovery, keychainAccessPending:window.__recovery === 'keychain', accounts:rows};
};
window.__TAURI_INTERNALS__ = {
  invoke: function (cmd, args) {
    window.__calls.push([cmd, args || {}]);
    if (cmd === 'mobile_account_list') return Promise.resolve(window.__accountMetadata());
    if (cmd === 'mobile_account_recover') {
      window.__recovery = null;
      window.__loggedIn = true;
      window.__revision++;
      return Promise.resolve(window.__accountMetadata());
    }
    if (cmd === 'mobile_account_switch') {
      if (window.__switchFailure) return Promise.reject('network: fixture offline');
      return new Promise(function(resolve){setTimeout(function(){window.__activeId=args.accountId;window.__revision++;resolve(window.__accountMetadata());},window.__switchDelay||0);});
    }
    if (cmd === 'mobile_account_set_label') { window.__extraRows.find(function(row){return row.id===args.accountId}).label=args.label; window.__revision++; return Promise.resolve(window.__accountMetadata()); }

    if (cmd === 'get_local_settings') {
      return Promise.resolve(window.__loggedIn
        ? { mobileAccountEmail: 'owner@example.com', mobileAccountSession: 'tok' }
        : { mobileAccountEmail: '', mobileAccountSession: '' });
    }
    if (cmd === 'mobile_account_captcha') {
      return Promise.resolve({ id: 'cap1', svg: '<svg xmlns="http://www.w3.org/2000/svg" width="120" height="40"><rect width="120" height="40" fill="#223"/><text x="8" y="26" fill="#fff" font-size="16">4F2K</text></svg>' });
    }
    if (cmd === 'mobile_account_login' || cmd === 'mobile_account_register') {
      window.__loggedIn = true; return Promise.resolve(window.__accountMetadata());
    }
    if (cmd === 'mobile_account_logout') {
      window.__loggedIn = false;
      return Promise.resolve(window.__accountMetadata());
    }
    return Promise.resolve({ ok: true });
  }
};
</script>
<script src="/assets/linger-account-menu.js"></script>
<script src="/assets/linger-account.js"></script>
</body></html>`;

function serve(rootDir, extra) {
  return http.createServer((req, res) => {
    const u = new URL(req.url, 'http://x');
    if (extra && extra(u, res)) return;
    let rel = decodeURIComponent(u.pathname).replace(/^\//, '');
    if (rel === '') rel = 'index.html';
    const fp = path.join(rootDir, rel);
    const ok = fp.startsWith(rootDir) && fs.existsSync(fp) && fs.statSync(fp).isFile();
    if (!ok) {
      res.statusCode = 404;
      res.end('nf');
      return;
    }
    const ext = path.extname(fp);
    const type = ext === '.css' ? 'text/css' : ext === '.js' ? 'text/javascript' : ext === '.html' ? 'text/html' : ext === '.png' ? 'image/png' : ext === '.svg' ? 'image/svg+xml' : 'application/octet-stream';
    res.setHeader('content-type', type + '; charset=utf-8');
    res.end(fs.readFileSync(fp));
  });
}

const desktop = serve(front, (u, res) => {
  if (u.pathname !== '/harness') return false;
  res.setHeader('content-type', 'text/html; charset=utf-8');
  res.end(harness);
  return true;
});
const phone = serve(phoneRoot);

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const fails = [];
function check(ok, label, extra) {
  console.log((ok ? 'ok  ' : 'FAIL') + ' ' + label + (extra ? ' | ' + extra : ''));
  if (!ok) fails.push(label);
}

(async () => {
  await new Promise((r) => desktop.listen(8944, '127.0.0.1', r));
  await new Promise((r) => phone.listen(8945, '127.0.0.1', r));

  const edge = [
    process.env.CHROME_PATH,
    '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
    'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
    'C:/Program Files/Microsoft/Edge/Application/msedge.exe',
  ].find((p) => p && fs.existsSync(p));
  const browser = await puppeteer.launch({
    executablePath: edge,
    headless: 'new',
    args: ['--no-first-run', '--disable-gpu', '--no-proxy-server', '--window-size=1280,860'],
  });
  const page = await browser.newPage();
  await page.setViewport({ width: 1280, height: 820 });
  const problems = [];
  page.on('pageerror', (e) => problems.push('pageerror: ' + e.message));
  page.on('console', (m) => {
    if (m.type() === 'error' && !/favicon|Failed to load resource/.test(m.text())) problems.push('console: ' + m.text());
  });
  page.on('requestfailed', (req) => console.log('fail', req.url(), (req.failure() || {}).errorText));

  await page.goto('http://127.0.0.1:8944/harness', { waitUntil: 'domcontentloaded', timeout: 15000 });
  await page.waitForSelector('#linger-auth.is-in', { timeout: 4000 });
  await sleep(400);
  const opened = await page.evaluate(() => {
    const dialog = document.getElementById('linger-auth');
    const card = dialog.querySelector('.linger-auth__card');
    const style = getComputedStyle(card);
    const relay = document.querySelector('.linger-mobile-relay');
    const regButtons = [...relay.querySelectorAll('button')].map((b) => b.textContent.trim()).filter((t) => t === '注册');
    return {
      hidden: dialog.hidden,
      title: document.getElementById('linger-auth-title').textContent,
      loginOn: !!dialog.querySelector('form[data-pane="login"].is-on'),
      regOn: !!dialog.querySelector('form[data-pane="reg"].is-on'),
      regInRelay: regButtons.length,
      relayForms: relay.querySelectorAll('form').length,
      urlHidden: relay.querySelector('input[placeholder*="中继地址"]').hidden,
      transition: style.transitionProperty,
      transform: style.transform,
      opacity: style.opacity,
    };
  });
  check(!opened.hidden && opened.title === '登录 Linger', '未登录时弹出登录框', opened.title);
  check(opened.loginOn && !opened.regOn, '默认停在登录页');
  check(opened.regInRelay === 0 && opened.relayForms === 0, '手机同步里没有注册表单', 'buttons=' + opened.regInRelay);
  check(opened.urlHidden, '中继地址仍然不展示');
  check(opened.transition.includes('transform') && opened.opacity === '1', '弹框走 transform 过渡', opened.transition + ' / ' + opened.transform);
  await page.screenshot({ path: path.join(OUT, '1-login.png') });

  const beforePill = await page.evaluate(() => document.querySelector('[data-pill]').style.transform);
  await page.click('#linger-auth [data-show="reg"]');
  await sleep(320);
  const registered = await page.evaluate(() => {
    const dialog = document.getElementById('linger-auth');
    const form = dialog.querySelector('form[data-pane="reg"]');
    const style = getComputedStyle(form);
    return {
      title: document.getElementById('linger-auth-title').textContent,
      on: form.classList.contains('is-on'),
      opacity: style.opacity,
      transition: style.transitionProperty,
      pill: document.querySelector('[data-pill]').style.transform,
      cap: !!form.querySelector('[data-cap]').getAttribute('src'),
    };
  });
  check(registered.title === '注册 Linger' && registered.on && registered.opacity === '1', '弹框里可以切到注册');
  check(registered.transition.includes('transform'), '注册页切换有位移动效', registered.transition);
  check(registered.pill !== beforePill, '分段按钮的滑块跟着移动', beforePill + ' -> ' + registered.pill);
  check(registered.cap, '注册页取到了图形验证码');
  await page.screenshot({ path: path.join(OUT, '2-register.png') });

  await page.click('#linger-auth .linger-auth__x');
  await sleep(700);
  const closed = await page.evaluate(() => document.getElementById('linger-auth').hidden);
  check(closed, '关闭后弹框收起');
  await page.click('#linger-account-status [data-open]');
  await sleep(400);
  const reopened = await page.evaluate(() => document.getElementById('linger-auth').classList.contains('is-in'));
  check(reopened, '手机同步里的按钮能重新打开登录框');

  await page.click('#linger-auth [data-show="login"]');
  await page.type('#linger-auth form[data-pane="login"] input[name="email"]', 'owner@example.com');
  await page.type('#linger-auth form[data-pane="login"] input[name="password"]', 'password-12');
  await page.click('#linger-auth form[data-pane="login"] button[type="submit"]');
  await page.waitForSelector('#linger-auth .linger-auth__done.is-on', { timeout: 2000 });
  await sleep(250);
  await page.screenshot({ path: path.join(OUT, '3-success.png') });
  const success = await page.evaluate(() => ({
    text: document.querySelector('[data-done-text]').textContent,
    session: window.__lingerAccountSession,
    called: window.__calls.some((c) => c[0] === 'mobile_account_login'),
  }));
  check(success.text === '已登录' && success.session === 'signed-in' && success.called, '登录成功后采用无凭据账号元数据', success.text);
  await sleep(1400);
  const after = await page.evaluate(() => ({
    hidden: document.getElementById('linger-auth').hidden,
    line: document.querySelector('#linger-account-status [data-line]').textContent,
    regButtons: [...document.querySelectorAll('.linger-mobile-relay button')].map((b) => b.textContent.trim()),
  }));
  check(after.hidden, '登录成功后弹框自己关上');
  check(after.line.includes('owner@example.com') && !after.regButtons.includes('注册'), '同步块只显示已登录', after.line);

  await page.goto('http://127.0.0.1:8944/harness?recovery=keychain');
  await page.waitForFunction(() => document.getElementById('linger-account-entry')?.dataset.account.includes('账号待恢复'));
  check(await page.evaluate(() => document.getElementById('linger-auth').hidden &&
    !document.querySelector('.linger-accounts[open]') && !window.__calls.some(([cmd]) => cmd === 'mobile_account_recover')),
    '钥匙串待授权时安静启动');
  check(await page.$eval('#linger-account-status', node =>
    node.querySelector('[data-open]').hidden && node.querySelector('[data-line]').textContent.includes('恢复账号状态')),
    '手机同步设置指向手动恢复入口');
  await page.click('#linger-account-entry');
  await page.hover('[data-account-submenu-trigger]');
  await page.waitForSelector('[data-account-select="recover"]', {visible:true});
  await page.click('[data-account-select="recover"]');
  await page.waitForFunction(() => window.__lingerAccountSession === 'signed-in');
  check(await page.evaluate(() => window.__calls.filter(([cmd]) => cmd === 'mobile_account_recover').length === 1),
    '从侧栏恢复账号只发起一次授权请求');

  await page.goto('http://127.0.0.1:8944/harness?recovery=corrupt');
  await page.waitForSelector('.linger-accounts[open]');
  check(await page.$eval('#linger-auth', node => node.hidden), '其他账号恢复问题仍在启动时打开账号菜单');

  await page.goto('http://127.0.0.1:8944/harness?in=1', { waitUntil: 'domcontentloaded', timeout: 15000 });
  await sleep(400);
  const signedIn = await page.evaluate(() => ({
    hidden: document.getElementById('linger-auth').hidden,
    open: document.getElementById('linger-auth').classList.contains('is-in'),
    line: document.querySelector('#linger-account-status [data-line]').textContent,
  }));
  check(signedIn.hidden && !signedIn.open, '已经登录时打开软件不弹框');
  check(signedIn.line.includes('owner@example.com'), '已登录状态写在手机同步里', signedIn.line);

  await page.evaluate(() => { window.__extraRows = [{id:'b',userId:'ub',email:'b@example.com',status:'saved',lastUsedAt:0},{id:'long',userId:'ul',email:'a'.repeat(110)+'@'+'b'.repeat(60)+'.example.com',status:'saved',lastUsedAt:0}]; window.__revision++; });
  await page.click('#linger-account-entry');
  await page.waitForSelector('.linger-accounts[open] [data-account-submenu-trigger]');
  check(await page.$$('.linger-accounts__row').then(rows => rows.length === 0), '主菜单收起账号列表');
  await page.hover('[data-account-submenu-trigger]');
  await page.waitForSelector('[data-account-submenu] .linger-accounts__row:nth-child(3)');
  check(await page.$eval('[data-account-submenu]', node => node.lastElementChild.textContent.includes('增加账号')), '账号列表底部包含增加账号');
  await page.keyboard.press('ArrowDown');
  check(await page.evaluate(() => document.activeElement.closest('.linger-accounts') !== null), '账号列表支持键盘选择');
  const chooseB = () => page.evaluate(() => { const row = [...document.querySelectorAll('.linger-accounts__row')].find(row => row.textContent.includes('b@example.com')); row.querySelector('[data-account-select]').click(); });
  await page.evaluate(() => { window.__switchFailure = true; }); await chooseB();
  await page.waitForFunction(() => document.querySelector('.linger-accounts [data-error]').textContent.includes('fixture offline'));
  check(await page.$eval('#linger-account-entry', node => node.dataset.account) === 'owner@example.com', '目标离线检查失败保留当前账号');
  await page.evaluate(() => { window.__switchFailure = false; window.__switchDelay = 500; }); await chooseB();
  check(await page.$$eval('.linger-accounts button', buttons => buttons.every(button => button.disabled || button.hidden)), '切换处理中禁止重复操作');
  await page.waitForFunction(() => document.getElementById('linger-account-entry').dataset.account === 'b@example.com');
  const immutable = await page.evaluate(() => { window.__lingerAccountEmail='stale@example.com'; window.__lingerAccountSession='stale-token'; return {email:window.__lingerAccountEmail, session:window.__lingerAccountSession, calls:window.__calls.filter(c => ['mobile_account_login','mobile_account_logout'].includes(c[0])).length}; });
  check(immutable.email === 'b@example.com' && immutable.session === 'signed-in' && immutable.calls === 0, '免密切换不调用登录退出，旧设置无法覆盖身份');
  check(await page.$$eval('.linger-accounts__row', rows => rows.every(row => row.querySelectorAll('button').length === 1 && !/备注|移除|删除/.test(row.textContent))), '切换列表只保留账号选择');
  check(await page.$$eval('.linger-accounts__row', rows => rows.every(row => row.scrollWidth <= row.clientWidth)), '长邮箱适配菜单宽度且账号行不横向溢出');
  await page.screenshot({path:path.join(OUT,'6-desktop-accounts.png')});
  await page.keyboard.press('Escape');
  if (await page.$eval('.linger-accounts', node => node.open)) await page.keyboard.press('Escape');
  check(await page.evaluate(() => !document.querySelector('.linger-accounts').open && document.activeElement.id === 'linger-account-entry'), 'Esc 关闭账号列表并恢复入口焦点');
  await page.evaluate(() => {
    // Reproduce native macOS WebKit: clicking a button need not focus it.
    const field = document.createElement('input');
    field.id = 'webkit-focus-fixture'; document.body.append(field); field.focus();
    document.getElementById('linger-account-entry').click();
  });
  await page.waitForSelector('.linger-accounts[open]');
  await page.keyboard.press('Escape');
  if (await page.$eval('.linger-accounts', node => node.open)) await page.keyboard.press('Escape');
  check(await page.evaluate(() => !document.querySelector('.linger-accounts').open && document.activeElement.id === 'linger-account-entry'), 'WebKit 未聚焦的点击入口也恢复到触发按钮');
  await page.evaluate(() => document.getElementById('webkit-focus-fixture').remove());
  await page.click('#linger-account-entry');
  await page.waitForSelector('.linger-accounts[open] .account-profile');
  await page.waitForFunction(() => document.querySelector('.account-profile img').complete);
  check(await page.$eval('.account-profile img', img => img.naturalWidth > 0), '账号菜单本地头像可用');
  const anchored = await page.$eval('.linger-accounts', node => { const r=node.getBoundingClientRect();return r.right <= innerWidth && r.left >= 0 && r.bottom < innerHeight - 40; });
  check(anchored, '资料菜单从左下角入口上方展开且不越界');
  await page.$eval('.linger-accounts', node => node.style.scrollBehavior = 'auto');
  await page.screenshot({ path:path.join(OUT,'7-profile-menu-dark.png') });
  await page.mouse.click(600, 100);
  check(await page.$eval('.linger-accounts', node => !node.open), '点击菜单外关闭');
  await page.click('#linger-account-entry');
  await page.evaluate(() => { for (const [name,value] of Object.entries({'--linger-ui-text':'#202a29','--linger-ui-text-muted':'#6d7876','--linger-ui-border':'#e4e9e7','--linger-ui-surface-elevated':'#ffffff','--linger-ui-danger':'#cf4653'})) document.documentElement.style.setProperty(name,value); });
  await page.screenshot({ path:path.join(OUT,'8-profile-menu-light.png') });
  await page.setViewport({ width:360, height:740 });
  check(await page.$eval('.linger-accounts', node => { const r=node.getBoundingClientRect();return r.left>=0 && r.right<=innerWidth && node.scrollWidth<=node.clientWidth; }), '窄窗口菜单无横向溢出');
  await page.screenshot({ path:path.join(OUT,'9-profile-menu-narrow.png') });
  await page.click('[data-account-select="settings"]');
  check(await page.evaluate(() => window.__profileSettingsOpened === 1 && !document.querySelector('.linger-accounts').open), '设置入口打开设置并关闭菜单');
  await page.click('#linger-account-entry');
  await page.click('[data-account-submenu-trigger]');
  await page.waitForSelector('[data-account-submenu]');
  await page.keyboard.press('Escape');
  check(await page.$eval('[data-account-submenu-trigger]', node => node.getAttribute('aria-expanded') === 'false'), '键盘 Esc 先收起账号子菜单');
  await page.keyboard.press('ArrowRight');
  await page.waitForFunction(() => !!document.activeElement.closest('[data-account-submenu]'));
  await page.keyboard.press('ArrowLeft');
  check(await page.evaluate(() => document.activeElement.hasAttribute('data-account-submenu-trigger') && !document.querySelector('[data-account-submenu]')), '左右键展开并返回账号入口');
  await page.click('[data-account-submenu-trigger]');
  await page.click('[data-account-submenu] [data-account-select="add"]');
  await page.waitForSelector('.linger-auth.is-in');
  check(await page.evaluate(() => window.__lingerAccountEmail === 'b@example.com' && !document.querySelector('.linger-accounts').open), '列表底部增加账号打开登录框且保留当前账号');
  await page.keyboard.press('Escape');
  await page.waitForFunction(() => document.getElementById('linger-auth').hidden);
  await page.click('#linger-account-entry');
  await page.click('[data-profile-logout]');
  await page.waitForFunction(() => window.__lingerAccountSession === '');
  check(await page.evaluate(() => { const calls=window.__calls.filter(c=>c[0]==='mobile_account_logout');return calls.length===1 && calls[0][1].accountId==='b'; }), '底部退出只操作当前账号');
  await page.keyboard.press('Escape');

  const phonePage = await browser.newPage();
  await phonePage.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: false });
  const phoneProblems = [];
  phonePage.on('pageerror', (e) => phoneProblems.push(e.message));
  await phonePage.goto('http://127.0.0.1:8945/', { waitUntil: 'domcontentloaded', timeout: 15000 });
  await sleep(400);
  const phoneState = await phonePage.evaluate(() => ({
    title: document.getElementById('account-title') && document.getElementById('account-title').textContent,
    hint: document.getElementById('account-hint') && document.getElementById('account-hint').textContent,
    reg: !!document.getElementById('account-reg'),
    loginVisible: document.getElementById('account-login') && !document.getElementById('account-login').hidden,
    buttons: [...document.querySelectorAll('#account-gate button')].map((b) => b.textContent.trim()),
  }));
  check(phoneState.title === '登录 Linger' && phoneState.loginVisible, '手机页打开就是登录', phoneState.title);
  check(!phoneState.reg && !phoneState.buttons.includes('注册'), '手机页没有注册', phoneState.buttons.join(','));
  await phonePage.screenshot({ path: path.join(OUT, '4-phone-login.png') });
  await phonePage.click('#account-to-forgot');
  await sleep(200);
  const forgot = await phonePage.evaluate(() => ({
    title: document.getElementById('account-title').textContent,
    loginHidden: document.getElementById('account-login').hidden,
    forgotHidden: document.getElementById('account-forgot').hidden,
  }));
  check(forgot.title === '找回密码' && forgot.loginHidden && !forgot.forgotHidden, '手机页只能去找回密码');
  await phonePage.screenshot({ path: path.join(OUT, '5-phone-forgot.png') });

  check(problems.length === 0, '桌面弹框没有页面错误', problems.join(' | '));
  check(phoneProblems.length === 0, '手机登录页没有页面错误', phoneProblems.join(' | '));

  await browser.close();
  desktop.close();
  phone.close();
  if (fails.length) {
    console.log('FAILED ' + fails.length);
    process.exit(1);
  }
  console.log('auth gate smoke passed');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
