// Production phone styles + shared viewer, isolated from the native WebView.
'use strict';
const fs = require('node:fs'), path = require('node:path'), http = require('node:http');
const assert = require('node:assert/strict');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const root = path.join(__dirname, '..');
const routes = {
  '/app.css': 'src-tauri/src/mobile/web/app.css',
  '/artifacts.css': 'frontend/assets/linger-artifacts.css',
  '/artifacts.js': 'frontend/assets/linger-artifacts.js',
  '/markdown.js': 'src-tauri/src/mobile/web/markdown-it.umd.min.js',
};
const source = '---\nname: hellome-agent-builder\ndescription: 制作、改造或完善集成到 HelloMe 的本机网页智能体技能包\n---\n\n# HelloMe 智能体制作\n\n交付可在 HelloMe 中使用的本机网页智能体：需求有对应功能、页面有清晰层级、交互有真实反馈、业务有验证证据。\n\n## 先锁定项目与契约\n\n- 找到项目根目录，查看目标包的代码和已有验证方式。\n- 保留已有功能和数据兼容性，让改动可验证。\n\n## 验证与交付\n\n检查移动端排版、操作反馈与完整文档。\n\n### 页面体验\n\n文件标题与操作始终保持清晰。正文根据屏幕宽度自然换行，长文档可以独立滚动，阅读时保留足够的左右留白。\n\n### 交互反馈\n\n- 下载保留原始文件，方便继续编辑与分享。\n- 关闭后返回原来的产物链接。\n- 加载失败时提供清晰提示，支持重新尝试。\n\n### 兼容性\n\n检查深色与浅色外观，以及小屏手机、横屏和桌面下的布局与操作。\n\n' + '正文内容用于验证手机阅读和独立滚动。\n\n'.repeat(40);
const ref = { id: 'a'.repeat(64), name: 'SKILL.md' };
const file = { name: ref.name, mime: 'text/markdown', size: Buffer.byteLength(source), data: Buffer.from(source).toString('base64') };
const server = http.createServer((req, res) => {
  const route = routes[new URL(req.url, 'http://localhost').pathname];
  if (route) {
    res.setHeader('content-type', route.endsWith('.css') ? 'text/css' : 'text/javascript');
    return res.end(fs.readFileSync(path.join(root, route)));
  }
  res.setHeader('content-type', 'text/html; charset=utf-8');
  res.end('<!doctype html><meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover"><link rel="stylesheet" href="/app.css"><link rel="stylesheet" href="/artifacts.css"><button id="trigger">查看产物</button><script src="/markdown.js"></script><script src="/artifacts.js"></script>');
});
(async () => {
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless: true });
  const results = [];
  try {
    for (const [width, height] of [[320, 740], [390, 844], [430, 932], [844, 390]]) {
      const page = await browser.newPage();
      await page.setViewport({ width, height, isMobile: true, hasTouch: true });
      await page.goto('http://127.0.0.1:' + server.address().port);
      await page.evaluate(({ ref, file }) => {
        window.lingerReadArtifact = async () => file;
        document.querySelector('#trigger').onclick = () => lingerArtifacts.preview(ref, document.querySelector('#trigger'));
      }, { ref, file });
      for (const theme of ['dark', 'light']) {
        await page.evaluate(theme => document.documentElement.dataset.theme = theme, theme);
        await page.tap('#trigger');
        await page.waitForSelector('.linger-artifact-article h1');
        const state = await page.evaluate(() => {
          const dialog = document.querySelector('dialog'), head = dialog.querySelector('.linger-artifact-head');
          const rect = el => { const r = el.getBoundingClientRect(); return { x: r.x, y: r.y, width: r.width, height: r.height, right: r.right }; };
          return {
            dialog: rect(dialog), head: rect(head), title: rect(head.querySelector('strong')),
            actions: [...head.querySelectorAll('button')].map(b => ({ ...rect(b), outline: getComputedStyle(b).outlineStyle, label: b.getAttribute('aria-label') })),
            active: document.activeElement.tagName, metadataClosed: !dialog.querySelector('details').open,
            metadataText: dialog.querySelector('details pre').textContent,
            headings: [...dialog.querySelectorAll('h1,h2')].map(h => getComputedStyle(h).borderBottomWidth),
            headBorder: getComputedStyle(head).borderBottomWidth,
            scrolls: dialog.querySelector('.linger-artifact-content').scrollHeight > dialog.querySelector('.linger-artifact-content').clientHeight,
          };
        });
        assert.equal(state.active, 'DIALOG', 'Opening by touch does not highlight the close button');
        assert.ok(state.dialog.x >= 0 && state.dialog.right <= width + 1);
        assert.ok(state.head.height <= 72, JSON.stringify(state.head));
        for (const action of state.actions) {
          assert.ok(action.width >= 44 && action.height >= 44, 'Retain phone touch targets');
          assert.ok(Math.abs(action.y + action.height / 2 - (state.head.y + state.head.height / 2)) < 2, 'Single row header');
          assert.equal(action.outline, 'none');
        }
        assert.deepEqual(state.actions.map(a => a.label), ['下载原文件', '关闭']);
        assert.equal(state.headBorder, '0px');
        assert.ok(state.headings.every(border => border === '0px'));
        assert.ok(state.metadataClosed && state.scrolls);
        assert.match(state.metadataText, /name: hellome-agent-builder/);
        await page.tap('.linger-artifact-metadata summary');
        assert.equal(await page.$eval('details', el => el.open), true);
        await page.tap('.linger-artifact-metadata summary');
        await page.evaluate(() => document.querySelector('dialog').focus());
        await page.keyboard.press('Tab');
        assert.equal(await page.evaluate(() => document.activeElement.getAttribute('aria-label')), '下载原文件');
        assert.equal(await page.evaluate(() => getComputedStyle(document.activeElement).outlineStyle), 'solid');
        // Verify the download still contains the original metadata and exact bytes.
        await page.evaluate(() => document.addEventListener('click', event => {
          const a = event.target.closest('a[download]');
          if (a) { event.preventDefault(); window.downloadBytes = fetch(a.href).then(r => r.text()); }
        }, { capture: true }));
        await page.tap('.linger-artifact-download');
        assert.equal(await page.evaluate(() => window.downloadBytes), source);
        if (width === 390) {
          await page.evaluate(() => document.querySelector('dialog').focus());
          const dir = path.join(root, '.linger-recon'); fs.mkdirSync(dir, { recursive: true });
          await page.screenshot({ path: path.join(dir, 'artifacts-mobile-design-' + theme + '.png') });
        }
        await page.evaluate(() => document.querySelector('.linger-artifact-head strong').textContent = '一份名称很长并且没有空格的手机端产物查看文档'.repeat(12) + '.md');
        assert.equal(await page.$eval('.linger-artifact-head', el => el.scrollWidth <= el.clientWidth), true);
        await page.tap('.linger-artifact-close');
        await page.waitForFunction(() => !document.querySelector('dialog'));
        assert.equal(await page.evaluate(() => document.activeElement.id), 'trigger');
        results.push({ width, height, theme, singleRow: true, touchTargets: true, keyboardFocus: true, originalDownload: true });
      }
      await page.close();
    }
    console.log(JSON.stringify({ ok: true, cases: results }));
  } finally { await browser.close(); server.close(); }
})().catch(error => { console.error(error); server.close(); process.exitCode = 1; });
