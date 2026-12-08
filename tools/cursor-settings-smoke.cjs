// Shipped settings UI, isolated IPC: client ownership, disclosures, actions and overflow.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const fixture = fs.readFileSync(path.join(__dirname, 'chatgpt-scroll-smoke.cjs'), 'utf8').replace("file.endsWith('.js') ?", "file.endsWith('.svg') ? 'image/svg+xml' : file.endsWith('.js') ?");
const { server, responses } = new Function('require', '__dirname', fixture.slice(0, fixture.indexOf('(async () =>')) + '\nreturn {server,responses};')(require, __dirname);
const output = path.resolve(__dirname, '../.tmp/cursor-settings');
fs.mkdirSync(output, {recursive: true});
const pause = () => new Promise(resolve => setTimeout(resolve, 250));
(async () => {
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const browser = await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true,args:['--no-first-run','--disable-gpu']});
  try {
    const page = await browser.newPage(), errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.evaluateOnNewDocument(()=>{
      window.__TAURI_EVENT_PLUGIN_INTERNALS__={unregisterListener(){}};
    });
    await page.setViewport({width:1280,height:900});
    const url = 'http://127.0.0.1:' + server.address().port;
    await page.goto(url, {waitUntil:'networkidle2'});
    for (const engine of (process.argv.includes('--cursor-only') ? ['cursor'] : ['chatgpt','grok','grok-bot','claude','kiro','antigravity','cursor'])) {
      await page.evaluate(engine => localStorage.setItem('linger:client-engine',engine),engine);
      await page.reload({waitUntil:'networkidle2'});
      await page.waitForSelector('.linger-ui-app-shell');
      await page.evaluate(engine => {
        const long = 'desktop（经典窗口）的 bundle 未检测到 Linger 会话补丁：C:/Users/Administrator/AppData/Local/Programs/cursor/resources/app/out/vs/workbench/workbench.desktop.main.js；请重新安装补丁并完全重启 Cursor。';
        window.__responses.linger_hook_get_status = {installed:false,status:'unreadable',message:long};
        window.__responses.auto_chat_hook_status = {installed:false,needsReinstall:true,reason:long,currentVersion:'0.3.14',installedVersion:'0.3.5'};
        window.__responses.check_mcp_installed = {installed:true};
        window.__responses.cursor_get_custom_path = 'C:/Users/Administrator/AppData/Local/Programs/very-long-custom-cursor-installation/Cursor.exe';
        window.__responses.get_state.settings.cursorDataDir = 'C:/Users/Administrator/AppData/Roaming/Cursor/User/very-long-custom-installation-folder/globalStorage-parent';
        window.__responses.get_state.settings.composerModelPollMs = 2500;
        window.__responses.get_state.settings.forceRenewMin = 0;
        window.__emitState();
        window.__calls = [];
        window.__lingerSettingsTab = engine === 'chatgpt' ? 'account' : 'system';
        const entry = [...document.querySelectorAll('button,[role="button"],[title],[aria-label]')].find(el => el.getAttribute('aria-label') === '设置' || el.title === '设置');
        if (entry) entry.click(); else window.dispatchEvent(new CustomEvent('linger:open-settings'));

      },engine);
      await page.waitForSelector('.settings-drawer');
      await pause();
      const state = await page.evaluate(() => ({
        tabs:[...document.querySelectorAll('.settings-drawer .base-tabs__item')].map(el=>el.textContent.trim()),
        panel:!!document.querySelector('.linger-cursor-settings'),
        active:document.querySelector('.settings-drawer .base-tabs__item.active')?.textContent.trim(),
        commands:window.__calls.map(([cmd])=>cmd)
      }));
      assert.equal(state.tabs.includes('Cursor 集成'),engine==='cursor',engine+' navigation');
      assert.equal(state.tabs.includes('Cursor 账号'),false,engine+' account navigation');
      assert.equal(state.panel,engine==='cursor',engine+' content');
      for (const cmd of ['cursor_list_accounts','cursor_switch_account','cursor_import_accounts','cursor_refresh_account_tokens']) assert(!state.commands.includes(cmd),engine+' no longer calls removed account command '+cmd);
      assert.equal(await page.$('.linger-ui-marquee-wrap'), null, engine+' promotion stays removed');
      if(engine!=='cursor') {
        assert.equal(state.active,'会话设置','Old system deep link must fall back');
        for(const tab of state.tabs) {
          await page.$$eval('.settings-drawer .base-tabs__item',(els,tab)=>els.find(el=>el.textContent.trim()===tab).click(),tab);
          await pause();
          const text = await page.$eval('.settings-drawer',el=>el.innerText);
          assert.doesNotMatch(text,/Cursor|模型状态刷新间隔|强制续期间隔|Windows 中文乱码修复/,engine+' '+tab+' must contain only applicable settings');
        }
        const commands=await page.evaluate(()=>window.__calls.map(([cmd])=>cmd));
        for(const cmd of ['linger_hook_get_status','auto_chat_hook_status','cursor_ensure_local_paths','cursor_get_custom_path','cursor_check_auto_update_disabled','linger_get_encoding_status','cursor_list_accounts']) assert.ok(!commands.includes(cmd),engine+' must not probe '+cmd);
        if(engine==='chatgpt') await page.screenshot({path:path.join(output,'chatgpt-settings.png')});
        await page.$$eval('.settings-drawer .base-tabs__item',els=>els.find(el=>el.textContent.trim()==='会话设置').click());
        const generic = await page.$eval('.settings-drawer',el=>el.innerText);
        for(const label of ['回复提醒音','长消息显示','Agent 行为规则','追问建议','全局附加内容']) assert.ok(generic.includes(label),label+' remains shared');
        await page.$$eval('.settings-drawer .linger-ui-drawer__footer button',els=>els.find(el=>el.textContent.trim()==='保存').click());
        await pause();
        const saved=await page.evaluate(()=>window.__calls.filter(([cmd])=>cmd==='update_settings').at(-1)?.[1]?.settings);
        assert.ok(saved,engine+' generic settings still save');
        assert.equal(saved.composerModelPollMs,2500,'Hidden Cursor refresh interval is not rounded on save');
        assert.equal(saved.forceRenewMin,0,'Hidden Cursor renewal remains disabled');
        assert.match(saved.cursorDataDir,/very-long-custom-installation-folder/,'Hidden Cursor directory survives');
      } else {
        assert.equal(state.active,'Cursor 集成');
        assert.ok(state.commands.includes('linger_hook_get_status'),'Cursor still checks patch status');
        assert.equal(await page.$$eval('.linger-cursor-settings details[open]',els=>els.length),0);
        await page.$$eval('.settings-drawer .base-tabs__item',els=>els.find(el=>el.textContent.trim()==='版本和服务').click());
        assert.doesNotMatch(await page.$eval('.settings-drawer',el=>el.innerText),/禁用.*自动更新/,'Linger version page no longer contains Cursor updates');
        await page.$$eval('.settings-drawer .base-tabs__item',els=>els.find(el=>el.textContent.trim()==='会话设置').click());
        assert.doesNotMatch(await page.$eval('.settings-drawer',el=>el.innerText),/模型状态刷新间隔|强制续期间隔/,'Cursor preferences moved out of general settings');
        await page.$$eval('.settings-drawer .base-tabs__item',els=>els.find(el=>el.textContent.trim()==='Cursor 集成').click());
        await page.evaluate(() => { window.__lingerThemePreview.value = 'indigoCyan'; });
        await page.waitForFunction(() => document.documentElement.dataset.lingerTheme === 'indigoCyan');
        await pause();
        await page.screenshot({path:path.join(output,'cursor-default.png')});
        await page.evaluate(() => {
          window.__lingerThemePreview.value = 'daylight';
        });
        await pause();
        await page.screenshot({path:path.join(output,'cursor-daylight.png')});
        await page.evaluate(() => {
          window.__lingerThemePreview.value = 'indigoCyan';
        });
        await pause();
        // Enter toggles the native disclosure, preserves full diagnostics and focus.
        const summary = await page.$('.linger-cursor-retry summary');
        await summary.focus(); await page.keyboard.press('Enter'); await pause();
        assert.equal(await page.$eval('.linger-cursor-retry details',el=>el.open),true);
        assert.match(await page.$eval('.linger-cursor-retry .linger-settings-details__body',el=>el.innerText),/workbench.desktop.main.js/);
        for(const width of [1280,760,620]) {
          await page.setViewport({width,height:900});
          await page.$$eval('.linger-cursor-settings details',els=>els.forEach(el=>{el.open=true;}));
          await pause();
          assert.match(await page.$eval('.linger-cursor-path-row > div',el=>el.title), /very-long-custom-cursor-installation/);
          const geometry = await page.$eval('.linger-cursor-settings',el=>({width:el.clientWidth,scroll:el.scrollWidth}));
          assert.ok(geometry.scroll<=geometry.width+1,'No horizontal overflow at '+width+': '+JSON.stringify(geometry));
          await page.screenshot({path:path.join(output,'cursor-expanded-'+width+'.png')});
        }
        for(const label of ['模型状态刷新间隔（秒）','强制续期间隔（分钟）','禁用 Cursor 自动更新','Windows 中文乱码修复（UTF-8 码页）']) {
          assert.ok(await page.$eval('.linger-cursor-settings',(el,label)=>el.innerText.includes(label),label),label+' is available in Cursor integration');
        }
        const buttons=await page.$$eval('.linger-cursor-settings button',els=>els.map(el=>el.textContent.trim()));
        for(const label of ['选择路径','选择目录','排查并重试','卸载 MCP 组件','安装重试补丁']) assert.ok(buttons.includes(label),label+' retained');
        await page.$eval('#linger-cursor-port',el=>{el.value='36200';el.dispatchEvent(new Event('change',{bubbles:true}));});
        assert.ok(await page.evaluate(()=>window.__calls.some(([cmd,args])=>cmd==='auto_chat_set_port'&&args.port===36200)),'Port edit reaches native command');
        await page.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'reduce'}]);
        assert.equal(await page.$eval('.linger-cursor-settings summary i',el=>getComputedStyle(el).transitionDuration),'0s');
        await page.setViewport({width:1280,height:900});
        assert.equal(await page.$('.linger-account-host'),null,'Removed account manager stays absent');
        // The header's real picker callback must update an already-open drawer too.
        await page.$eval('.linger-client-picker__trigger',el=>el.click());
        await page.waitForSelector('.linger-client-picker__item[data-value="chatgpt"]');
        await page.$eval('.linger-client-picker__item[data-value="chatgpt"]',el=>el.click());
        await pause();
        assert.equal(await page.$('.linger-account-host'),null,'Removed account manager stays absent across clients');
        assert.equal(await page.$('.linger-cursor-settings'),null,'Leaving Cursor unmounts integration');
        assert.equal(await page.$eval('.settings-drawer .base-tabs__item.active',el=>el.textContent.trim()),'会话设置','Selected Cursor page falls back immediately');
        await page.$eval('.linger-client-picker__trigger',el=>el.click());
        await page.$eval('.linger-client-picker__item[data-value="cursor"]',el=>el.click());
        await pause();
        await page.$$eval('.settings-drawer .base-tabs__item',els=>els.find(el=>el.textContent.trim()==='Cursor 集成').click());
        assert.equal(await page.$$eval('.linger-cursor-settings details[open]',els=>els.length),0,'Returning to Cursor mounts fresh disclosures');
        console.log('PASS open integration drawer follows client changes');
      }
      console.log('PASS '+engine+' settings ownership');
    }
    assert.deepEqual(errors,[],'No runtime errors');
    console.log('CURSOR SETTINGS SMOKE PASS; screenshots: '+output);
  } finally { await browser.close(); server.close(); }
})().catch(error=>{console.error(error);process.exitCode=1;});
