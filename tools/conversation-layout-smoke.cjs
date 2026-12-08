// Real desktop components with isolated IPC; no native viewport or chat changes.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const fixture = fs.readFileSync(path.join(__dirname, 'desktop-input-smoke.cjs'), 'utf8');
const { server } = new Function('require', '__dirname', fixture.slice(0, fixture.indexOf('(async()=>{')) + '\nreturn {server};')(require, __dirname);
const out = path.resolve(__dirname, '../.linger-recon/conversation-layout');
fs.mkdirSync(out, { recursive: true });
(async () => {
  let browser;
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  try {
    browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless: true,
      args: ['--no-first-run', '--disable-gpu'] });
    const page = await browser.newPage(), errors = [];
    page.setDefaultTimeout(10000);
    page.on('pageerror', e => errors.push(e.message));
    await page.setViewport({ width: 1280, height: 820 });
    await page.setRequestInterception(true);
    page.on('request', request => {
      if (!request.url().includes('/assets/AppShell-BD2qs8dX.js')) return request.continue();
      const sourceRoot = process.env.LINGER_FRONTEND_ROOT || path.join(__dirname, '../frontend');
      const body = fs.readFileSync(path.join(sourceRoot, 'assets/AppShell-BD2qs8dX.js'), 'utf8') + `
window.__mountPreview=(count,loaded=true,full=false)=>{
  window.__previewApp?.unmount();
  let host=document.querySelector('#layout-preview');
  if(!host){host=document.createElement('div');host.id='layout-preview';host.className='linger-ui-mirror--live';document.querySelector('.linger-ui-msgs').append(host);}
  const body={kind:'diff',lang:'rust',lines:Array.from({length:count},(_,i)=>({n:i+1,t:i===1?'+':' ',s:'let value_'+i+' = '+i+';'}))};
  if(loaded)lingerMirrorBodyCache.set('layout-fixture',body);else lingerMirrorBodyCache.delete('layout-fixture');
  const step={bubbleId:'layout-fixture',facet:{op:'edit',path:'src/short.rs',fullPath:'C:/fixture/src/short.rs'}};
  window.__previewApp=lingerMirrorCreatePreviewApp({render:()=>full?lingerMirrorDiffView(body,null,false,true):lingerMirrorFileRender(step,false,'layout-fixture','').below[0]});
  window.__previewApp.mount(host);
};`;
      request.respond({ status: 200, contentType: 'text/javascript', body });
    });
    await page.goto('http://127.0.0.1:' + server.address().port, { waitUntil: 'domcontentloaded', timeout:30000 });
    await page.waitForSelector('.linger-ui-composer__editable');
    const more = '.linger-composer-more', summary = more + ' > summary';
    assert.equal(await page.$eval(more, el => el.open), false);
    assert.equal(await page.$eval(more + ' button[aria-label="导出会话"]', el => el.disabled), false);
    await page.focus(summary); await page.keyboard.press('Enter');
    await page.waitForFunction(() => document.querySelector('.linger-composer-more').open && document.querySelector('.linger-composer-more > summary').getAttribute('aria-expanded') === 'true');
    assert.equal(await page.$eval(summary, el => el.getAttribute('aria-expanded')), 'true');
    assert.equal(await page.$$eval(more + ' button', rows => rows.length), 5);
    await page.keyboard.press('Tab');
    assert.equal(await page.evaluate(() => document.activeElement.getAttribute('aria-label')), '导出会话');
    await page.keyboard.press('Escape');
    assert.equal(await page.$eval(more, el => el.open), false);
    assert.equal(await page.evaluate(() => document.activeElement.matches('.linger-composer-more > summary')), true);
    await page.click(summary); await page.click('.linger-ui-composer__editable');
    assert.equal(await page.$eval(more, el => el.open), false, 'Outside click dismisses');
    await page.click(summary); await page.click(more + ' button[aria-label="执行过程镜像"]');
    assert.equal(await page.$eval(more, el => el.open), false, 'Action dismisses without losing handler');
    await page.click(summary); await page.click(more + ' button[aria-label="执行过程镜像"]');
    await page.type('.linger-ui-composer__editable', 'Layout typing regression');
    assert.match(await page.$eval('.linger-ui-composer__editable', el => el.textContent), /Layout typing/);
    await page.waitForFunction(() => document.querySelector('.linger-composer-state')?.textContent === '就绪');
    await page.evaluate(() => { __responses.get_state.waitSnapshot.sessionRuntimeStatuses['input-a'] = {status:'replying'}; __emitState(); });
    await page.waitForFunction(() => document.querySelector('.linger-composer-state')?.textContent === '正在执行');
    await page.evaluate(() => { __responses.get_state.waitSnapshot.sessionRuntimeStatuses['input-a'] = {status:'waitingUser'}; __emitState(); });
    await page.evaluate(() => {
      const snap = __responses.get_state.waitSnapshot;
      snap.front = {requestId:'layout-wait',sessionId:'input-a',message:'Layout waiting fixture',
        enqueuedAt:Date.now(),deadlineMs:600000,progressTotalMs:600000,expiresAt:Date.now()+600000,renewCount:0};
      snap.sessionFronts = {'input-a':snap.front}; snap.activeSessionId='input-a'; snap.queueLength=1;
      __emitState();
    });
    await page.waitForSelector('.linger-composer-runtime .linger-ui-composer__status');
    assert.ok(!await page.$eval('.linger-composer-runtime',el=>el.textContent.includes('NaN')));
    assert.equal(await page.$$eval('.linger-ui-composer > .linger-ui-composer__status', els=>els.length), 0, 'Waiting details share the toolbar status group');
    await page.setViewport({width:800,height:820});
    const waiting = await page.$eval('.linger-composer-runtime', el=>({width:el.getBoundingClientRect().width,scroll:el.scrollWidth,toolbar:el.parentElement.clientWidth}));
    assert.ok(waiting.width <= waiting.toolbar && waiting.scroll <= waiting.toolbar, JSON.stringify(waiting));
    await page.screenshot({path:path.join(out,'waiting-800.png')});
    await page.setViewport({width:1280,height:820});
    await page.evaluate(() => {
      const snap = __responses.get_state.waitSnapshot;
      snap.front=null; snap.sessionFronts={}; snap.queueLength=0; __emitState();
    });
    await page.waitForFunction(() => !document.querySelector('.linger-ui-composer__status'));
    await page.click('.linger-ui-sidebar__item[data-session-id="input-b"]');
    await page.waitForFunction(() => document.querySelector('.linger-composer-more button[aria-label="导出会话"]').disabled);
    await page.click('.linger-ui-sidebar__item[data-session-id="input-a"]');
    await page.waitForFunction(() => !document.querySelector('.linger-composer-more button[aria-label="导出会话"]').disabled);

    const preview = async (count, loaded = true, full = false) => {
      await page.evaluate((...args) => __mountPreview(...args), count, loaded, full);
      return page.$eval('#layout-preview', el => {
        const clip = el.querySelector('.linger-ui-mirror__file-reveal-clip'), code = el.querySelector('.linger-ui-mirror__diffview');
        return { height: clip?.getBoundingClientRect().height, min: clip && getComputedStyle(clip).minHeight,
          lines: el.querySelectorAll('.linger-ui-mirror__diffline').length, mask: code && getComputedStyle(code).maskImage };
      });
    };
    const short = await preview(3), long = await preview(40), loading = await preview(0, false), full = await preview(40, true, true);
    assert.equal(short.min, '0px'); assert.ok(short.height < 90, JSON.stringify(short));
    assert.equal(short.mask, 'none', 'Short previews keep the last line visible');
    assert.equal(long.lines, 6); assert.ok(long.height <= 120); assert.ok(long.height > short.height);
    assert.equal(loading.min, '120px', 'Loading retains stable reserved space');
    assert.equal(full.lines, 40, 'Full diff retains every line');
    await preview(3);
    await page.mouse.move(0, 0);
    await page.evaluate(() => document.querySelector('.linger-ui-mirror-hover__x')?.click());
    const layouts = [];
    for (const width of [1280, 800]) {
      await page.setViewport({ width, height: 820 });
      const layout = await page.evaluate(() => {
        const main = document.querySelector('.linger-ui-main'), header = main.querySelector('.linger-ui-main__header'),
          input = main.querySelector('.linger-ui-composer__input-wrap'), msgs = main.querySelector('.linger-ui-msgs');
        const a = header.getBoundingClientRect(), b = input.getBoundingClientRect(), c = msgs.getBoundingClientRect();
        const mainBox = main.getBoundingClientRect(), body = main.querySelector('.linger-ui-main__body-wrapper').getBoundingClientRect();
        return { width: innerWidth, leftDelta: Math.abs(a.left + parseFloat(getComputedStyle(header).paddingLeft)-b.left), rightDelta: Math.abs(a.right-mainBox.right),
          headerTop: Math.abs(a.top-mainBox.top), bodyGap: Math.abs(body.top-a.bottom), headerRadius:getComputedStyle(header).borderRadius,
          messageDelta: Math.abs(c.left + parseFloat(getComputedStyle(msgs).paddingLeft)-b.left),
          geometry: [main, header, input, msgs, main.querySelector('.linger-ui-main__body')].map(el=>({cls:el.className,x:el.getBoundingClientRect().x,width:el.getBoundingClientRect().width,padding:getComputedStyle(el).padding,overflow:getComputedStyle(el).overflow})),
          overflow: document.documentElement.scrollWidth > innerWidth };
      });
      assert.ok(layout.leftDelta < 1 && layout.rightDelta < 1 && layout.messageDelta < 1, JSON.stringify(layout));
      assert.ok(layout.headerTop < 1 && layout.bodyGap < 1 && layout.headerRadius === '0px', JSON.stringify(layout));
      assert.equal(layout.overflow, false); layouts.push(layout);
      await page.screenshot({ path: path.join(out, 'layout-' + width + '.png') });
    }
    await page.click(summary);
    await page.screenshot({ path: path.join(out, 'more-tools.png') });
    assert.equal(await page.$eval(summary, el=>el.textContent), '更多');
    await page.keyboard.press('Escape');
    await page.click('.linger-ui-file-tree .tree-header__btn');
    await page.waitForSelector('.linger-ui-file-tree.collapsed');
    await page.waitForFunction(() => document.querySelector('.linger-ui-main__header').getBoundingClientRect().right >= document.querySelector('.linger-ui-file-tree.collapsed > .tree-header').getBoundingClientRect().right);
    const collapsed = await page.evaluate(() => {
      const main=document.querySelector('.linger-ui-main').getBoundingClientRect(), header=document.querySelector('.linger-ui-main__header').getBoundingClientRect(),
        toggle=document.querySelector('.linger-ui-file-tree.collapsed > .tree-header').getBoundingClientRect();
      return {main:main.toJSON(),header:header.toJSON(),toggle:toggle.toJSON()};
    });
    assert.equal(collapsed.header.left,collapsed.main.left);
    assert.equal(collapsed.header.right,collapsed.main.right);
    assert.ok(collapsed.toggle.top>=collapsed.header.top && collapsed.toggle.bottom<=collapsed.header.bottom, JSON.stringify(collapsed));
    assert.ok(collapsed.toggle.left>=collapsed.header.left && collapsed.toggle.right<=collapsed.header.right, JSON.stringify(collapsed));
    await page.mouse.move(0,0);
    await page.screenshot({path:path.join(out,'explorer-collapsed.png')});
    await page.click('.linger-ui-file-tree .tree-header__btn');
    await page.waitForSelector('.linger-ui-file-tree:not(.collapsed)');
    await page.$eval('.linger-ui-file-tree',el=>Promise.all(el.getAnimations().map(a=>a.finished.catch(()=>{}))));
    await page.click('.linger-ui-sidebar__toggle[title="收起/展开侧栏"]');
    await page.waitForFunction(() => document.querySelector('.linger-ui-sidebar').getBoundingClientRect().width < 100);
    const rail = await page.evaluate(() => {
      const sidebar=document.querySelector('.linger-ui-sidebar').getBoundingClientRect(),main=document.querySelector('.linger-ui-main').getBoundingClientRect();
      return {gap:main.left-sidebar.right,top:sidebar.top-main.top,bottom:sidebar.bottom-main.bottom};
    });
    assert.ok(Object.values(rail).every(v=>Math.abs(v)<1),JSON.stringify(rail));
    await page.mouse.move(0,0);
    await page.screenshot({path:path.join(out,'sidebar-collapsed.png')});
    assert.deepEqual(errors, []);
    fs.writeFileSync(path.join(out, 'report.json'), JSON.stringify({ short, long, loading, full, layouts }, null, 2));
    console.log(JSON.stringify({ passed: true, short, long, loading, full, layouts }));
  } finally { if (browser) await browser.close(); await new Promise(resolve => server.close(resolve)); }
})().catch(e => { console.error(e); process.exitCode = 1; });
