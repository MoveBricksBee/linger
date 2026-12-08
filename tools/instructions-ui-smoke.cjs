// Actual shared conversation menu + inventory renderer, in a separate Edge fixture.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const http = require('node:http');
const cp = require('node:child_process');
const originalSpawn = cp.spawn;
cp.spawn = (command, args, options) => originalSpawn(command, args, { ...options, windowsHide: true });
require('node:module').syncBuiltinESMExports();
const puppeteer = require(process.env.LINGER_PUPPETEER_PATH || path.join(os.tmpdir(), 'linger-mobile-probe/node_modules/puppeteer-core'));
const root = path.resolve(__dirname, '..');
const output = path.join(root, '.linger-recon/instructions'); fs.mkdirSync(output, { recursive: true });
const requests = [], errors = [], held = [];
let hold = false, holdAction = '', fail = false, legacy = false, toggleConflict = false,
  failRefreshAfterToggle = false, failNextList = false, partialHost = false, browser;
const snapshotExpired = '目录快照已过期，请刷新后查看原文';
const source = [
  '---', 'name: fixture', '---', '# 文档标题', '',
  '| 内容 | 格式 |', '| --- | --- |', '| 列表 | Markdown |', '',
  '- 第一项', '', '```text', 'example', '```', '',
  '[参考文件](references/guide.md) ![示意图](/fixture-image.png)', '',
  '<script>window.injected=true</script>', '', '原文仅展示',
].join('\n');
let expiredReads = 0, renewOnExpiry = null;
const inventory = {
  ok: true, revision:'fixture-revision', context: { contextId: 'fixture-binding', hostId: 'fixture-host', engine: 'chatgpt', transport: 'silent', workspace: 'C:/项目/测试' },
  capabilities: { skill: 'read_only', rule: 'read_only', observeHost: true },
  resources: [
    { kind: 'skill', resourceId: 'skill-a', name: 'canvas-design', description: 'Create beautiful visual art in .png and .pdf documents using design philosophy. You should use this skill when the user asks to create a poster, piece of art, design, or other static piece. Create original visual designs, never copying existing artists’ work to avoid copyright violations.', sourceKind: 'project', path: 'C:/项目/.claude/skills/review/SKILL.md',
      contentRevision: 'v1', configuredMode: 'manual', observedLoaded: 'unknown', controllable:true, reason: '当前宿主版本尚未通过启停认证', importChain: [],
      configurationObservations:[{scope:'project_local',value:'off',sourcePath:'C:/项目/.claude/settings.local.json',adoption:'unverified',impact:'按名称匹配，同名来源可能同时受影响'}] },
    { kind: 'rule', resourceId: 'rule-a', name: '<img src=x onerror=window.injected=true>', description: '', sourceKind: 'project', path: 'C:/项目/CLAUDE.md',
      contentRevision: 'v1', configuredMode: 'conditional', conditions:{paths:'src/**/*.ts'}, applicability:'unknown', observedLoaded: 'unknown', reason: '当前宿主版本尚未通过启停认证', integrationRole: true, importChain: ['C:/项目/入口.md'] },
    { kind: 'rule', resourceId: 'rule-b', name: '用户规则', description: '', sourceKind: 'user', path: 'C:/用户/.claude/CLAUDE.md',
      contentRevision: 'v1', configuredMode: 'unknown', observedLoaded: 'unknown', reason: '只读', importChain: [] },
  ], coverage: { gaps: ['团队、插件来源尚未完整枚举', '宿主加载证据待确认'],byKind:{skill:{gaps:['Skill 专属来源缺口']},rule:{gaps:['Rule 专属来源缺口']}} },
};
const fixture = desktop => `<!doctype html><html data-theme="dark"><meta charset="utf-8"><style>
html{font:14px/1.5 'Segoe UI',sans-serif;background:#0b0f1a;color:#e8ecf8;--surface:#131a2b;--text:#e8ecf8;--muted:#a2acc4;--accent:#a79bff;--accent-soft:#7c6ff724;--border:#94a3d033}
body{margin:0}#header{position:relative;display:flex;justify-content:flex-end;gap:10px;padding:12px}button{cursor:pointer}.chat-actions-menu[hidden]{display:none}
.chat-actions-menu{background:var(--surface);padding:10px;position:absolute;right:10px;top:55px}.chat-actions-menu button{color:inherit;background:transparent;border:0;padding:12px}
</style><link rel="stylesheet" href="/assets/linger-automation.css"><link rel="stylesheet" href="/assets/linger-instructions.css"><link rel="stylesheet" href="/assets/linger-artifacts.css">
<body><main id="root"><section id="chat"><header id="header"></header></section></main>
<script>window.fixtureContext={sessionId:'fixture-session'};window.calls=[];
const request=async request=>{window.calls.push(request);const response=await fetch('/api/instructions',{method:'POST',body:JSON.stringify(request)});const result=await response.json();if(!response.ok){const error=Error(result.error);if(!${desktop})error.status=response.status;throw error;}return result;};
window.__TAURI_INTERNALS__={invoke:(name,args)=>request(args.request)};window.lingerMobileApi=(url,body)=>request(body);history.replaceState({view:'fixture-session'},'');
</script><link rel="stylesheet" href="/assets/linger-interactions.css">
${desktop ? '' : '<script src="/markdown-it.umd.min.js"></script>'}
<script src="/assets/linger-artifacts.js"></script><script src="/assets/linger-interactions.js"></script><script src="/assets/linger-instructions.js"></script><script src="/assets/linger-automation.js"></script><script>
window.life=new AbortController();window.context={desktop:${desktop},root:document.querySelector('#root'),chatRoot:document.querySelector('#chat'),automationHeader:document.querySelector('#header'),life,scope:'fixture',localStorage,getAutomationContext:()=>window.fixtureContext};
window.lingerInitChatActions(window.context);
</script></body></html>`;
const server = http.createServer(async (req, res) => {
  const url = new URL(req.url, 'http://fixture');
  if (url.pathname === '/') { res.setHeader('content-type', 'text/html; charset=utf-8'); return res.end(fixture(url.searchParams.has('desktop'))); }
  if (url.pathname === '/api/instructions') {
    let raw = ''; for await (const chunk of req) raw += chunk;
    const body = JSON.parse(raw); requests.push(body);
    const respond = () => {
      res.setHeader('content-type', 'application/json');
      if (legacy) {res.statusCode=404;return res.end(JSON.stringify({error:legacy}));}
      if (fail) { res.statusCode = 409; return res.end(JSON.stringify({ error: 'fixture directory failure' })); }
      if (body.action === 'list' && failNextList) {
        failNextList = false; res.statusCode = 409; return res.end(JSON.stringify({error:'fixture follow-up refresh failure'}));
      }
      if (body.action === 'toggle') {
        if (toggleConflict) return res.end(JSON.stringify({ok:false, conflict:true}));
        inventory.resources[0].configuredMode = body.enabled ? 'manual' : 'disabled';
        failNextList = failRefreshAfterToggle;
        return res.end(JSON.stringify({ok:true, enabled:body.enabled, adoption:'unverified'}));
      }
      if (body.action === 'observe_host') return res.end(JSON.stringify({ok:true, contextId:'fixture-binding',
        complete:!partialHost, rows:[{resourceId:'skill-a',state:partialHost?'native_catalog_absent':'native_catalog_enabled'}]}));
      if (body.action === 'content') {
        const resource = inventory.resources.find(row => row.resourceId === body.resourceId);
        if (expiredReads > 0) {
          expiredReads--;
          if (renewOnExpiry) {
            inventory.revision = renewOnExpiry.inventoryRevision;
            resource.contentRevision = renewOnExpiry.contentRevision;
            renewOnExpiry = null;
          }
          res.statusCode = 409;
          return res.end(JSON.stringify({ error: snapshotExpired }));
        }
        if (body.inventoryRevision !== inventory.revision || body.contentRevision !== resource?.contentRevision) {
          res.statusCode = 409;
          return res.end(JSON.stringify({ error: 'fixture content request used old revisions' }));
        }
        return res.end(JSON.stringify({ text: source }));
      }
      res.end(JSON.stringify(inventory));
    };
    if (body.action === 'cancel') {res.setHeader('content-type','application/json');res.end(JSON.stringify({ok:true,cancelled:true}));return;}
    if (hold || body.action === holdAction) held.push(respond); else respond(); return;
  }
  const relative = url.pathname.slice(1);
  if (relative === 'markdown-it.umd.min.js') {
    res.setHeader('content-type', 'text/javascript');
    return res.end(fs.readFileSync(path.join(root, 'src-tauri/src/mobile/web', relative)));
  }
  if (!/^assets\/(?:linger-(?:interactions|instructions|automation|artifacts)\.(?:js|css)|(?:vendor|charts|rolldown-runtime)-[\w-]+\.js)$/.test(relative)) { res.statusCode = 404; return res.end(); }
  res.setHeader('content-type', relative.endsWith('.js') ? 'text/javascript' : 'text/css');
  res.end(fs.readFileSync(path.join(root, 'frontend', relative)));
});
const screenshotMenu = async (page, name) => {
  const clip = await page.$eval('.chat-actions-menu', node => {
    const rect=node.getBoundingClientRect(),x=Math.max(0,rect.x-10),y=Math.max(0,rect.y-10);
    return {x,y,width:Math.min(innerWidth-x,rect.width+20),height:Math.min(innerHeight-y,rect.height+20)};
  });
  await page.screenshot({path:path.join(output,name),clip});
};
const dialogBounds = page => page.$eval('.linger-instructions', async node => {
  node.getBoundingClientRect();
  await Promise.all(node.getAnimations().map(animation => animation.finished.catch(() => {})));
  const { x, y, width, height } = node.getBoundingClientRect();
  return { x, y, width, height, viewportWidth: innerWidth, viewportHeight: innerHeight };
});
function assertCentered(bounds) {
  assert.ok(Math.abs(2 * bounds.x + bounds.width - bounds.viewportWidth) < 1, JSON.stringify(bounds));
  assert.ok(Math.abs(2 * bounds.y + bounds.height - bounds.viewportHeight) < 1, JSON.stringify(bounds));
}
async function dragResizeHandle(page, dx, dy) {
  const { x, y } = await page.$eval('.instructions-resize', handle => {
    const rect = handle.getBoundingClientRect();
    return { x: rect.x + rect.width / 2, y: rect.y + rect.height / 2 };
  });
  await page.mouse.move(x, y);
  await page.mouse.down();
  try { await page.mouse.move(x + dx, y + dy, { steps: 6 }); }
  finally { await page.mouse.up(); }
}
(async () => {
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const executablePath = process.env.CHROME_PATH || (process.platform === 'darwin'
    ? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'
    : 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe');
  browser = await puppeteer.launch({ executablePath, headless: true, args: ['--no-first-run'] });
  const page = await browser.newPage(); page.on('pageerror', error => errors.push(error.message));
  const imageRequests = [];
  page.on('request', request => {
    if (request.url().endsWith('/fixture-image.png')) imageRequests.push(request.url());
  });
  const base = 'http://127.0.0.1:' + server.address().port;
  for (const desktop of [true, false]) {
    await page.emulateMediaFeatures([]);
    await page.setViewport({ width: desktop ? 1100 : 390, height: 800 });
    await page.goto(base + (desktop ? '/?desktop' : '/'));
    hold = true;
    await page.click('.chat-more-entry');
    const entry = await page.$eval('.instructions-menu-entry',node=>{
      const rect=node.getBoundingClientRect();const style=getComputedStyle(node);
      return {display:style.display,height:rect.height,width:rect.width,name:document.getElementById(node.getAttribute('aria-labelledby'))?.textContent,description:document.getElementById(node.getAttribute('aria-describedby'))?.textContent,icon:node.querySelector('svg')?.getAttribute('aria-hidden')};
    });
    assert.equal(entry.display,'grid'); assert.ok(entry.height>=44); assert.equal(entry.name,'Skills / Rules'); assert.equal(entry.description,'技能与规则'); assert.equal(entry.icon,'true');
    await page.$eval('.chat-actions-menu',async node=>{await Promise.all(node.getAnimations().map(a=>a.finished.catch(()=>{})));});
    await screenshotMenu(page,desktop?'desktop-entry-menu.png':'phone-entry-menu.png');
    await page.click('.instructions-menu-entry');
    await page.waitForSelector('.instructions-skeleton');
    assert.equal(await page.$eval('.instructions-observe', node => node.disabled), true);
    hold = false; for (const respond of held.splice(0)) respond();
    await page.waitForSelector('.instructions-resource');
    await page.$eval('.linger-instructions', async node => { await Promise.all(node.getAnimations().map(animation => animation.finished.catch(()=>{}))); });
    const sheet = await page.$eval('.linger-instructions', node => {
      const rect = node.getBoundingClientRect();
      return { compact:node.dataset.compact, height:rect.height, bottom:rect.bottom, viewport:innerHeight,
        project:node.querySelector('.instructions-project').textContent };
    });
    assert.equal(sheet.compact,'true'); assert.equal(sheet.project,'测试');
    assert.ok(sheet.height < sheet.viewport * .72 && (desktop || Math.abs(sheet.bottom-sheet.viewport)<1), JSON.stringify(sheet));
    const compact = await page.$eval('.instructions-resource', node => {
      const description = node.querySelector('.instructions-description');
      return {height:node.getBoundingClientRect().height, descriptionHeight:description.getBoundingClientRect().height,
        lineHeight:parseFloat(getComputedStyle(description).lineHeight), expanded:node.querySelector('details').open,
        hiddenControls:!node.querySelector('.instructions-toggle').checkVisibility(),
        hiddenPath:!node.querySelector('.instructions-path').checkVisibility()};
    });
    assert.ok(compact.height<120, JSON.stringify(compact));
    assert.ok(compact.descriptionHeight<=compact.lineHeight+1, JSON.stringify(compact));
    assert.equal(compact.expanded,false); assert.ok(compact.hiddenControls&&compact.hiddenPath);
    await page.screenshot({path:path.join(output,desktop?'desktop-overview.png':'phone-overview.png')});
    await page.focus('.instructions-heading h2');
    await page.keyboard.down('Shift'); await page.keyboard.press('Tab'); await page.keyboard.up('Shift');
    assert.equal(await page.$eval(desktop ? '.instructions-resize' : '.instructions-coverage > summary', node => document.activeElement === node), true);
    await page.keyboard.press('Tab');
    assert.equal(await page.$eval('.instructions-close',node=>document.activeElement===node),true);
    if (desktop) {
      const initialBounds = await dialogBounds(page);
      assertCentered(initialBounds);
      await dragResizeHandle(page, 80, 48);
      const enlarged = await dialogBounds(page);
      assertCentered(enlarged);
      assert.equal(enlarged.width, initialBounds.width + 160);
      assert.equal(enlarged.height, initialBounds.height + 96);
      await page.screenshot({ path: path.join(output, 'desktop-resized.png') });

      await page.setViewport({ width: 520, height: 420 });
      const narrow = await dialogBounds(page);
      assertCentered(narrow);
      assert.ok(narrow.x > 0 && narrow.y > 0, JSON.stringify(narrow));
      await page.setViewport({ width: 1100, height: 800 });
      assert.deepEqual(await dialogBounds(page), enlarged);

      await dragResizeHandle(page, -380, -230);
      const minimum = await dialogBounds(page);
      assertCentered(minimum);
      assert.equal(minimum.width, 440);
      assert.equal(minimum.height, 360);
      await page.focus('.instructions-resize');
      await page.keyboard.press('ArrowRight');
      await page.keyboard.press('ArrowDown');
      const keyboardSize = await dialogBounds(page);
      assert.equal(keyboardSize.width, minimum.width + 24);
      assert.equal(keyboardSize.height, minimum.height + 24);
      await page.keyboard.press('Enter');
      assert.deepEqual(await dialogBounds(page), initialBounds);

      const closing = await page.evaluate(() => {
        document.querySelector('.instructions-close').click();
        const shell = document.querySelector('.linger-instructions');
        return {state:shell.dataset.state,open:shell.open,hidden:shell.hidden,rows:shell.querySelectorAll('.instructions-resource').length};
      });
      assert.deepEqual(closing,{state:'closing',open:true,hidden:false,rows:1});
      await page.$eval('.instructions-menu-entry', node => node.click());
      await page.waitForSelector('.instructions-resource');
      await page.evaluate(() => new Promise(resolve => setTimeout(resolve,250)));
      assert.equal(await page.$eval('.linger-instructions', node => node.open && !node.hidden && !node.classList.contains('instructions-fallback')), true, 'Reopening interrupts exit without a stale close');
      await page.evaluate(() => { document.documentElement.dataset.perf='max'; });
      assert.equal(await page.$eval('.linger-instructions', node => getComputedStyle(node).transitionDuration), '0s');
      await page.evaluate(() => { delete document.documentElement.dataset.perf; });
    } else assert.equal(await page.$('.instructions-resize'), null);
    await page.click('.instructions-details summary');
    await page.$eval('.instructions-resource', async node => { await Promise.all(node.getAnimations({subtree:true}).map(animation => animation.finished.catch(()=>{}))); });
    assert.ok(await page.$eval('.instructions-details',node=>node.textContent.includes('项目本地配置声明：隐藏；宿主采用情况待确认')));
    assert.ok(await page.$eval('.instructions-coverage',node=>node.textContent.includes('Skill 专属来源缺口')&&!node.textContent.includes('Rule 专属来源缺口')));
    await page.screenshot({path:path.join(output,desktop?'desktop-config-declaration.png':'phone-config-declaration.png')});
    const beforePreview = requests.length;
    await page.focus('.instructions-render');
    await page.keyboard.press('Enter');
    await page.waitForSelector('.instructions-markdown h1', { visible: true });
    assert.deepEqual(requests.slice(beforePreview).map(row => row.action), ['content']);
    assert.equal(await page.$eval('.instructions-original', node => node.hidden), true);
    assert.equal(await page.$eval('.instructions-render', node => node === document.activeElement && node.getAttribute('aria-expanded') === 'true'), true);
    assert.deepEqual(await page.$eval('.instructions-markdown', node => ({
      heading: node.querySelector('h1')?.textContent,
      table: node.querySelector('td')?.textContent,
      list: node.querySelector('li')?.textContent,
      code: node.querySelector('pre code')?.textContent,
      imageAlt: node.textContent.includes('示意图'),
      frontmatterHidden: !node.textContent.includes('name: fixture'),
      activeMarkup: Boolean(node.querySelector('script,img,a[href]')),
    })), { heading: '文档标题', table: '列表', list: '第一项', code: 'example\n', imageAlt: true, frontmatterHidden: true, activeMarkup: false });
    await page.keyboard.press('Tab');
    assert.equal(await page.$eval('.instructions-read', node => node === document.activeElement), true);
    await page.keyboard.press('Enter');
    assert.equal(await page.$eval('.instructions-original', node => node.textContent), source);
    assert.equal(await page.$eval('.instructions-markdown', node => node.hidden), true);
    await page.keyboard.press('Enter');
    assert.deepEqual(requests.slice(beforePreview).map(row => row.action), ['content']);
    await dialogBounds(page);
    await page.click('.instructions-details summary');
    assert.equal(await page.$eval('.instructions-target', node => node.textContent.includes('C:/项目/测试')), true);
    assert.equal(await page.$eval('.instructions-tabs [aria-selected=true]', node => node.textContent), 'Skills 1');
    await page.click('.instructions-details summary');
    await page.waitForFunction(() => {
      const card = document.querySelector('.instructions-resource');
      return card.querySelector('details').open && !card.dataset.revealing;
    });
    const writes = () => requests.filter(row=>row.action==='toggle').length;
    const before = writes();
    await page.click('.instructions-toggle');
    assert.ok(await page.$eval('.instructions-confirmation', node=>!node.hidden && node.textContent.includes('影响此项目')));
    assert.equal(writes(), before, 'Opening confirmation leaves the source file untouched');
    await page.keyboard.press('Escape');
    assert.ok(await page.$eval('.instructions-toggle', node=>!node.hidden && document.activeElement===node));
    await page.click('.instructions-toggle');
    holdAction = 'toggle'; await page.click('.instructions-confirm-apply');
    await page.waitForFunction(()=>document.querySelector('.instructions-refresh').disabled);
    await page.waitForFunction(()=>window.calls.filter(call=>call.action==='toggle').length===1);
    await page.click('[data-kind="rule"]');
    await page.click('[data-kind="skill"]');
    assert.ok(await page.$eval('.instructions-toggle', node=>node.disabled));
    await page.$eval('.instructions-toggle', node=>node.click());
    assert.equal(writes(), before + 1, 'Rerenders cannot duplicate an in-flight mutation');
    holdAction = ''; for (const respond of held.splice(0)) respond();
    await page.waitForFunction(()=>document.querySelector('.instructions-toggle')?.textContent==='恢复原文件');
    assert.equal(await page.$eval('.instructions-details',node=>node.open),true);
    assert.equal(await page.$eval('.instructions-resource-summary .instructions-chip--danger',node=>node.checkVisibility()&&node.textContent==='来源已停用'),true,'The badge describes the file state');
    if (desktop) {
      toggleConflict = true;
      await page.click('.instructions-toggle'); await page.click('.instructions-confirm-apply');
      await page.waitForFunction(()=>document.querySelector('.instructions-status')?.textContent.includes('已保留现有文件'));
      assert.equal(await page.$eval('.instructions-status', node=>node.dataset.tone), 'error');
      assert.equal(await page.$eval('.instructions-toggle', node=>node.textContent), '恢复原文件');
      toggleConflict = false;
      failRefreshAfterToggle = true;
    }
    await page.click('.instructions-toggle'); await page.click('.instructions-confirm-apply');
    if (desktop) {
      await page.waitForFunction(()=>document.querySelector('.instructions-status')?.textContent.includes('fixture follow-up refresh failure'));
      assert.ok(await page.$eval('.instructions-status', node=>node.dataset.tone==='error' && node.textContent.includes('原文件已恢复')));
      assert.ok(await page.$eval('.instructions-toggle', node=>node.disabled), 'A stale directory cannot accept another write');
      failRefreshAfterToggle = false; await page.click('.instructions-refresh');
    }
    await page.waitForFunction(()=>document.querySelector('.instructions-toggle')?.textContent==='停用项目来源');
    await page.click('.instructions-details summary');
    holdAction = 'observe_host'; await page.click('.instructions-observe');
    await page.waitForFunction(()=>document.querySelector('.instructions-observe').getAttribute('aria-busy')==='true');
    await page.click('[data-kind="rule"]');
    assert.ok(await page.$eval('.instructions-observe', node=>node.hidden));
    assert.ok(await page.$eval('.instructions-status', node=>node.hidden), 'Skill verification status stays off the Rules tab');
    assert.ok(await page.$eval('.linger-instructions', (node,height)=>Math.abs(node.getBoundingClientRect().height-height)<1,sheet.height),
      'Switching between short lists keeps the sheet height stable');
    holdAction = ''; for (const respond of held.splice(0)) respond();
    await page.click('[data-kind="skill"]');
    await page.waitForFunction(()=>document.querySelector('.instructions-evidence')?.textContent.includes('宿主目录确认：已启用'));
    assert.match(await page.$eval('.instructions-status', node=>node.textContent), /展开条目查看/);
    if (desktop) {
      partialHost = true; await page.click('.instructions-observe');
      await page.waitForFunction(()=>document.querySelector('.instructions-evidence')?.dataset.state==='native_catalog_unverified');
      assert.equal(await page.$eval('.instructions-status', node=>node.dataset.tone), 'warning'); partialHost = false;
    }
    await page.click('[data-kind="rule"]');
    assert.equal((await page.$$('.instructions-resource')).length, 2);
    assert.equal(await page.evaluate(() => window.injected), undefined);
    await page.select('.instructions-filters select', 'user');
    assert.equal((await page.$$('.instructions-resource')).length, 1);
    await page.click('[data-kind="skill"]');
    assert.equal(await page.$eval('.instructions-filters select', node=>node.value), '');
    await page.click('[data-kind="rule"]');
    await page.type('.instructions-filters input', '不存在');
    assert.ok(await page.$('.instructions-empty'));
    assert.equal(await page.$eval('.instructions-result-count',node=>node.textContent.includes('0 / 2')),true);
    await page.click('.instructions-results button');
    assert.equal(await page.$eval('.instructions-filters input',node=>document.activeElement===node && !node.value),true);
    await page.click('.instructions-details summary');
    await page.$eval('.instructions-resource', async node => { await Promise.all(node.getAnimations({subtree:true}).map(animation => animation.finished.catch(()=>{}))); });
    const beforeExpiredRead = requests.length;
    const oldInventoryRevision = inventory.revision;
    const oldContentRevision = inventory.resources[1].contentRevision;
    const newInventoryRevision = desktop ? 'fixture-desktop-renewed' : 'fixture-phone-renewed';
    const newContentRevision = desktop ? 'v2' : oldContentRevision;
    expiredReads = 1;
    renewOnExpiry = { inventoryRevision: newInventoryRevision, contentRevision: newContentRevision };
    holdAction = 'content'; await page.focus('.instructions-read'); await page.keyboard.press('Enter');
    await page.waitForFunction(()=>document.querySelector('.instructions-original')?.getAttribute('aria-busy')==='true');
    assert.ok(await page.$eval('.instructions-read',node=>document.activeElement===node), 'Reading preserves keyboard focus');
    await dialogBounds(page);
    await page.click('[data-kind="skill"]'); await page.click('[data-kind="rule"]');
    assert.ok(await page.$eval('.instructions-details',node=>node.open), 'Tab switches preserve the open disclosure');
    assert.equal(await page.$eval('.instructions-read',node=>node.getAttribute('aria-disabled')), 'true', 'An original already being fetched stays in flight');
    holdAction = 'list'; for (const respond of held.splice(0)) respond();
    await page.waitForFunction(() => document.querySelector('.instructions-content').getAttribute('aria-busy') === 'true');
    assert.equal(await page.$eval('.instructions-original', node => node.getAttribute('aria-busy')), 'true');
    holdAction = ''; for (const respond of held.splice(0)) respond();
    assert.ok(await page.$eval('.instructions-details',node=>node.textContent.includes('src/**/*.ts')&&node.textContent.includes('当前是否匹配待宿主确认')));
    assert.ok(await page.$eval('.instructions-coverage',node=>node.textContent.includes('Rule 专属来源缺口')&&!node.textContent.includes('Skill 专属来源缺口')));
    await page.waitForFunction(() => document.querySelector('.instructions-original')?.textContent.includes('原文仅展示'));
    const renewal = requests.slice(beforeExpiredRead);
    assert.deepEqual(renewal.map(request => request.action), ['content', 'list', 'content']);
    assert.equal(renewal[0].inventoryRevision, oldInventoryRevision);
    assert.equal(renewal[0].contentRevision, oldContentRevision);
    assert.equal(renewal[2].inventoryRevision, newInventoryRevision);
    assert.equal(renewal[2].contentRevision, newContentRevision);
    assert.equal(renewal[2].resourceId, renewal[0].resourceId);
    assert.equal(renewal[2].contextId, renewal[0].contextId);
    const readingFits = height => {
      const shell = document.querySelector('.linger-instructions'), body = shell.querySelector('.instructions-original');
      const viewport = shell.querySelector('.instructions-content').getBoundingClientRect(), preview = body.getBoundingClientRect();
      return shell.dataset.reading==='true' && shell.getBoundingClientRect().height>height+40 &&
        preview.top>=viewport.top && preview.top+Math.min(preview.height,48)<=viewport.bottom;
    };
    await page.waitForFunction(readingFits, {timeout:3500}, sheet.height).catch(async error=>{
      const layout = await page.$eval('.linger-instructions', shell => ({
        reading:shell.dataset.reading, shell:shell.getBoundingClientRect().toJSON(),
        content:shell.querySelector('.instructions-content').getBoundingClientRect().toJSON(),
        preview:shell.querySelector('.instructions-original').getBoundingClientRect().toJSON(),
      }));
      throw Error('Original must stay in view after reading. ' + JSON.stringify({desktop, initial:sheet.height, ...layout}), {cause:error});
    });
    const readRequests = requests.filter(row=>row.action==='content').length;
    await page.click('.instructions-read');
    assert.equal(await page.$eval('.instructions-original', node => node.hidden), true);
    assert.equal(await page.$eval('.linger-instructions', node => node.dataset.reading), 'false');
    await page.click('.instructions-read');
    assert.equal(await page.$eval('.instructions-original', node => node.hidden), false);
    assert.equal(requests.filter(row=>row.action==='content').length,readRequests,'Reopening cached original needs no duplicate request');
    await page.click('.instructions-render');
    await page.waitForSelector('.instructions-markdown h1', { visible: true });
    assert.equal(requests.filter(row=>row.action==='content').length, readRequests, 'Preview uses the renewed file content');
    await page.click('.instructions-read');
    if (desktop) {
      const otherRule = '.instructions-resource[data-resource-id="rule-b"]';
      await page.click(otherRule + ' summary');
      const beforeRetry = requests.length;
      expiredReads = 2;
      await page.focus(otherRule + ' .instructions-read');
      await page.keyboard.press('Enter');
      await page.waitForFunction(text => document.querySelector('[data-resource-id="rule-b"] .instructions-original')?.textContent === text, {}, snapshotExpired);
      assert.deepEqual(requests.slice(beforeRetry).map(request => request.action), ['content', 'list', 'content']);
      assert.equal(await page.$eval(otherRule + ' .instructions-read', node => document.activeElement === node), true);
      await page.click(otherRule + ' summary');
    }
    hold = true; await page.click('.instructions-refresh');
    assert.equal((await page.$$('.instructions-resource')).length,2,'Refresh retains the current list');
    assert.equal(await page.$eval('.instructions-read',node=>node.disabled),true);
    hold = false; for (const respond of held.splice(0)) respond();
    await page.waitForFunction(()=>document.querySelector('.instructions-content').getAttribute('aria-busy')==='false');
    assert.equal(await page.$eval('.instructions-details',node=>node.open),true,'Refresh retains expanded details');
    assert.equal(await page.$eval('.instructions-original',node=>!node.hidden && node.textContent.includes('原文仅展示')),true);
    assert.equal(await page.evaluate(() => window.injected), undefined);
    await page.focus('[data-kind="rule"]'); await page.keyboard.press('Home');
    assert.equal(await page.$eval('.instructions-tabs [aria-selected=true]', node => node.dataset.kind), 'skill');
    await page.keyboard.press('End');
    assert.equal(await page.$eval('.instructions-tabs [aria-selected=true]', node => node.dataset.kind), 'rule');
    assert.equal(await page.$eval('.linger-instructions', node => node.dataset.panel), 'rule');
    assert.match(await page.$eval('.instructions-tab-indicator', node => getComputedStyle(node).transform), /matrix/);
    for (const width of desktop ? [1100, 760] : [430, 390, 320]) {
      await page.setViewport({ width, height: 700 });
      const dimensions = await page.$eval('.linger-instructions', node => ({ width: node.getBoundingClientRect().width, scroll: node.scrollWidth, client: node.clientWidth }));
      assert.ok(dimensions.width <= width && dimensions.scroll <= dimensions.client + 1, JSON.stringify(dimensions));
    }
    await page.screenshot({ path: path.join(output, desktop ? 'desktop.png' : 'phone.png') });
    await page.evaluate(() => {
      document.documentElement.style.cssText = '--surface:#fff;--text:#142033;--muted:#5b6880;--accent:#5b4fe0;--border:#14203322;--linger-ui-main-header-bg:#fff;--linger-ui-text:#142033;--linger-ui-text-muted:#5b6880;--linger-ui-accent:#5b4fe0;--linger-ui-border:#14203322';
      document.documentElement.dataset.theme = 'light';
    });
    await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
    assert.equal(await page.$eval('.linger-instructions',node=>getComputedStyle(node).transform),'none');
    assert.equal(await page.$eval('.linger-instructions',node=>getComputedStyle(node).transitionDuration),'0s');
    await page.setViewport({ width: desktop ? 900 : 390, height: 450 });
    await page.screenshot({ path: path.join(output, desktop ? 'desktop-light.png' : 'phone-keyboard-light.png') });
    assert.ok(await page.$eval('.linger-instructions', node => node.getBoundingClientRect().height <= 450));
    if (!desktop) {
      const geometry = await page.$eval('.linger-instructions', shell=>{
        const vp = window.visualViewport;
        Object.defineProperties(vp, { height:{value:270, configurable:true}, offsetTop:{value:30, configurable:true} });
        vp.dispatchEvent(new Event('resize'));
        const rect = shell.getBoundingClientRect();
        const measured = { bottom:rect.bottom, height:rect.height, keyboard:innerHeight - 300 };
        delete vp.height; delete vp.offsetTop; vp.dispatchEvent(new Event('resize'));
        return measured;
      });
      assert.ok(geometry.keyboard>0 && Math.abs(geometry.bottom-300)<1 && geometry.height<=270, JSON.stringify(geometry));
    }
    await page.click('.instructions-heading button');
    await page.waitForFunction(() => document.querySelector('.linger-instructions').hidden);
    assert.equal(await page.$eval('.chat-more-entry',node=>document.activeElement===node),true,'Closing restores focus to the visible conversation menu launcher');
    if (!desktop) await page.waitForFunction(() => !history.state?.instructions);
    await page.click('.chat-more-entry');
    await screenshotMenu(page,desktop?'desktop-entry-menu-light.png':'phone-entry-menu-light.png');
    assert.equal(await page.$eval('.instructions-entry-arrow',node=>getComputedStyle(node).transitionDuration),'0s');
    await page.click('.instructions-menu-entry');
    await page.waitForSelector('.instructions-resource');
    fail = true; await page.click('.instructions-toolbar > button');
    await page.waitForFunction(() => document.querySelector('.instructions-status').textContent.includes('fixture directory failure'));
    fail = false; await page.click('.instructions-toolbar > button'); await page.waitForSelector('.instructions-resource');
    legacy=desktop?'unknown command instruction_request':'not_found';await page.click('.instructions-toolbar > button');
    await page.waitForFunction(()=>document.querySelector('.instructions-status').textContent.includes('当前后端尚未提供资源目录'));
    legacy=false;await page.click('.instructions-toolbar > button');await page.waitForSelector('.instructions-resource');
    hold = true; await page.click('.instructions-toolbar > button');
    const pendingScan = await page.evaluate(()=>window.calls.filter(call=>call.action==='list').at(-1).requestId);
    if (desktop) await page.evaluate(()=>{
      const invoke=window.__TAURI_INTERNALS__.invoke;
      window.__TAURI_INTERNALS__.invoke=(name,args)=>{
        if(args.request.action==='cancel'){window.calls.push(args.request);throw Error('fixture old backend cancellation unavailable');}
        return invoke(name,args);
      };
    });
    await page.evaluate(() => { window.fixtureContext = { sessionId: 'other-project' }; });
    await page.waitForFunction(() => document.querySelector('.linger-instructions').hidden);
    await page.waitForFunction(requestId=>window.calls.some(call=>call.action==='cancel'&&call.requestId===requestId),{},pendingScan);
    hold = false; for (const respond of held.splice(0)) respond();
    assert.equal(await page.$eval('.instructions-content', node => node.children.length), 0);
    await page.evaluate(() => { window.context.stopped = true; window.life.abort(); });
    assert.equal(await page.$('.linger-instructions'), null);
  }
  await page.goto(base + '/?desktop');
  await page.emulateMediaFeatures([]);
  await page.evaluate(() => { HTMLDialogElement.prototype.showModal = undefined; });
  await page.click('.chat-more-entry'); await page.click('.instructions-menu-entry');
  await page.waitForSelector('.instructions-resource');
  assert.equal(await page.$eval('.instructions-fallback-backdrop', node => node.hidden), false);
  assert.equal(await page.$eval('#chat',node=>node.inert),true);
  assertCentered(await dialogBounds(page));
  await page.keyboard.press('Escape');
  await page.waitForFunction(()=>document.querySelector('.linger-instructions').hidden);
  assert.equal(await page.$eval('.instructions-fallback-backdrop', node => node.hidden), true);
  assert.equal(await page.$eval('#chat',node=>node.inert),false);
  inventory.resources = [];
  delete inventory.coverage.byKind;
  inventory.capabilities = { skill: 'unavailable', rule: 'unavailable' };
  fail = true;
  await page.click('.chat-more-entry'); await page.click('.instructions-menu-entry');
  await page.waitForFunction(() => document.querySelector('.instructions-empty')?.textContent.includes('读取失败'));
  await page.click('[data-kind="rule"]');
  assert.match(await page.$eval('.instructions-empty', n=>n.textContent), /读取失败/);
  assert.ok(await page.$eval('.instructions-filters input', n=>n.disabled));
  fail = false; await page.click('.instructions-refresh');
  await page.waitForFunction(() => document.querySelector('.instructions-tabs [data-kind="skill"]').getAttribute('aria-label')?.includes('暂不可用'));
  assert.ok(await page.$eval('.instructions-empty', node => node.textContent.includes('暂不可用')));
  assert.ok(await page.$eval('.instructions-observe', node=>node.hidden));
  assert.deepEqual(errors, []);
  assert.deepEqual(imageRequests, []);
  assert.ok(requests.every(row => ['list', 'content','cancel','toggle','observe_host'].includes(row.action)));
  assert.ok(requests.filter(row=>row.action==='list').every(row=>row.requestId));
  assert.ok(requests.filter(row=>row.action==='content').every(row=>row.inventoryRevision));
  console.log('PASS: desktop/phone Markdown preview and cached original, centered desktop resizing, expired snapshot retry, skeleton, interruptible exit/reopen, retained refresh/details, filter reset, keyboard, fallback inert, reduced motion, themes/viewports, safe text, errors, stale responses and teardown');
})().catch(error => { console.error(error); process.exitCode = 1; }).finally(async () => {
  hold = false; holdAction = ''; for (const respond of held.splice(0)) respond();
  if (browser) await browser.close(); server.closeAllConnections(); await new Promise(resolve => server.close(resolve));
});
