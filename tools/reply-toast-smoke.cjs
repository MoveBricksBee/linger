// 右下角回复弹框页面（frontend/reply-toast.html）的真渲染冒烟：
// 起一个静态服务托管 frontend/，把 Tauri IPC 桩在页面里（记录每一次 invoke），
// 用 puppeteer-core 驱动 Edge 打开页面 → 直接调 window.__lingerToast.render(...) 喂卡片 →
// 断言 DOM、点击 / 悬停回报的命令、正文不被当 HTML，并截深浅两张图。
// 跑法：node tools/reply-toast-smoke.cjs [截图目录]。方案见 docs/plans/2026-09-07-pc-reply-popup-window.md。
'use strict';
const http = require('http');
const fs = require('fs');
const path = require('path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe', 'node_modules', 'puppeteer-core'));

const root = path.join(__dirname, '..', 'frontend');
const OUT = process.argv[2] || path.join(process.env.TEMP, 'linger-reply-toast-shots');
fs.mkdirSync(OUT, { recursive: true });
const PORT = 8934;

// 桩：记录每一次 invoke，全部回 null。页面自己的脚本在 body 末尾，桩插在 head 最前，必然先执行。
const stubJs = `
window.__calls = [];
window.__TAURI_INTERNALS__ = {
  invoke: function (cmd, payload) { window.__calls.push([cmd, payload]); return Promise.resolve(null); },
  transformCallback: function (cb) { return 1; },
  metadata: { currentWindow: { label: 'linger-reply-toast' }, currentWebview: { label: 'linger-reply-toast' } },
};
`;

const server = http.createServer((req, res) => {
  const u = new URL(req.url, 'http://x');
  const p = decodeURIComponent(u.pathname);
  if (p === '/tauri-stub.js') { res.setHeader('content-type', 'text/javascript'); res.end(stubJs); return; }
  if (p === '/reply-toast.html') {
    let html = fs.readFileSync(path.join(root, 'reply-toast.html'), 'utf8');
    html = html.replace('<head>', '<head><script src="/tauri-stub.js"></script>');
    res.setHeader('content-type', 'text/html; charset=utf-8');
    res.end(html);
    return;
  }
  const fp = path.join(root, p.slice(1));
  if (fp.startsWith(root) && fs.existsSync(fp) && fs.statSync(fp).isFile()) {
    res.setHeader('content-type', fp.endsWith('.png') ? 'image/png' : 'application/octet-stream');
    res.end(fs.readFileSync(fp));
    return;
  }
  res.statusCode = 404; res.end('nf');
});

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// 与 reply_toast.rs 的 render_payload 同一形状。
const THEME_DARK = { bg: '#0d1228', fg: '#eef1ff', dark: true };
const THEME_LIGHT = { bg: '#f6f8fb', fg: '#142033', dark: false };
const TS = 1757000000123;
const XSS = '<img src=x onerror="window.__xss=1"> 正文里的标签必须原样是文字';
const card = (id, sessionId, title, body, workspaceTail) => ({ id, sessionId, title, workspaceTail, body, ts: TS });
// 正文要长过三行（约 21 个汉字一行），Rust 侧 one_line 截到 160 字符，这条 110 字符左右是真实量级。
const ONE = [card(1, 's-a', '改一下登录页', '已经改好了，请看。登录页的表单校验、错误提示和记住我的勾选都按你说的调过了，样式走的是现有的设计令牌，没有新增颜色；另外顺手把回车提交也补上了，测试全部通过，你要不要现在就看一眼效果？', 'linger')];
const THREE = [
  card(3, 's-c', '第三条 · 最新', XSS, null),
  card(2, 's-b', '第二条', '中间那张', 'empty'),
  ONE[0],
];

let failed = 0;
const check = (cond, label, detail) => {
  console.log((cond ? 'PASS ' : 'FAIL ') + label + (detail === undefined ? '' : ' = ' + JSON.stringify(detail)));
  if (!cond) failed += 1;
};

(async () => {
  await new Promise((r) => server.listen(PORT, '127.0.0.1', r));
  const browser = await puppeteer.launch({
    executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
    headless: 'new',
    args: ['--no-first-run', '--disable-gpu', '--window-size=700,700'],
  });
  const page = await browser.newPage();
  await page.setViewport({ width: 700, height: 640, deviceScaleFactor: 1 });

  const problems = [];
  page.on('pageerror', (e) => problems.push('pageerror: ' + e.message));
  page.on('console', (m) => { if (m.type() === 'error') problems.push('console.error: ' + m.text()); });
  page.on('response', (r) => { if (r.status() >= 400) problems.push('http ' + r.status() + ' ' + r.url()); });
  page.on('requestfailed', (r) => problems.push('requestfailed: ' + r.url() + ' ' + (r.failure() || {}).errorText));

  await page.goto('http://127.0.0.1:' + PORT + '/reply-toast.html', { waitUntil: 'networkidle2', timeout: 20000 });
  await sleep(300);
  // 截图时给个中灰底，阴影和圆角才看得见；真窗口是透明的，这一行只影响截图。
  await page.evaluate(() => { document.body.style.background = '#9aa3ad'; });

  const calls = () => page.evaluate(() => window.__calls.map((c) => [c[0], c[1]]));
  const names = async () => (await calls()).map((c) => c[0]);
  const render = (payload) => page.evaluate((p) => window.__lingerToast.render(p), payload);
  const cardsDom = () => page.evaluate(() => [...document.querySelectorAll('.stack .card')].map((n) => ({
    id: n.dataset.id,
    sessionId: n.dataset.sessionId,
    title: n.querySelector('.card__title').textContent,
    meta: n.querySelector('.card__meta').textContent,
    body: n.querySelector('.card__body').textContent,
    bodyHasImg: !!n.querySelector('.card__body img'),
    icon: n.querySelector('.card__icon') ? n.querySelector('.card__icon').getAttribute('src') : null,
    iconLoaded: n.querySelector('.card__icon') ? n.querySelector('.card__icon').naturalWidth > 0 : false,
    close: n.querySelector('.card__close') ? n.querySelector('.card__close').textContent : null,
    height: n.getBoundingClientRect().height,
    width: n.getBoundingClientRect().width,
  })));

  // ---- 1. 加载完只握手一次 ----
  check(JSON.stringify(await names()) === JSON.stringify(['reply_toast_ready']), '加载完只调了一次 reply_toast_ready', await names());
  check(await page.evaluate(() => typeof window.__lingerToast === 'object' && typeof window.__lingerToast.render === 'function'), '__lingerToast.render 已挂上');
  check(await page.evaluate(() => document.querySelectorAll('.stack .card').length) === 0, '初始没有卡片');

  // ---- 2. 一张 · 深色 ----
  await render({ theme: THEME_DARK, cards: ONE });
  await sleep(250);
  const expectedClock = await page.evaluate((ts) => {
    const d = new Date(ts); const p = (n) => (n < 10 ? '0' : '') + n; return p(d.getHours()) + ':' + p(d.getMinutes());
  }, TS);
  let dom = await cardsDom();
  check(dom.length === 1, '一张卡', dom.length);
  check(dom[0] && dom[0].id === '1' && dom[0].sessionId === 's-a', '卡片带 id 与 sessionId', dom[0]);
  check(dom[0] && dom[0].title === '改一下登录页', '标题', dom[0] && dom[0].title);
  check(dom[0] && dom[0].meta === 'Linger · linger · ' + expectedClock, '页脚 = Linger · 项目尾段 · HH:MM', dom[0] && dom[0].meta);
  check(dom[0] && dom[0].body === ONE[0].body, '正文原文', dom[0] && dom[0].body.slice(0, 20));
  check(dom[0] && dom[0].close === '×', '有 × 按钮');
  check(dom[0] && dom[0].icon === '/assets/linger-icon.png' && dom[0].iconLoaded, '应用图标在且加载成功', dom[0] && [dom[0].icon, dom[0].iconLoaded]);
  check(dom[0] && Math.round(dom[0].width) === 400 && Math.round(dom[0].height) === 140, '卡片 400×140（与 reply_toast.rs 常量一致）', dom[0] && [dom[0].width, dom[0].height]);
  const bodyClamped = await page.evaluate(() => {
    const b = document.querySelector('.card__body');
    return b.scrollHeight > b.clientHeight && b.clientHeight <= 19 * 3 + 1;
  });
  check(bodyClamped, '超长正文被截成三行', bodyClamped);
  const themeDark = await page.evaluate(() => ({
    dark: document.documentElement.dataset.dark,
    bg: getComputedStyle(document.documentElement).getPropertyValue('--bg-rgb').trim(),
    fg: getComputedStyle(document.documentElement).getPropertyValue('--fg-rgb').trim(),
    cardBg: getComputedStyle(document.querySelector('.card')).backgroundImage,
    cardFg: getComputedStyle(document.querySelector('.card')).color,
  }));
  check(themeDark.dark === 'true' && themeDark.bg === '13, 18, 40' && themeDark.fg === '238, 241, 255', '深色主题变量写入', themeDark);
  check(/linear-gradient\(.*rgba\(13, 18, 40, 0\.8\)/.test(themeDark.cardBg) && themeDark.cardFg === 'rgb(238, 241, 255)', '卡片底是主题色的半透明渐变、文字是主题前景色', [themeDark.cardBg, themeDark.cardFg]);
  await page.screenshot({ path: path.join(OUT, '1-one-dark.png'), clip: { x: 0, y: 0, width: 400, height: 140 } });

  // ---- 3. 三张 · 复用旧节点 ----
  await page.evaluate(() => { document.querySelector('.card[data-id="1"]').__mark = 'kept'; });
  await render({ theme: THEME_DARK, cards: THREE });
  await sleep(250);
  dom = await cardsDom();
  check(dom.map((c) => c.id).join(',') === '3,2,1', '三张、新的在上', dom.map((c) => c.id));
  check(await page.evaluate(() => document.querySelector('.card[data-id="1"]').__mark === 'kept'), '同 id 的卡复用旧节点（不重放进场动画）');
  check(dom[0] && dom[0].meta === 'Linger · ' + expectedClock, '没有项目尾段时页脚只有 Linger · 时间', dom[0] && dom[0].meta);
  check(dom[1] && dom[1].meta === 'Linger · empty · ' + expectedClock, '第二张的项目尾段', dom[1] && dom[1].meta);
  const stackBox = await page.evaluate(() => { const r = document.querySelector('.stack').getBoundingClientRect(); return [r.width, r.height]; });
  check(stackBox[0] === 400 && stackBox[1] === 420, '三张时栈恰好 400×420（窗口 = n × 140，没有留白）', stackBox);

  // ---- 4. 正文不当 HTML ----
  check(dom[0] && dom[0].body === XSS && !dom[0].bodyHasImg, '正文里的标签原样是文字', dom[0] && dom[0].body);
  check(await page.evaluate(() => window.__xss === undefined), 'onerror 没有执行');

  // ---- 5. 点卡 → open ----
  const before = (await names()).length;
  await page.click('.card[data-id="3"] .card__title');
  await sleep(150);
  let all = await calls();
  const opened = all.slice(before).filter((c) => c[0] === 'reply_toast_open');
  check(opened.length === 1 && opened[0][1] && opened[0][1].id === 3, '点卡片 → reply_toast_open {id:3}', opened);

  // ---- 6. 点 × → close，且不触发 open ----
  const beforeClose = (await names()).length;
  await page.click('.card[data-id="2"] .card__close');
  await sleep(150);
  all = await calls();
  const afterClose = all.slice(beforeClose);
  check(afterClose.some((c) => c[0] === 'reply_toast_close' && c[1] && c[1].id === 2), '点 × → reply_toast_close {id:2}', afterClose);
  check(!afterClose.some((c) => c[0] === 'reply_toast_open'), '点 × 不能顺带 open', afterClose.map((c) => c[0]));

  // ---- 7. 悬停进出 ----
  await page.mouse.move(650, 600);
  await sleep(100);
  const beforeHover = (await names()).length;
  await page.hover('.card[data-id="3"]');
  await sleep(150);
  await page.mouse.move(650, 600);
  await sleep(150);
  const hovers = (await calls()).slice(beforeHover).filter((c) => c[0] === 'reply_toast_hover').map((c) => c[1] && c[1].hovered);
  check(JSON.stringify(hovers) === JSON.stringify([true, false]), '悬停进 → true，移开 → false', hovers);

  // ---- 8. 浅色主题 ----
  await render({ theme: THEME_LIGHT, cards: THREE });
  await sleep(250);
  const themeLight = await page.evaluate(() => ({
    dark: document.documentElement.dataset.dark,
    cardBg: getComputedStyle(document.querySelector('.card')).backgroundImage,
    cardFg: getComputedStyle(document.querySelector('.card')).color,
  }));
  check(themeLight.dark === 'false' && /rgba\(246, 248, 251, 0\.86\)/.test(themeLight.cardBg) && themeLight.cardFg === 'rgb(20, 32, 51)', '浅色主题切换', themeLight);
  await page.screenshot({ path: path.join(OUT, '2-three-light.png'), clip: { x: 0, y: 0, width: 400, height: 420 } });

  // ---- 9. 清空 ----
  await render({ theme: THEME_LIGHT, cards: [] });
  await sleep(100);
  check(await page.evaluate(() => document.querySelectorAll('.stack .card').length) === 0, '空列表清空卡片');
  await render(null);
  check(await page.evaluate(() => document.querySelectorAll('.stack .card').length) === 0, 'render(null) 不崩、清空');

  console.log('---- problems ----');
  console.log(problems.length ? problems.join('\n') : '（无）');
  check(problems.length === 0, '页面无报错、无 4xx');

  await browser.close();
  server.close();
  console.log(failed ? 'REPLY-TOAST SMOKE FAIL (' + failed + ')' : 'REPLY-TOAST SMOKE PASS');
  console.log('截图目录：' + OUT);
  process.exit(failed ? 1 : 0);
})().catch(async (e) => { console.error('SMOKE FAIL:', e.stack || e.message); server.close(); process.exit(1); });
