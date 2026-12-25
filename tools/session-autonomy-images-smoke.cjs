'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const puppeteer = require(process.env.LINGER_PUPPETEER_PATH || path.join(__dirname, 'node_modules/puppeteer-core'));

const assets = path.join(__dirname, '../frontend/assets');
const output = path.join(__dirname, '../.linger-recon/session-autonomy-images-smoke');
fs.mkdirSync(output, { recursive: true });

// 1x1 PNG / GIF / JPEG base64 fixtures.
const PNG_1X1 = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==';
const GIF_1X1 = 'R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7';

const html = `<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<link rel="stylesheet" href="/assets/linger-automation.css">
<link rel="stylesheet" href="/assets/linger-desktop-automation.css">
<link rel="stylesheet" href="/assets/linger-session-autonomy.css">
<style>
  :root { --bg:#fff; --surface:#f5f6f8; --surface-2:#ebedf2; --text:#1e242b; --muted:#5c6672; --accent:#2f5bb7; --accent-soft:rgba(47,91,183,.12); --border:#d4dae2; --good:#0c7b57; --danger:#a52a2a; --safe-b:0px; }
  body { margin:0; font:14px/1.5 -apple-system, BlinkMacSystemFont, sans-serif; background:var(--bg); color:var(--text); }
  .linger-ui-main__header { display:flex; align-items:center; gap:8px; padding:10px 16px; border-bottom:1px solid var(--border); }
</style>
</head>
<body>
<main class="linger-ui-main" data-chat-actions>
  <header class="linger-ui-main__header">
    <strong>测试会话</strong>
    <div class="linger-ui-main__toolbar"></div>
  </header>
  <section id="busy-sheet" hidden>
    <div class="busy-body">
      <label class="busy-note-label">回复内容<textarea id="busy-note"></textarea></label>
      <div class="busy-durations"><button data-minutes="0">手动停止</button><button data-minutes="30">30分钟</button><button data-minutes="60">1小时</button><button data-minutes="120">2小时</button></div>
      <div class="busy-delay"><span>延迟</span><button data-step="-1">-</button><input id="busy-delay"><button data-step="1">+</button></div>
      <div class="busy-delay"><span>次数</span><button data-count="-1">-</button><input id="busy-max"><button data-count="1">+</button><button id="busy-max-none" data-unlimited>不限</button></div>
      <p class="busy-delay-note"></p><p class="busy-delay-note"></p>
      <p id="busy-status" hidden></p>
      <p id="busy-mode-error"></p>
      <button id="busy-off" hidden>停用</button>
    </div>
  </section>
</main>
<script src="/assets/linger-session-autonomy.js"></script>
<script src="/assets/linger-automation.js"></script>
</body>
</html>`;

async function main() {
  const server = http.createServer((req, res) => {
    const urlPath = (req.url || '/').split('?')[0];
    if (urlPath === '/' || urlPath === '/index.html') {
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      res.end(html);
      return;
    }
    if (urlPath === '/favicon.ico') {
      res.writeHead(204);
      res.end();
      return;
    }
    if (urlPath.startsWith('/assets/')) {
      const file = path.join(assets, path.basename(urlPath));
      if (fs.existsSync(file)) {
        const type = file.endsWith('.css') ? 'text/css; charset=utf-8' : 'text/javascript; charset=utf-8';
        res.writeHead(200, { 'Content-Type': type });
        res.end(fs.readFileSync(file));
        return;
      }
    }
    res.writeHead(404);
    res.end();
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const baseUrl = `http://127.0.0.1:${server.address().port}`;
  const executablePath = '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
  const browser = await puppeteer.launch({
    headless: 'new',
    executablePath,
    args: ['--no-sandbox', '--disable-dev-shm-usage'],
  });
  try {
    const page = await browser.newPage();
    page.setDefaultTimeout(10000);
    await page.setViewport({ width: 1280, height: 800 });

    const errors = [];
    page.on('pageerror', err => errors.push(err.message));
    page.on('console', msg => { if (msg.type() === 'error') errors.push(msg.text()); });

    await page.evaluateOnNewDocument(() => {
      window.__requests = [];
      window.__state = {
        goals: new Map(),
        images: new Map(),
        dropNextEnroll: false,
        sessionId: 'chatgpt-img-smoke',
      };
      const scoped = sid => ({
        available: true,
        accountScope: 'acct-scope-1',
        accountStatus: 'identified',
        executionClient: 'chatgpt',
        schedules: [],
        goals: [...window.__state.goals.values()].filter(g => !sid || g.sessionId === sid),
      });
      window.__TAURI_INTERNALS__ = {
        transformCallback: () => 1,
        invoke: async (cmd, args) => {
          if (cmd === 'plugin:event|listen') return 1;
          if (cmd === 'dev_team_conversation_context') {
            return { sessionId: window.__state.sessionId, title: '测试会话', workspace: '/tmp/proj' };
          }
          if (cmd !== 'session_autonomy_request') return {};
          const r = args.request;
          window.__requests.push(r);
          if (r.action === 'status') return scoped(r.sessionId);
          if (r.action === 'preflight') return { sessionId: r.sessionId, mode: 'automatic_checks_available' };
          if (r.action === 'registration') return { ...scoped(r.sessionId), registrationGoalId: null };
          if (r.action === 'goal_image') {
            const img = window.__state.images.get(r.goalId + ':' + r.id);
            if (!img) throw Error('autonomy_image_not_found');
            return { id: img.id, name: img.name, mimeType: img.mimeType, data: img.data, dataUrl: 'data:' + img.mimeType + ';base64,' + img.data };
          }
          if (r.action === 'enroll') {
            if (window.__state.dropNextEnroll) {
              window.__state.dropNextEnroll = false;
              throw Error('network_dropped');
            }
            const goalId = 'goal-' + r.sessionId;
            const metas = (r.images || []).map((img, i) => {
              const id = `img-${i + 1}`;
              window.__state.images.set(goalId + ':' + id, { id, ...img });
              return { id, name: img.name, mimeType: img.mimeType, sha256: 'a'.repeat(64), sizeBytes: img.data.length, requirementRevision: 1, source: 'goal' };
            });
            window.__state.goals.set(r.sessionId, {
              sessionId: r.sessionId,
              revision: 1,
              goal: {
                id: goalId, account_id: 'acct-1', mode: 'unattended', phase: 'running',
                requirement: r.requirement, requirement_revision: 1, control_revision: 1,
                rounds_used: 0, max_rounds: 100, active_ms: 0, max_active_ms: 86400000,
              },
              images: metas,
              runtime: { message: '正在执行目标' },
            });
            return { ...scoped(r.sessionId), registrationGoalId: goalId };
          }
          if (r.action === 'control') {
            const view = [...window.__state.goals.values()].find(v => v.goal.id === r.goalId);
            const g = view.goal;
            g.control_revision++; view.revision++;
            if (r.control.action === 'amend') {
              g.requirement = r.control.requirement;
              g.requirement_revision++;
              g.phase = 'running';
              for (const img of r.images || []) {
                const id = `img-${view.images.length + 1}`;
                window.__state.images.set(g.id + ':' + id, { id, ...img });
                view.images.push({ id, name: img.name, mimeType: img.mimeType, sha256: 'b'.repeat(64), sizeBytes: img.data.length, requirementRevision: g.requirement_revision, source: 'amend' });
              }
            } else if (r.control.action === 'return_for_repair') {
              g.phase = 'repair';
              view.runtime.repairReason = r.control.reason;
              for (const img of r.images || []) {
                const id = `img-${view.images.length + 1}`;
                window.__state.images.set(g.id + ':' + id, { id, ...img });
                view.images.push({ id, name: img.name, mimeType: img.mimeType, sha256: 'c'.repeat(64), sizeBytes: img.data.length, requirementRevision: g.requirement_revision, source: 'repair' });
              }
            }
            return scoped(view.sessionId);
          }
          return scoped(r.sessionId);
        },
      };
    });

    await page.goto(baseUrl + '/', { waitUntil: 'domcontentloaded' });
    await page.evaluate(() => {
      const life = new AbortController();
      window.lingerSessionAutonomy.setContext({ sessionId: 'chatgpt-img-smoke', title: '测试会话', workspace: '/tmp/proj' });
      window.lingerInitChatActions({
        desktop: true,
        root: document.querySelector('.linger-ui-main'),
        chatRoot: document.querySelector('.linger-ui-main'),
        automationHeader: document.querySelector('.linger-ui-main__header'),
        life,
        localStorage,
        getAutomationContext: () => ({ sessionId: window.__state.sessionId, title: '测试会话', workspace: '/tmp/proj' }),
        automationMode: () => 'off',
        readAutomationReply: () => ({}),
      });
    });

    // 1. Open dialog and pick a PNG image.
    await page.click('.chat-auto-entry');
    await page.waitForSelector('#chat-automation[open] .lsa-attach-btn');
    const pngPath = path.join(output, 'one.png');
    const gifPath = path.join(output, 'two.gif');
    fs.writeFileSync(pngPath, Buffer.from(PNG_1X1, 'base64'));
    fs.writeFileSync(gifPath, Buffer.from(GIF_1X1, 'base64'));

    const input = await page.$('.lsa-form .lsa-attach input[type=file]');
    await input.uploadFile(pngPath);
    await page.waitForFunction(() => document.querySelectorAll('.lsa-form .lsa-attach-chip').length === 1);
    assert.equal(await page.$eval('.lsa-form .lsa-attach-hint', el => el.textContent), '已选 1 / 8 张');

    // 2. Paste a GIF image into the goal textarea.
    await page.evaluate(b64 => {
      const bytes = Uint8Array.from(atob(b64), c => c.charCodeAt(0));
      const file = new File([bytes], 'pasted.gif', { type: 'image/gif' });
      const dt = new DataTransfer();
      dt.items.add(file);
      const evt = new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true });
      document.querySelector('.lsa-form textarea').dispatchEvent(evt);
    }, GIF_1X1);
    await page.waitForFunction(() => document.querySelectorAll('.lsa-form .lsa-attach-chip').length === 2);

    // 3. Drag-and-drop a PNG image onto .lsa-form.
    await page.evaluate(b64 => {
      const bytes = Uint8Array.from(atob(b64), c => c.charCodeAt(0));
      const file = new File([bytes], 'dropped.png', { type: 'image/png' });
      const dt = new DataTransfer();
      dt.items.add(file);
      document.querySelector('.lsa-form').dispatchEvent(new DragEvent('drop', { dataTransfer: dt, bubbles: true, cancelable: true }));
    }, PNG_1X1);
    await page.waitForFunction(() => document.querySelectorAll('.lsa-form .lsa-attach-chip').length === 3);

    // 4. Open lightbox, navigate, and verify Escape closes only lightbox.
    await page.click('.lsa-form .lsa-attach-chip:first-child .lsa-attach-preview');
    await page.waitForSelector('dialog.lsa-lightbox[open]');
    assert.ok((await page.$eval('.lsa-lightbox-caption', el => el.textContent)).includes('1 / 3'));
    await page.keyboard.press('ArrowRight');
    assert.ok((await page.$eval('.lsa-lightbox-caption', el => el.textContent)).includes('2 / 3'));
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => !document.querySelector('dialog.lsa-lightbox')?.open);
    assert.equal(await page.$eval('#chat-automation', el => el.open), true);

    // 5. Remove one image and verify image-only submit sends default text + 2 images.
    await page.click('.lsa-form .lsa-attach-chip:last-child .lsa-attach-remove');
    await page.waitForFunction(() => document.querySelectorAll('.lsa-form .lsa-attach-chip').length === 2);
    await page.click('.chat-automation-primary');
    await page.waitForFunction(() => window.__requests.some(r => r.action === 'enroll'));
    const enroll = await page.evaluate(() => window.__requests.find(r => r.action === 'enroll'));
    assert.equal(enroll.requirement, '参考所附图片完成任务');
    assert.equal(enroll.images.length, 2);
    assert.equal(enroll.images[0].mimeType, 'image/png');
    assert.equal(enroll.images[1].mimeType, 'image/gif');
    const storedJson = await page.evaluate(() => JSON.stringify(localStorage));
    assert.ok(!storedJson.includes(PNG_1X1), 'localStorage must not persist image base64');

    // 6. Expand progress bar, verify goal images lazily fetch and display.
    await page.waitForSelector('.lsa-progress:not([hidden])');
    await page.click('.lsa-disclosure');
    await page.waitForFunction(() => document.querySelectorAll('.lsa-goal-images img').length === 2);
    await page.waitForFunction(() => {
      const btn = document.querySelector('[data-control=amend]');
      return btn && btn.getBoundingClientRect().height >= 30 &&
        document.querySelector('.lsa-detail').getAnimations().length === 0;
    });
    await page.screenshot({ path: path.join(output, 'desktop-goal-images.png') });

    // 7. Amend with pasted image and empty text.
    await page.$eval('[data-control=amend]', el => el.scrollIntoView({ block: 'center' }));
    await page.click('[data-control=amend]');
    await page.waitForSelector('.lsa-editor-box textarea[data-field=amend]');
    await page.evaluate(b64 => {
      const bytes = Uint8Array.from(atob(b64), c => c.charCodeAt(0));
      const file = new File([bytes], 'amend.png', { type: 'image/png' });
      const dt = new DataTransfer();
      dt.items.add(file);
      document.querySelector('textarea[data-field=amend]').dispatchEvent(new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true }));
    }, PNG_1X1);
    await page.waitForFunction(() => document.querySelectorAll('.lsa-editor-box .lsa-attach-chip').length === 1);
    await page.click('[data-control=submit_amend]');
    await page.waitForFunction(() => window.__requests.some(r => r.action === 'control' && r.control.action === 'amend'));
    const amend = await page.evaluate(() => window.__requests.find(r => r.action === 'control' && r.control.action === 'amend'));
    assert.equal(amend.images.length, 1);
    assert.ok(amend.control.requirement.includes('补充要求：参考所附图片'));
    await page.waitForFunction(() => document.querySelectorAll('.lsa-goal-images .lsa-image-tag').length === 1);
    assert.equal(await page.$eval('.lsa-goal-images .lsa-image-tag', el => el.textContent), '补充');

    // 8. Return for repair with image attachment.
    await page.evaluate(() => {
      const view = window.__state.goals.get('chatgpt-img-smoke');
      view.goal.phase = 'awaiting_acceptance';
      view.goal.control_revision++;
      view.revision++;
      view.runtime.acceptedArtifactHash = 'deadbeef';
      view.result = { artifactHash: 'deadbeef' };
      return window.lingerSessionAutonomy.refresh();
    });
    await page.waitForSelector('[data-control=return_for_repair]');
    await page.$eval('[data-control=return_for_repair]', el => el.scrollIntoView({ block: 'center' }));
    await page.click('[data-control=return_for_repair]');
    await page.waitForSelector('.lsa-editor-box input[type=file]');
    const repairInput = await page.$('.lsa-editor-box input[type=file]');
    await repairInput.uploadFile(gifPath);
    await page.waitForFunction(() => document.querySelectorAll('.lsa-editor-box .lsa-attach-chip').length === 1);
    await page.click('[data-control=submit_repair]');
    await page.waitForFunction(() => window.__requests.some(r => r.action === 'control' && r.control.action === 'return_for_repair'));
    const repair = await page.evaluate(() => window.__requests.find(r => r.action === 'control' && r.control.action === 'return_for_repair'));
    assert.equal(repair.images.length, 1);
    assert.equal(repair.control.reason, '请参考所附图片修复');
    await page.waitForFunction(() => document.querySelectorAll('.lsa-goal-images img').length === 4);

    // 9. Verify pending image reload recovery on a fresh session.
    await page.evaluate(() => {
      window.__state.sessionId = 'chatgpt-reload-smoke';
      window.__state.dropNextEnroll = true;
      window.lingerSessionAutonomy.setContext({ sessionId: 'chatgpt-reload-smoke', title: '重载会话', workspace: '/tmp/proj' });
    });
    await page.click('.chat-auto-entry');
    await page.waitForSelector('#chat-automation[open] .lsa-form input[type=file]');
    await (await page.$('.lsa-form input[type=file]')).uploadFile(pngPath);
    await page.waitForFunction(() => document.querySelectorAll('.lsa-form .lsa-attach-chip').length === 1);
    await page.click('.chat-automation-primary');
    await page.waitForFunction(() => document.querySelector('#linger-goal-error')?.textContent.includes('登记尚未确认'));
    const pendingEntry = await page.evaluate(() => {
      for (let i = 0; i < localStorage.length; i++) {
        const k = localStorage.key(i);
        if (k.includes('.chatgpt-reload-smoke.registration')) {
          return { key: k, raw: localStorage.getItem(k), parsed: JSON.parse(localStorage.getItem(k)) };
        }
      }
      return null;
    });
    assert.ok(pendingEntry, 'pending registration record should exist in localStorage');
    assert.equal(pendingEntry.parsed.imageCount, 1);
    assert.ok(!pendingEntry.raw.includes(PNG_1X1), 'pending record must not store base64');

    // Reload page: form should unlock cleanly after registration check returns null.
    await page.reload({ waitUntil: 'domcontentloaded' });
    await page.evaluate(() => {
      const life = new AbortController();
      window.__state.sessionId = 'chatgpt-reload-smoke';
      window.lingerSessionAutonomy.setContext({ sessionId: 'chatgpt-reload-smoke', title: '重载会话', workspace: '/tmp/proj' });
      window.lingerInitChatActions({
        desktop: true,
        root: document.querySelector('.linger-ui-main'),
        chatRoot: document.querySelector('.linger-ui-main'),
        automationHeader: document.querySelector('.linger-ui-main__header'),
        life,
        localStorage,
        getAutomationContext: () => ({ sessionId: window.__state.sessionId, title: '重载会话', workspace: '/tmp/proj' }),
        automationMode: () => 'off',
        readAutomationReply: () => ({}),
      });
    });
    await page.click('.chat-auto-entry');
    await page.waitForFunction(() => document.querySelector('#linger-goal-error')?.textContent.includes('页面刷新后请先核对原登记'));
    await page.click('.chat-automation-primary');
    await page.waitForFunction(() => document.querySelector('#linger-goal-error')?.textContent.includes('请重新添加图片后再提交'));
    assert.equal(await page.$eval('.lsa-form textarea', el => el.readOnly), false);

    // 10. Check mobile viewport (390x844) target sizes & no horizontal overflow.
    await page.setViewport({ width: 390, height: 844 });
    const mobileMetrics = await page.evaluate(() => {
      const btn = document.querySelector('.lsa-form .lsa-attach-btn').getBoundingClientRect();
      const dialog = document.querySelector('#chat-automation').getBoundingClientRect();
      const body = document.querySelector('.chat-automation-body');
      return { btnHeight: btn.height, dialogWidth: dialog.width, scrollOverflow: body.scrollWidth > body.clientWidth + 1 };
    });
    assert.ok(mobileMetrics.btnHeight >= 44, 'mobile attach button should be >= 44px');
    assert.ok(!mobileMetrics.scrollOverflow, 'mobile dialog body must not overflow horizontally');
    await page.screenshot({ path: path.join(output, 'mobile-enroll-images.png') });

    assert.deepEqual(errors, []);
    console.log('session-autonomy-images-smoke PASSED');
  } finally {
    await browser.close();
    server.close();
  }
}

main().catch(err => {
  console.error(err);
  process.exit(1);
});
