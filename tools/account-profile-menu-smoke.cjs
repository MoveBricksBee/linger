// Shipped Vue page + React menu, isolated IPC in a separate Chrome process.
'use strict';
const assert = require('node:assert/strict'), fs = require('node:fs'), path = require('node:path'), os = require('node:os');
const puppeteer = require(process.env.LINGER_PUPPETEER_PATH || path.join(os.tmpdir(), 'linger-mobile-probe/node_modules/puppeteer-core'));
let fixture = fs.readFileSync(path.join(__dirname, 'chatgpt-scroll-smoke.cjs'), 'utf8');
fixture = fixture.slice(0, fixture.indexOf('(async () =>'))
  .replace(/^const puppeteer =.*$/m, '')
  .replace("file.endsWith('.html') ?", "file.endsWith('.svg') ? 'image/svg+xml' : file.endsWith('.html') ?")
  .replace('const stub =', `responses.mobile_account_list = {ok:true,revision:1,activeAccountId:'profile-a',recoveryRequired:false,accounts:[
    {id:'profile-a',userId:'ua',email:'alex@example.com',label:'个人账号',active:true,status:'saved',lastUsedAt:2},
    {id:'profile-b',userId:'ub',email:'work@example.com',label:'工作账号',active:false,status:'saved',lastUsedAt:1}
  ]};
  responses.get_state.settings.mobileAccountEmail='alex@example.com';
  responses.get_local_settings.mobileAccountEmail='alex@example.com';
  const stub =`);
fixture = fixture.replace("    if(cmd==='set_active_session'){", `
    if(cmd==='mobile_account_switch'){
      const metadata=window.__responses.mobile_account_list;
      metadata.activeAccountId=payload.accountId;
      metadata.accounts.forEach(row=>{row.active=row.id===payload.accountId;});
      metadata.revision++;
      return structuredClone(metadata);
    }
    if(cmd==='mobile_account_remove'){
      if(window.__removeFailure)throw Error('fixture: 删除服务暂不可用');
      await new Promise(resolve=>setTimeout(resolve,window.__removeDelay||0));
      const metadata=window.__responses.mobile_account_list;
      metadata.accounts=metadata.accounts.filter(row=>row.id!==payload.accountId);
      if(metadata.activeAccountId===payload.accountId)metadata.activeAccountId=null;
      metadata.revision++;
      return structuredClone({...metadata,warning:window.__removeWarning?'仅已从本机清除登录态，服务端撤销未确认':''});
    }
    if(cmd==='set_active_session'){`);
fixture = fixture.replace('window.__emitMirror=', `window.__emitReply=payload=>{
  for(const [id,row] of listeners) if(row.event==='linger:reply') window['_cb'+row.handler]({event:row.event,id,payload});
};window.__emitMirror=`);
const {server} = new Function('require','__dirname',fixture+'\nreturn {server};')(require,__dirname);
const output = path.join(os.tmpdir(),'linger-account-profile-menu');fs.mkdirSync(output,{recursive:true});
(async()=>{
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
  let browser; const errors=[],report=[];
  try {
    browser=await puppeteer.launch({executablePath:process.env.CHROME_PATH||(process.platform==='win32'?'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe':'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'),headless:true,windowsHide:true,args:['--no-first-run','--disable-gpu']});
    const page=await browser.newPage();page.on('pageerror',e=>errors.push(e.message));
    await page.setViewport({width:1280,height:900});
    await page.goto('http://127.0.0.1:'+server.address().port,{waitUntil:'networkidle2'});
    await page.waitForFunction(()=>document.querySelector('#linger-account-entry')?.dataset.account==='个人账号\nalex@example.com');
    await page.$eval('.linger-ui-sidebar__status-filter [role="radio"]', el=>el.click());
    await page.evaluate(()=>{
      const original=window.__responses.get_state.sessions[0];
      window.__responses.get_state.sessions.push({...structuredClone(original),id:'chatgpt-unread',title:'Unread fixture',messages:[{id:'account-unread-reply',role:'assistant',body:'Unread answer',ts:Date.now()}]});
      window.__emitState();
      localStorage.setItem('linger.account.unread.profile-b',JSON.stringify({count:4}));
    });
    await page.waitForSelector('[data-session-id="chatgpt-unread"]');
    await page.evaluate(()=>window.__emitReply({sessionId:'chatgpt-unread',messageId:'account-unread-reply'}));
    await page.waitForFunction(()=>window.lingerAccountUnread?.count()===1);
    const avatarBounds=await page.$eval('#linger-account-entry',node=>node.getBoundingClientRect().toJSON());
    assert.equal(avatarBounds.width,40,'idle trigger displays only the avatar');
    assert.equal(await page.$eval('.linger-account-entry__details',node=>getComputedStyle(node).visibility),'hidden');
    await page.hover('#linger-account-entry');
    const expansion=await page.$eval('#linger-account-entry',async node=>{
      const widths=[],start=performance.now(),target=parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--linger-account-expand-width'));
      while(performance.now()-start<720){widths.push(node.getBoundingClientRect().width);await new Promise(requestAnimationFrame);}
      return {peak:Math.max(...widths),target,bounds:node.getBoundingClientRect().toJSON()};
    });
    assert.ok(expansion.peak>expansion.target+1,'expansion overshoots and settles with a spring');
    assert.equal(expansion.bounds.width,expansion.target);
    assert.equal(expansion.target,190,'account gallery uses the shorter width');
    assert.equal(await page.$eval('#linger-account-entry',node=>getComputedStyle(node).borderRadius),'12px','gallery uses smaller corners');
    assert.equal(expansion.bounds.left,avatarBounds.left,'gallery expands to the right');
    assert.equal(expansion.bounds.top,avatarBounds.top,'hover never moves avatar vertically');
    assert.equal(await page.$eval('.linger-account-entry__details',node=>getComputedStyle(node).visibility),'visible','hover reveals current account');
    await page.hover('.linger-account-entry__details');
    assert.equal(await page.$eval('#linger-account-entry',node=>node.matches(':hover')),true,'pointer can enter expanded account information');
    await page.screenshot({path:path.join(output,'account-avatar-hover.png')});
    await page.click('.linger-account-entry__details');
    await page.waitForSelector('.linger-accounts[open] .account-profile');
    assert.equal(await page.$eval('#linger-account-entry',node=>node.getAttribute('aria-expanded')),'true','expanded information opens the same menu as the avatar');
    await page.mouse.move(avatarBounds.left+20,avatarBounds.top+20);
    await page.keyboard.press('Escape');
    await page.waitForFunction(()=>!document.querySelector('.linger-accounts').open);
    await new Promise(resolve=>setTimeout(resolve,720));
    assert.equal(await page.$eval('#linger-account-entry',node=>node.getBoundingClientRect().width),40,'closing menu with pointer over avatar does not reopen gallery');
    assert.equal(await page.$eval('.linger-account-entry__details',node=>getComputedStyle(node).visibility),'hidden','restored keyboard focus does not expand gallery');
    await page.mouse.move(600,100);
    await page.hover('#linger-account-entry');
    await page.waitForFunction(()=>document.querySelector('#linger-account-entry').getBoundingClientRect().width>180);
    await page.click('.linger-account-entry__details');
    await page.waitForSelector('.linger-accounts[open] .account-profile');
    await page.click('.linger-accounts [data-close]');
    await page.waitForFunction(()=>!document.querySelector('.linger-accounts').open);
    await page.mouse.move(600,100);
    await page.waitForFunction(()=>document.querySelector('#linger-account-entry').getBoundingClientRect().width===40);
    assert.equal(await page.$eval('.linger-account-entry__details',node=>getComputedStyle(node).visibility),'hidden','leaving gallery retracts account information');
    assert.ok(await page.$eval('#linger-account-entry',node=>{
      node.focus();
      const style=getComputedStyle(node);
      const frameless=style.outlineStyle==='none'&&style.boxShadow==='none';
      node.blur();
      return frameless;
    }),'focused avatar has no circular outline');
    assert.equal(await page.$('.linger-titlebar-settings'),null,'titlebar settings entry removed');
    const themes=await page.evaluate(async()=>(await import('/assets/colorTheme-CIeXqpaX.js')).t.map(theme=>theme.id));
    console.log('themes: '+JSON.stringify(themes));
    for(const theme of themes) {
      await page.evaluate(theme=>{window.__responses.get_state.settings.colorTheme=theme;window.__responses.get_local_settings.colorTheme=theme;window.__emitState();},theme);
      await page.waitForFunction(theme=>document.documentElement.dataset.lingerTheme===theme,{timeout:5000},theme);
      await page.click('#linger-account-entry');await page.waitForSelector('.linger-accounts[open] .account-profile');
      await page.waitForFunction(()=>document.querySelector('.account-profile img').naturalWidth>0);
      assert.equal(await page.$$('.linger-accounts__row').then(rows=>rows.length),0);
      await page.hover('[data-account-submenu-trigger]');
      await page.waitForSelector('[data-account-submenu] .linger-accounts__row');
      assert.equal(await page.$eval('[data-account-unread="profile-a"]',node=>node.textContent),'1 未读','current account shows live unread count');
      assert.equal(await page.$eval('[data-account-unread="profile-b"]',node=>node.textContent),'上次 4 未读','other account keeps its own last count');
      assert.equal(await page.$eval('[data-account-submenu-trigger]',node=>{node.focus();return getComputedStyle(node).outlineStyle;}),'none','account controls have no focus outline');
      await page.hover('[data-account-submenu] [data-account-select="profile-b"]');
      await new Promise(resolve=>setTimeout(resolve,220));
      assert.equal(await page.$('[data-account-submenu]').then(Boolean),true,'pointer can cross into submenu without closing it');
      await new Promise(resolve=>setTimeout(resolve,350));
      await page.waitForFunction(()=>document.querySelector('#linger-account-entry').getBoundingClientRect().width===40);
      const geometry=await page.evaluate(()=>{
        const r=node=>node?.getBoundingClientRect().toJSON();
        const entry=r(document.querySelector('#linger-account-entry')), send=r(document.querySelector('.linger-ui-composer__send-inline'));
        return {menu:r(document.querySelector('.linger-accounts')),entry,send,
          overlap:!!send&&Math.min(entry.right,send.right)>Math.max(entry.left,send.left)&&Math.min(entry.bottom,send.bottom)>Math.max(entry.top,send.top),
          menuFits:document.querySelector('[data-account-submenu]').scrollWidth<=document.querySelector('[data-account-submenu]').clientWidth && document.documentElement.scrollWidth<=innerWidth,
          rows:document.querySelectorAll('.linger-accounts__row').length, submenu:r(document.querySelector('[data-account-submenu]'))};
      });
      assert.ok(geometry.entry.left < 40 && geometry.entry.right < 220,'entry sits inside sidebar footer');
      assert.equal(geometry.entry.width,40,'avatar trigger stays compact with an expanded sidebar');
      assert.equal(await page.$eval('.linger-account-entry__details',node=>getComputedStyle(node).visibility),'hidden','open menu retracts gallery');
      assert.ok(geometry.submenu.left>=0&&geometry.submenu.right<=1280&&geometry.submenu.top>=0&&geometry.submenu.bottom<=900);
      assert.ok(geometry.menu.width<=262&&geometry.menu.height<=260,'compact main profile menu');
      assert.deepEqual(await page.$$eval('.linger-accounts__row',rows=>rows.map(row=>row.querySelectorAll('button').length)),[2,1]);
      assert.equal(geometry.rows,2);assert.ok(geometry.menuFits);assert.ok(geometry.menu.right<=1280&&geometry.menu.left>=0);
      assert.equal(geometry.overlap,false,'account trigger must not overlap the send button');
      await page.screenshot({path:path.join(output,'profile-'+theme+'.png')});
      report.push({theme,...geometry});await page.keyboard.press('Escape');
      if(await page.$eval('.linger-accounts',node=>node.open))await page.keyboard.press('Escape');
      assert.equal(await page.evaluate(()=>document.activeElement.id),'linger-account-entry');
      assert.equal(await page.$eval('#linger-account-entry',node=>getComputedStyle(node).outlineStyle),'none','restoring focus after closing menu has no avatar ring');
    }
    await page.click('#linger-account-entry');
    await page.hover('[data-account-submenu-trigger]');
    await page.click('[data-account-select="profile-b"]');
    await page.waitForFunction(()=>document.querySelector('#linger-account-entry').dataset.account.includes('work@example.com'));
    assert.equal(await page.$eval('[data-account-unread="profile-b"]',node=>node.textContent),'上次 4 未读','switch preserves B cache until a B state frame arrives');
    assert.equal(await page.$('.account-row-actions button'),null,'a cached count must not allow marking the account read');
    await page.evaluate(()=>window.dispatchEvent(new CustomEvent('linger:unread-change',{detail:{email:'alex@example.com',count:9}})));
    assert.equal(await page.evaluate(()=>JSON.parse(localStorage.getItem('linger.account.unread.profile-b')).count),4,'delayed A notice cannot overwrite B count');
    await page.evaluate(()=>{
      window.__responses.get_state.settings.mobileAccountEmail='work@example.com';
      window.__emitState();
    });
    await page.waitForFunction(()=>document.querySelector('[data-account-unread="profile-b"]').textContent==='1 未读');
    await page.waitForSelector('.linger-accounts__row:has([data-account-select="profile-b"]) .account-row-actions button');
    await page.click('[data-account-select="profile-a"]');
    await page.waitForFunction(()=>document.querySelector('#linger-account-entry').dataset.account.includes('alex@example.com'));
    assert.equal(await page.$eval('[data-account-unread="profile-a"]',node=>node.textContent),'上次 1 未读','switching back preserves A cache until its own state frame');
    await page.evaluate(()=>{
      window.__responses.get_state.settings.mobileAccountEmail='alex@example.com';
      window.__emitState();
    });
    await page.waitForFunction(()=>document.querySelector('[data-account-unread="profile-a"]').textContent==='1 未读');
    await page.keyboard.press('Escape');
    if(await page.$eval('.linger-accounts',node=>node.open))await page.keyboard.press('Escape');
    await page.click('[data-session-id="chatgpt-unread"]');
    await page.waitForFunction(()=>window.lingerAccountUnread.count()===0);
    assert.equal(await page.evaluate(()=>JSON.parse(localStorage.getItem('linger.account.unread.profile-a')).count),0,'reading a session updates persisted account count');
    await page.click('.tree-header__btn[title="收起资源管理器"]');
    await new Promise(resolve=>setTimeout(resolve,350));
    const compact=await page.evaluate(()=>{
      const entry=document.querySelector('#linger-account-entry').getBoundingClientRect();
      const send=document.querySelector('.linger-ui-composer__send-inline').getBoundingClientRect();
      return {entry:entry.toJSON(),send:send.toJSON(),overlap:Math.min(entry.right,send.right)>Math.max(entry.left,send.left)&&Math.min(entry.bottom,send.bottom)>Math.max(entry.top,send.top)};
    });
    assert.equal(compact.overlap,false,'collapsed explorer send clearance: '+JSON.stringify(compact));
    report.push({collapsedExplorer:compact});
    await page.evaluate(()=>{document.querySelector('.linger-ui-composer__input-wrap').style.minHeight='230px';});
    assert.ok(await page.evaluate(()=>document.querySelector('#linger-account-entry').getBoundingClientRect().right < document.querySelector('.linger-ui-composer__input-wrap').getBoundingClientRect().left),'sidebar footer remains outside composer');
    await page.setViewport({width:980,height:740});
    await page.click('#linger-account-entry');
    await page.waitForSelector('.linger-accounts[open]');
    const narrow=await page.$eval('.linger-accounts',node=>{const r=node.getBoundingClientRect();return r.top>=0&&r.left>=0&&r.right<=innerWidth&&r.bottom<=innerHeight;});
    assert.ok(narrow,'menu stays in bounds in a narrow window');
    await page.evaluate(()=>{window.__profileSettingsEvents=0;window.addEventListener('linger:open-settings',()=>window.__profileSettingsEvents++);});
    await page.click('[data-account-select="settings"]');
    await page.waitForFunction(()=>window.__profileSettingsEvents===1);
    await page.waitForSelector('.settings-drawer',{visible:true});
    assert.equal(await page.$eval('.linger-accounts',node=>node.open),false);
    await page.$$eval('.settings-drawer .base-tabs__item',items=>items.find(item=>item.textContent.trim()==='账号管理').click());
    await page.waitForFunction(()=>document.querySelectorAll('.account-management-row').length===2&&!document.querySelector('[data-delete-account]').disabled);
    console.log('manager layout: '+JSON.stringify(await page.evaluate(()=>{
      const pane=document.querySelector('.linger-account-management-page');
      return {active:document.querySelector('.settings-drawer .base-tabs__item.active')?.textContent,panes:document.querySelectorAll('.linger-account-management-page').length,
        nodes:[pane,pane?.parentElement,pane?.querySelector('[data-delete-account]')].map(node=>node?{class:node.className,style:node.getAttribute('style'),display:getComputedStyle(node).display,rect:node.getBoundingClientRect().toJSON()}:null)};
    })));
    await page.waitForSelector('.linger-account-management-page',{visible:true});
    await page.waitForFunction(()=>{const r=document.querySelector('.linger-account-management-page').getBoundingClientRect();return r.left>=0&&r.right<=innerWidth;});
    const deleteButton=id=>'.account-management-row[data-account-id="'+id+'"] [data-delete-account]';
    await page.click(deleteButton('profile-b'));
    assert.equal(await page.evaluate(()=>window.__calls.filter(([cmd])=>cmd==='mobile_account_remove').length),0,'opening confirmation does not delete');
    await page.$$eval('.account-management-confirm button',buttons=>buttons.find(button=>button.textContent==='取消').click());
    assert.equal(await page.evaluate(()=>window.__calls.filter(([cmd])=>cmd==='mobile_account_remove').length),0,'cancel does not delete');
    await page.evaluate(()=>{window.__removeFailure=true;});
    await page.click(deleteButton('profile-b'));await page.click('[data-confirm-delete]');
    await page.waitForFunction(()=>document.querySelector('.account-management-error')?.textContent.includes('删除服务暂不可用'));
    assert.equal(await page.$$('.account-management-row').then(rows=>rows.length),2,'failed delete preserves accounts');
    await page.waitForSelector('.linger-notice[data-state="open"]');
    assert.match(await page.$eval('.linger-notice-message',node=>node.textContent),/删除服务暂不可用/);
    await page.click('.linger-notice-close');await page.waitForFunction(()=>!document.querySelector('.linger-notice'));
    await page.evaluate(()=>{window.__removeFailure=false;window.__removeDelay=250;window.__removeWarning=true;});
    await page.click(deleteButton('profile-b'));await page.click('[data-confirm-delete]');
    assert.ok(await page.$$eval('.linger-account-management-page button',buttons=>buttons.every(button=>button.disabled)),'pending delete disables repeated operations');
    await page.waitForFunction(()=>document.querySelectorAll('.account-management-row').length===1&&!document.querySelector('[data-delete-account]').disabled);
    assert.equal(await page.evaluate(()=>window.__responses.mobile_account_list.activeAccountId),'profile-a','deleting B preserves active A');
    assert.match(await page.$eval('.account-management-status',node=>node.textContent),/仅已从本机清除/);
    await page.screenshot({path:path.join(output,'account-management.png')});
    assert.match(await page.$eval('.linger-notice-message',node=>node.textContent),/服务端撤销未确认/);
    await page.click('.linger-notice-close');await page.waitForFunction(()=>!document.querySelector('.linger-notice'));
    await page.evaluate(()=>{window.__removeWarning=false;});
    await page.click(deleteButton('profile-a'));
    assert.match(await page.$eval('.account-management-confirm',node=>node.textContent),/删除当前账号后将退出登录/);
    await page.click('[data-confirm-delete]');
    await page.waitForFunction(()=>document.querySelector('.account-management-empty')?.textContent.includes('没有保存的账号'));
    assert.equal(await page.evaluate(()=>window.__responses.mobile_account_list.activeAccountId),null);
    assert.equal(await page.$eval('.account-management-status',node=>node.textContent),'','Confirmed deletion has no success banner');
    assert.equal(await page.$('.linger-notice'),null,'Confirmed deletion has no exception popup');
    assert.deepEqual(await page.evaluate(()=>window.__calls.filter(([cmd])=>cmd==='mobile_account_remove').map(([,args])=>args.accountId)),['profile-b','profile-b','profile-a']);
    await page.keyboard.press('Escape');
    await page.click('#linger-account-entry');
    await page.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'reduce'}]);
    assert.equal(await page.$eval('.linger-accounts',node=>getComputedStyle(node).animationName),'none');
    await page.keyboard.press('Escape');
    await page.$eval('#linger-account-entry',node=>node.blur());
    await page.hover('#linger-account-entry');
    assert.equal(await page.$eval('#linger-account-entry',node=>getComputedStyle(node).transitionDuration),'0s','reduced motion expands gallery without animation');
    await page.mouse.move(600,100);
    assert.equal(await page.$eval('#linger-account-entry',node=>node.getBoundingClientRect().width),40,'reduced motion retracts gallery immediately');
    assert.deepEqual(errors,[]);
    fs.writeFileSync(path.join(output,'result.json'),JSON.stringify({passed:true,report,errors},null,2));
    console.log('PASS: full desktop assets, seven themes, avatar, two-account menu, collapsed/expanded composer clearance, narrow bounds, reduced motion, Esc focus; '+output);
  } finally {if(browser)await browser.close();await new Promise(resolve=>server.close(resolve));}
})().catch(error=>{console.error(error);process.exitCode=1;});
