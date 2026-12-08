// Real Vue UI with isolated IPC. No desktop window or real chat is touched.
'use strict';
const { clickControl } = require('./automation-disclosure.cjs');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const fixture = fs.readFileSync(path.join(__dirname, 'chatgpt-scroll-smoke.cjs'), 'utf8');
const { server } = new Function('require', '__dirname', fixture.slice(0, fixture.indexOf('(async () =>')) + '\nreturn {server};')(require, __dirname);
const output = path.resolve(process.argv[2] || path.join(__dirname, '../.tmp/desktop-chrome'));
fs.mkdirSync(output, { recursive: true });

(async () => {
  let browser;
  const errors = [], results = [];
  try {
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
      headless: true, args: ['--no-first-run', '--disable-gpu'] });
    const page = await browser.newPage();
    page.setDefaultTimeout(8000);
    page.on('pageerror', error => errors.push(error.message));
    await page.setViewport({ width: 1440, height: 960 });
    await page.goto('http://127.0.0.1:' + server.address().port, { waitUntil: 'networkidle2' });
    await page.waitForSelector('.linger-ui-main__header > .la-toggle');
    await page.evaluate(() => {
      const s = window.__responses.get_state.sessions[0];
      s.title = '手机项目分组间距';
      s.messages = [
        { id: 'chrome-user', role: 'user', ts: Date.now() - 60000, body: '手机端项目分组之间间隔有点大' },
        { id: 'chrome-answer', role: 'assistant', ts: Date.now(), body: '已收紧手机端项目分组间距。\n\n组头更紧凑，展开和折叠时都能清楚区分项目，常用操作保持顺手。' },
      ];
      window.__responses.linger_workspace_branches = { 'c:/projects/scroll': 'codex/ui-motion-polish-20261030' };
      window.__responses.get_state.waitSnapshot.sessionRuntimeStatuses[s.id] = { status: 'waitingUser' };
      window.__emitState();
      window.dispatchEvent(new Event('focus'));
    });
    await page.waitForSelector('.linger-ui-main__tool-btn--stop');
    await page.waitForSelector('.linger-ui-main__session-branch');
    async function checkExistingTasks() {
      await page.evaluate(async()=>{window.__responses.dev_team_request={goals:[]};window.__responses.dev_team_conversation_context={sessionId:'chatgpt-scroll',workspace:'C:/projects/scroll'};window.__responses.session_autonomy_request={available:true,goals:[]};window.__responses.linger_busy_auto_snapshot={activeSessionId:'chatgpt-scroll',busyAuto:{sessions:{},sent:{},pending:[]},busyAutoPending:[],marks:[]};await lingerBusyAuto.refresh();await lingerDesktopAutomation.refresh();});
      await page.click('.chat-auto-entry');await page.waitForSelector('#chat-automation:modal');
      assert.deepEqual(await page.$$eval('.chat-automation-tab',ns=>ns.map(n=>n.textContent)),['按目标执行','自动回复']);
      await clickControl(page, '.chat-automation-history');await page.waitForSelector('#linger-autonomous:not([hidden])');
      assert.equal(await page.$eval('#linger-autonomous .la-form',el=>el.hidden),true);
      assert.match(await page.$eval('#linger-autonomous .la-progress',el=>el.textContent),/没有已有/);
      await page.keyboard.press('Escape');await page.waitForSelector('#linger-autonomous[hidden]');
      await page.click('.chat-auto-entry');await page.waitForSelector('#chat-automation:modal');await page.waitForSelector('#linger-session-autonomy:not([hidden])');await clickControl(page, '.chat-automation-history');await page.waitForSelector('#linger-autonomous:not([hidden])');
      assert.equal(await page.$eval('#linger-autonomous .la-form',el=>el.hidden),true);
      await clickControl(page, '.chat-automation-history');await page.waitForSelector('#linger-session-autonomy:not([hidden])');await page.keyboard.press('Escape');
    }
    if(process.argv.includes('--existing-tasks-only')){await checkExistingTasks();assert.deepEqual(errors,[]);console.log(JSON.stringify({ok:true,existingTasksOnly:true,newTaskForm:false,modelCalls:0}));return;}
    const themes = await page.evaluate(async () => (await import('/assets/colorTheme-CIeXqpaX.js')).t.map(t => t.id));
    const collapsed = () => page.$eval('.linger-ui-file-tree', el => el.classList.contains('collapsed'));
    const settle = () => page.waitForFunction(() => document.querySelector('.linger-ui-file-tree').getAnimations().every(a => a.playState !== 'running'));
    const toggleTree = async desired => {
      if (await collapsed() !== desired) await page.click('.tree-header__actions > .tree-header__btn:first-child');
      await page.waitForFunction(desired => document.querySelector('.linger-ui-file-tree').classList.contains('collapsed') === desired, {}, desired);
      await settle();
    };
    const layout = () => page.evaluate(() => {
      const rect = el => el.getBoundingClientRect().toJSON();
      const h = document.querySelector('.linger-ui-main__header');
      const t = document.querySelector('.linger-ui-file-tree');
      const buttons = [...h.querySelectorAll('button'), ...t.querySelectorAll('.tree-header__btn')]
        .filter(el => el.getBoundingClientRect().width > 0 && el.getBoundingClientRect().height > 0)
        .map(el => { const r = rect(el), hit = document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2);
          return { ...r, text: el.textContent.trim(), reachable: hit === el || el.contains(hit) }; });
      return { header: rect(h), title: rect(h.querySelector('.linger-ui-main__session-title')),
        id: rect(h.querySelector('.linger-ui-main__session-id')), branch: rect(h.querySelector('.linger-ui-main__session-branch')),
        tree: rect(t), treeBorder: getComputedStyle(t).borderLeftWidth, buttons,
        inside: document.documentElement.scrollWidth <= innerWidth && document.querySelector('.linger-ui-msgs').scrollWidth <= document.querySelector('.linger-ui-msgs').clientWidth + 1 };
    });
    for (const theme of themes) for (const width of [980, 1440, 1920]) {
      await page.setViewport({ width, height: 960 });
      await page.evaluate(theme => {
        window.__responses.get_state.settings.colorTheme = theme;
        window.__responses.get_local_settings.colorTheme = theme;
        window.__emitState();
      }, theme);
      await page.waitForFunction(theme => document.documentElement.dataset.lingerTheme === theme, {}, theme);
      for (const closed of [false, true]) {
        await toggleTree(closed);
        const r = await layout();
        assert.ok(r.inside, 'Conversation stays inside the viewport');
        assert.ok(r.title.width >= 80 && r.title.right <= r.header.right, 'Title remains readable');
        assert.ok(r.branch.top > r.title.top, 'Branch sits below the title');
        assert.equal(r.treeBorder, '0px', 'Explorer has no full-height border');
        assert.ok(r.buttons.every(b => b.width >= 39 && b.height >= 39 && b.reachable && b.left >= 0 && b.right <= width),
          JSON.stringify({ theme, width, closed, buttons: r.buttons }));
        if (closed) {
          assert.ok(r.tree.width < 1, 'Collapsed explorer gives its rail back to the conversation');
          const open = r.buttons.at(-1);
          assert.ok(open.left >= r.header.right, 'Explorer control has its own space beside the header');
        }
        if (width === 1440 && ['indigoCyan', 'daylight'].includes(theme)) {
          await page.screenshot({ path: path.join(output, theme + (closed ? '-closed' : '-open') + '.png') });
        }
        results.push({ theme, width, closed, titleWidth: r.title.width });
      }
    }
    // Long metadata and enlarged user typography must not displace actions.
    await page.setViewport({ width: 980, height: 800 });
    await page.evaluate(() => {
      const settings = window.__responses.get_state.settings;
      settings.fontSize = 'xlarge';
      window.__responses.get_local_settings.fontSize = 'xlarge';
      window.__responses.get_state.sessions[0].title = '重新设计顶部会话信息与右侧资源管理器，验证很长的标题仍然能清楚显示';
      window.__emitState();
    });
    for (const desired of [false, true]) {
      await toggleTree(desired);
      const r = await layout();
      assert.ok(r.title.width > 80 && r.buttons.every(b => b.reachable && b.right <= 980), 'Long title and large text preserve actions');
    }
    await checkExistingTasks();
    // Rapid reversals settle in the latest requested state.
    for (let i = 0; i < 4; i++) await page.click('.tree-header__actions > .tree-header__btn:first-child');
    await settle();
    assert.equal(await collapsed(), true);
    // Keyboard focus remains visible on the independent explorer control.
    await page.keyboard.press('Tab');
    await page.focus('.tree-header__actions > .tree-header__btn:first-child');
    assert.equal(await page.$eval('.tree-header__actions > .tree-header__btn:first-child', el => getComputedStyle(el).outlineStyle), 'solid');
    await page.keyboard.press('Enter');
    await settle();
    assert.equal(await collapsed(), false);
    const oldWidth = await page.$eval('.linger-ui-file-tree', el => el.getBoundingClientRect().width);
    const handle = await page.$eval('.tree-resizer-handle', el => {
      const r = el.getBoundingClientRect(); return { x: r.x + r.width / 2, y: r.y + r.height / 2 };
    });
    await page.mouse.move(handle.x, handle.y);
    await page.mouse.down();
    await page.mouse.move(handle.x - 50, handle.y, { steps: 8 });
    await page.mouse.up();
    await settle();
    assert.ok(await page.$eval('.linger-ui-file-tree', el => el.getBoundingClientRect().width) > oldWidth + 30, 'Explorer still resizes by dragging');
    await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
    for (const selector of ['.linger-ui-file-tree', '.la-toggle', '.tree-header__btn']) {
      assert.equal(await page.$eval(selector, el => getComputedStyle(el).transitionDuration), '0s');
    }
    assert.equal(await page.evaluate(() => window.__calls.some(([cmd, args]) => /submit_reply|send_reply/.test(cmd) || /submitAutonomousGoal/.test(args?.action || ''))), false);
    assert.deepEqual(errors, []);
    fs.writeFileSync(path.join(output, 'results.json'), JSON.stringify({ results, errors }, null, 2));
    console.log('PASS: ' + results.length + ' theme/width/explorer states; long title, enlarged type, reachable controls, keyboard, rapid reversal, retained drafts, reduced motion; no messages sent.');
  } catch (error) {
    if (browser) await (await browser.pages()).at(-1)?.screenshot({ path: path.join(output, 'failure.png') }).catch(() => {});
    throw error;
  } finally {
    if (browser) await browser.close();
    server.closeAllConnections();
    await new Promise(resolve => server.close(resolve));
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
