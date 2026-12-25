// Use the shipped transfer controller and stylesheet, with isolated desktop/mobile backend hooks.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const browserRuntime = require('./decision-test-runtime.cjs');
const fixture = fs.readFileSync(path.join(__dirname, 'session-handoff-smoke.cjs'), 'utf8');
const { samplePreview } = vm.runInNewContext(fixture.slice(fixture.indexOf('function samplePreview'), fixture.indexOf('(async () =>')) + '\n;({ samplePreview })');
const assets = path.resolve(__dirname, '../frontend/assets');

async function pageFor(browser, desktop, size) {
  const page = await browser.newPage();
  await page.setViewport(size);
  await page.setContent('<!doctype html><meta name="viewport" content="width=device-width, initial-scale=1"><button id="open-a">转移 A</button><button id="open-b">转移 B</button><main class="linger-ui-main__body"></main>');
  await page.addStyleTag({ path: path.join(assets, 'linger-session-handoff.css') });
  await page.addStyleTag({content:':root { --bg:#edf4f0; --surface:#e5eee8; --text:#213a33; --muted:#455f56; --accent:#205c4f; --accent-ink:#205c4f; font-family:system-ui,sans-serif; }'});
  await page.evaluate(({ desktop, sample }) => {
    const events = { preview: [], folder: [], start: [] };
    let heldPreview = null;
    let holdPreview = false;
    let resolveFolder = null;
    let exportDir = sample.exportDir;
    let signedOutGrok = false;
    function request(req) {
      if (req.op === 'status') return { handoffs: [] };
      if (req.op === 'compose_models') return {
        models: [
          { id:'long-model', displayName:'模型-'+'VeryLongOrCustomModelName'.repeat(7),
            reasoningEfforts:[{effort:'high', label:'高 · '+ '适用于复杂任务'.repeat(17)}] },
          { id:'short-model', displayName:'短模型', reasoningEfforts:[{effort:'low',label:'低'}] },
        ],
        modes: [{ id:'agent', name:'Agent' }],
        efforts: [{ id:'medium', label:'中等' }],
      };

      if (req.op === 'preview') {
        events.preview.push(req.sourceId);
        const available = sample.groups[0].sessions[0];
        const result = { ...sample, sourceId: req.sourceId, sourceTitle: 'fixture ' + req.sourceId,
          selectedTargetId: req.targetId || available.id, exportDir,
          workspaceChoices:[...sample.workspaceChoices,
            ...Array.from({length:8},(_,i)=>({path:'/fixture/active/team/repository-'+i,name:'项目 '+i})),
          ] };
        if (signedOutGrok) result.newClients = sample.newClients.map(c => c.id === 'grok'
          ? {...c, available:false, accountBlocked:true, unavailableReason:'请先在电脑上登录 Grok CLI'}
          : c);
        if (req.targetMode === 'create_new') Object.assign(result, {
          targetMode:'create_new',
          selectedCreateSpec:req.targetCreate || {engine:'chatgpt',workspace:'/proj/b'},
          selectedCreateAvailable:!(signedOutGrok && req.targetCreate?.engine === 'grok'),
        });

        if (holdPreview && req.sourceId === 'fixture-a') {
          holdPreview = false;
          return new Promise(resolve => { heldPreview = () => resolve(result); });
        }
        return result;
      }
      if (req.op === 'start') {
        events.start.push(req);
        if (signedOutGrok && req.targetCreate?.engine === 'grok') throw new Error('Grok CLI 未登录');
        return { handoff: { id: 'fixture-handoff', sourceId: req.sourceId, targetId: req.targetId,
          targetTitle: 'target', targetEngine: 'chatgpt', phase: 'completed', sourceClosed: true } };
      }
      return {};
    }
    if (desktop) window.__TAURI_INTERNALS__ = { invoke(cmd, args) {
      if (cmd === 'pick_folder') {
        events.folder.push(args);
        return new Promise(resolve => { resolveFolder = resolve; });
      }
      return Promise.resolve(request(args.request));
    }};
    window.fixture = { events, request,
      holdPreview: () => { holdPreview = true; },
      resolvePreview: () => heldPreview?.(),
      resolveFolder: () => resolveFolder?.('/fixture/archive'),
      withoutDir: () => { exportDir = ''; }, signedOutGrok: () => { signedOutGrok = true; } };
  }, { desktop, sample: samplePreview() });
  await page.addScriptTag({ path: path.join(assets, 'linger-session-handoff.js') });
  await page.evaluate(desktop => {
    if (desktop) window.lingerSessionHandoff.bindDesktop({ toast() {}, openTarget() {} });
    else window.lingerSessionHandoff.bindPhone({ request: window.fixture.request, toast() {}, openTarget() {} });
    document.getElementById('open-a').onclick = () => window.lingerSessionHandoff.open('fixture-a');
    document.getElementById('open-b').onclick = () => window.lingerSessionHandoff.open('fixture-b');
  }, desktop);
  return page;
}

async function checkAdvanced(browser, desktop, size) {
  const page = await pageFor(browser, desktop, size);
  try {
    await page.click('#open-a');
    await page.waitForSelector('[data-target-mode="create_new"]');
    await page.click('[data-target-mode="create_new"]');
    await page.waitForSelector('.lsh-advanced-toggle');
    const workspace = '[data-role="target-workspace"]';
    const model = '[data-role="target-model"]', effort = '[data-role="target-effort"]';
    const tray = '.lsh-picker-tray', list = '.lsh-picker-list';
    const option = value => list+' [data-option-value="'+value+'"]';
    await page.click(workspace);
    await page.waitForSelector(tray);
    assert.equal(await page.$eval('.lsh-body', n=>n.inert), true, 'the underlying dialog cannot receive clicks or focus');
    assert.equal(await page.$eval(workspace,n=>n.getAttribute('aria-expanded')), 'true');
    assert.equal(await page.$eval(workspace,n=>document.getElementById(n.getAttribute('aria-controls'))?.getAttribute('role')), 'dialog');
    await page.keyboard.press('Escape');
    await page.waitForSelector(tray,{hidden:true});
    assert.equal(await page.$eval(workspace,n=>n===document.activeElement), true, 'Escape returns to the directory button without closing transfer');
    await page.keyboard.press('ArrowDown');
    const filter = '.lsh-picker-search';
    await page.waitForSelector(filter);
    await page.focus(filter);
    await page.type(filter,'repository-6');
    await page.waitForSelector(option('/fixture/active/team/repository-6'));
    assert.equal(await page.$$eval(list+' [role=option]',n=>n.length),1,'search matches the path as well as the project name');
    assert.match(await page.$eval(list,n=>n.textContent),/项目 6.*fixture/);
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('Enter');
    await page.waitForFunction(()=>document.querySelector('[data-role=target-workspace] .lsh-picker-value')?.textContent==='项目 6');
    assert.equal(await page.$eval(workspace,n=>n===document.activeElement),true,'workspace preview keeps focus on its current button');
    await page.click('[data-variant-id="silent"]');
    await page.waitForFunction(()=>document.querySelector('[data-variant-id=silent]')?.getAttribute('aria-pressed')==='true');
    await page.click('.lsh-advanced-toggle');
    await page.waitForSelector(model);
    assert.equal(await page.$$eval('.lsh-create-card select',nodes=>nodes.length),0,'never opens a system select');
    await page.focus(model);
    await page.keyboard.press('Enter');
    await page.waitForSelector(option('long-model'));
    assert.equal(await page.$eval(list,n=>n.getAttribute('role')),'listbox');
    const bounds = await page.$eval('.lsh-picker-panel',n=>({
      panel:n.getBoundingClientRect().toJSON(), dialog:n.closest('.lsh-dialog').getBoundingClientRect().toJSON()
    }));
    assert.ok(bounds.panel.left>=bounds.dialog.left && bounds.panel.right<=bounds.dialog.right+1);
    assert.ok(bounds.panel.top>=bounds.dialog.top && bounds.panel.bottom<=bounds.dialog.bottom+1);
    await page.keyboard.down('Shift'); await page.keyboard.press('Tab'); await page.keyboard.up('Shift');
    assert.equal(await page.$eval('.lsh-picker-close',n=>n===document.activeElement),true,'Tab stays inside the chooser');
    await page.keyboard.press('Tab');
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('Enter');
    await page.waitForSelector(tray,{hidden:true});
    assert.equal(await page.$eval(model, n=>n===document.activeElement), true, 'changing model preserves focus');
    assert.match(await page.$eval(model+' .lsh-picker-value',n=>n.textContent),/VeryLongOrCustom/);
    await page.click('[data-role="target-mode"]');
    await page.click(option('agent'));
    await page.click(effort);
    await page.click(option('high'));
    const g = await page.evaluate(() => {
      const body = document.querySelector('.lsh-body');
      const rect = e => {const r=e.getBoundingClientRect();return {left:r.left,right:r.right,top:r.top,bottom:r.bottom,width:r.width,height:r.height};};
      return {model:rect(document.querySelector('[data-role=target-model]')), effort:rect(document.querySelector('[data-role=target-effort]')),
        footer:rect(document.querySelector('.lsh-footer')), overflow:body.scrollWidth-body.clientWidth,
        fields:[...document.querySelectorAll('.lsh-advanced-grid .lsh-picker-caption')].map(n=>n.textContent)};
    });
    assert.ok(g.model.height <= 61 && g.effort.height <= 61, 'advanced choices remain compact: '+JSON.stringify(g));
    assert.equal(g.model.height,g.effort.height);
    assert.ok(g.model.right<=size.width && g.effort.right<=size.width && g.overflow<=1);
    assert.ok(g.footer.bottom<=size.height+1);
    if (!desktop) assert.ok(g.model.height>=44 && g.effort.height>=44);
    if (size.width<=480) assert.ok(g.effort.top>=g.model.bottom && g.effort.width===g.model.width);
    assert.deepEqual(g.fields,['模型','模式','思考强度']);
    if (process.env.LINGER_SCREENSHOT_DIR) {
      await page.evaluate(()=>document.querySelector('.lsh-create-card').scrollIntoView({block:'center'}));
      await page.screenshot({path:path.join(process.env.LINGER_SCREENSHOT_DIR,'配置-'+size.width+'x'+size.height+'.png')});
    }
    if (!desktop) {
      await page.addStyleTag({content:':root {color-scheme:dark; --bg:#0b1614; --surface:#142321; --text:#e8f3ee; --muted:#a7bdb4; --accent:#75c1ad; --accent-ink:#a1dfcc}'});
      await page.click(model);
      const palette = await page.$eval('.lsh-picker-panel', n => {
        const s=getComputedStyle(n); return [s.color,s.backgroundColor];
      });
      assert.deepEqual(palette, ['rgb(232, 243, 238)', 'rgb(11, 22, 20)']);
      if (process.env.LINGER_SCREENSHOT_DIR) {
        await page.screenshot({path:path.join(process.env.LINGER_SCREENSHOT_DIR,'选择-'+size.width+'x'+size.height+'.png')});
      }
      await page.keyboard.press('Escape');
    }
    await page.evaluate(()=>document.querySelector('.lsh-footer .lsh-btn--primary').click());
    const request = await page.evaluate(()=>window.fixture.events.start.at(-1));
    assert.equal(request?.targetCreate?.model,'long-model');
    assert.equal(request?.targetCreate?.effort,'high');
    assert.equal(request?.targetCreate?.mode,'agent');
    assert.equal(request?.targetCreate?.transport,'silent');
    assert.equal(request?.targetCreate?.workspace,'/fixture/active/team/repository-6');
  } finally { await page.close(); }
}

async function checkPendingSelections(browser) {
  const page = await pageFor(browser, true, {width:1120,height:800});
  try {
    const click = async selector => {
      await page.waitForSelector(selector);
      await page.$eval(selector, el => el.click());
    };
    const choose = async (role, value) => {
      await click('[data-role="target-'+role+'"]');
      await click('[data-option-value="'+value+'"]');
    };
    const begin = async () => {
      await click('#open-a');
      await click('[data-target-mode="create_new"]');
      await page.waitForSelector('.lsh-advanced-toggle');
    };
    const submit = async () => {
      await click('.lsh-footer .lsh-btn--primary:not([disabled])');
      return page.evaluate(()=>window.fixture.events.start.at(-1).targetCreate);
    };
    await begin();
    await click('.lsh-advanced-toggle');
    await page.waitForSelector('[data-role="target-model"]');
    await page.evaluate(()=>window.fixture.holdPreview());
    await click('[data-role="handoff-compose-mode-context_file"]');
    await choose('model','short-model');
    await page.evaluate(()=>window.fixture.resolvePreview());
    assert.equal((await submit()).model,'short-model','late preview preserves newer advanced edits');

    await begin();
    await click('.lsh-advanced-toggle');
    await choose('model','short-model');
    await choose('effort','low');
    await choose('workspace','/proj/a');
    const spec = await submit();
    assert.equal(spec.workspace,'/proj/a');
    assert.equal(spec.model,undefined);
    assert.equal(spec.effort,undefined);

    await begin();
    await click('[data-new-client="grok"]');
    await click('.lsh-advanced-toggle');
    await page.waitForSelector('[data-role="target-model"]');
    assert.equal(await page.$('[data-role="target-effort"]'),null);
    await choose('model','long-model');
    await choose('effort','high');
    assert.equal((await submit()).effort,'high');
  } finally { await page.close(); }
}

(async () => {
  const browser = await browserRuntime.puppeteer().launch({ executablePath: browserRuntime.browserPath(), headless: true, windowsHide: true });
  try {
    await checkPendingSelections(browser);
    for (const [desktop,size] of [[true,{width:1000,height:700}],[false,{width:320,height:568,isMobile:true,hasTouch:true}],[false,{width:390,height:844,isMobile:true,hasTouch:true}],[false,{width:568,height:320,isMobile:true,hasTouch:true}]]) {
      await checkAdvanced(browser,desktop,size);
    }
    const page = await pageFor(browser, true, { width: 1000, height: 700 });
    const overlay = '#linger-session-handoff-overlay:not([hidden])';
    await page.click('#open-a');
    await page.waitForFunction(() => document.querySelector('.lsh-header__sub')?.textContent.includes('fixture-a'));
    assert.equal(await page.evaluate(() => document.activeElement.getAttribute('role')), 'dialog');
    await page.keyboard.down('Shift');
    await page.keyboard.press('Tab');
    await page.keyboard.up('Shift');
    assert.equal(await page.evaluate(() => document.activeElement.textContent), '开始转移');
    await page.keyboard.press('Tab');
    assert.equal(await page.evaluate(() => document.activeElement.getAttribute('aria-label')), '关闭');

    const alternative = '[data-target-id="grok-1"]';
    assert.equal(await page.$$eval('[role=radiogroup] [tabindex="0"]', nodes => nodes.length), 1);
    await page.focus('[role=radiogroup] [tabindex="0"]');
    await page.keyboard.press('ArrowRight');
    await page.waitForFunction(sel => document.querySelector(sel)?.getAttribute('aria-checked') === 'true', {}, alternative);
    assert.equal(await page.evaluate(() => document.activeElement.dataset.targetId), 'grok-1');
    await page.focus(alternative);
    await page.keyboard.press('Enter');
    await page.waitForFunction(sel => document.querySelector(sel)?.getAttribute('aria-checked') === 'true', {}, alternative);
    assert.equal(await page.evaluate(() => document.activeElement.dataset.targetId), 'grok-1');
    assert.equal(await page.$eval(alternative, el => el.tabIndex), 0);
    await page.keyboard.press('Escape');
    assert.equal(await page.$(overlay), null);
    assert.equal(await page.evaluate(() => document.activeElement.id), 'open-a');

    await page.evaluate(() => window.fixture.holdPreview());
    await page.click('#open-a');
    await page.keyboard.press('Escape');
    await page.click('#open-b');
    await page.waitForFunction(() => document.querySelector('.lsh-header__sub')?.textContent.includes('fixture-b'));
    await page.evaluate(() => window.fixture.resolvePreview());
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    assert.match(await page.$eval('.lsh-header__sub', el => el.textContent), /fixture-b/);
    await page.keyboard.press('Escape');

    await page.evaluate(() => window.fixture.withoutDir());
    await page.click('#open-a');
    await page.waitForSelector('.lsh-footer .lsh-btn--primary:not([disabled])');
    await page.evaluate(() => {
      const button = document.querySelector('.lsh-footer .lsh-btn--primary');
      button.click(); button.click();
    });
    assert.equal(await page.evaluate(() => window.fixture.events.folder.length), 1);
    await page.keyboard.press('Escape');
    await page.click('#open-b');
    await page.waitForFunction(() => document.querySelector('.lsh-header__sub')?.textContent.includes('fixture-b'));
    await page.evaluate(() => window.fixture.resolveFolder());
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    assert.equal(await page.evaluate(() => window.fixture.events.start.length), 0);
    assert.match(await page.$eval('.lsh-header__sub', el => el.textContent), /fixture-b/);
    await page.close();

    for (const size of [{ width: 320, height: 568 }, { width: 390, height: 844 }, { width: 568, height: 320 }]) {
      const phone = await pageFor(browser, false, { ...size, isMobile: true, hasTouch: true });
      await phone.click('#open-a');
      await phone.waitForSelector('.lsh-footer .lsh-btn--primary:not([disabled])');
      const layout = await phone.evaluate(() => {
        const box = document.querySelector('.lsh-dialog');
        const body = document.querySelector('.lsh-body');
        const footer = document.querySelector('.lsh-footer');
        return { width: box.getBoundingClientRect().width, contentWidth: body.clientWidth,
          scrollWidth: body.scrollWidth, contentHeight: body.clientHeight,
          scrollHeight: body.scrollHeight, actionBottom: footer.getBoundingClientRect().bottom };
      });
      assert.ok(layout.width <= size.width, JSON.stringify(layout));
      assert.ok(layout.scrollWidth <= layout.contentWidth + 1, JSON.stringify(layout));
      if (size.width === 320) assert.ok(layout.scrollHeight > layout.contentHeight, JSON.stringify(layout));
      assert.ok(layout.actionBottom <= size.height + 1, JSON.stringify(layout));
      assert.ok(layout.contentHeight >= 100, JSON.stringify(layout));
      if (process.env.LINGER_SCREENSHOT_DIR) await phone.screenshot({
        path: path.join(process.env.LINGER_SCREENSHOT_DIR, `handoff-${size.width}x${size.height}.png`)
      });
      await phone.close();
    }
    // Pressed state and keyboard focus stay stable through a redraw, including when
    // motion is disabled. No outlines on nested cards; retain the focus ring.
    const steady = await pageFor(browser, true, {width: 950, height: 700});
    try {
      await steady.emulateMediaFeatures([{name: 'prefers-reduced-motion', value: 'reduce'}]);
      await steady.click('#open-a');
      await steady.waitForSelector('.lsh-mode.is-active');
      const history = '[data-role=handoff-history-tab]';
      const compose = '[data-role=handoff-compose-tab]';
      await steady.focus(history);
      await steady.keyboard.press('Enter');
      await steady.waitForSelector(history + '[aria-pressed=true]');
      assert.equal(await steady.$eval(history, n => n === document.activeElement),true,'history tab retains focus after replacement');
      await steady.focus(compose);
      await steady.keyboard.press('Enter');
      await steady.waitForSelector(compose + '[aria-pressed=true]');
      assert.equal(await steady.$eval(compose, n => n === document.activeElement),true,'compose tab retains focus after replacement');
      const surface = await steady.evaluate(() => {
        const css = (sel) => getComputedStyle(document.querySelector(sel));
        const mode = document.querySelector('.lsh-mode.is-active');
        return {
          lines: ['.lsh-header','.lsh-tabs','.lsh-mode','.lsh-dir-card','.lsh-footer'].map(sel => css(sel).borderTopWidth + '/' + css(sel).borderBottomWidth),
          motion: css('.lsh-dialog').animationName, focus: css('[data-role=handoff-compose-tab]').outlineWidth,
          selected: mode.getAttribute('aria-pressed'), nestedInputs: mode.querySelectorAll('input').length
        };
      });
      assert.deepEqual(surface.lines, Array(5).fill('0px/0px'));
      assert.equal(surface.motion,'none');
      assert.equal(surface.focus,'2px');
      assert.equal(surface.selected,'true');
      assert.equal(surface.nestedInputs,0);
      await steady.keyboard.press('Escape');
      assert.equal(await steady.$eval('#open-a', n=>n === document.activeElement),true);
      await steady.keyboard.press('Enter');
      await steady.waitForSelector(compose);
      await steady.keyboard.press('Escape');
      assert.equal(await steady.$eval('#open-a', n=>n === document.activeElement),true,'rapid reopen and Escape restore the opener');
    } finally { await steady.close(); }
    for (const desktop of [true,false]) {
      const page = await pageFor(browser, desktop, desktop
        ? {width: 1000, height: 700} : {width: 390, height: 844, isMobile:true, hasTouch:true});
      try {
        await page.evaluate(() => window.fixture.signedOutGrok());
        await page.click('#open-a');
        await page.waitForSelector('[data-target-mode=create_new]');
        await page.click('[data-target-mode=create_new]');
        const grok = '[data-new-client=grok]';
        await page.waitForSelector(grok + '[aria-disabled=true]');
        assert.match(await page.$eval(grok, el => el.textContent),/请先在电脑上登录 Grok CLI/);
        assert.doesNotMatch(await page.$eval(grok, el => el.textContent),/可新建/);
        assert.equal(await page.$eval(grok, el => el.getAttribute('aria-pressed')),'false');
        await page.click(grok);
        await page.keyboard.press('Enter');
        assert.equal(await page.$eval(grok, el => el.getAttribute('aria-pressed')),'false');
        assert.equal(await page.$eval('[data-new-client=chatgpt]', el => el.getAttribute('aria-pressed')),'true');
        assert.equal(await page.evaluate(() => window.fixture.events.start.length),0);
      } finally { await page.close(); }
      const stale = await pageFor(browser, desktop, desktop
        ? {width:1000,height:700} : {width:390,height:844,isMobile:true,hasTouch:true});
      try {
        await stale.click('#open-a');
        await stale.waitForSelector('[data-target-mode=create_new]');
        await stale.click('[data-target-mode=create_new]');
        const grok = '[data-new-client=grok]';
        await stale.waitForSelector(grok);
        await stale.click(grok);
        await stale.waitForSelector(grok + '[aria-pressed=true]');
        const ready = '.lsh-footer .lsh-btn--primary:not([disabled])';
        await stale.waitForSelector(ready);
        await stale.evaluate(() => window.fixture.signedOutGrok());
        await stale.click(ready);
        await stale.waitForSelector(grok + '[aria-disabled=true][aria-pressed=false]');
        assert.equal(await stale.$('.lsh-footer .lsh-btn--primary:disabled') !== null,true);
        assert.equal(await stale.evaluate(() => window.fixture.events.start.length),1);
      } finally { await stale.close(); }
    }
    console.log('Handoff modal: non-native directory and model pickers, filtering, keyboard/focus, exact transfer settings, stale preview, and responsive layouts passed.');
  } finally {
    await browser.close();
  }
})().catch(err => { console.error(err); process.exitCode = 1; });
