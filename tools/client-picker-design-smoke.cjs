// Real shipped UI with isolated IPC fixtures. No native window is resized.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path'), http = require('node:http');
const childProcess = require('node:child_process');
const spawn = childProcess.spawn;
childProcess.spawn = (program, args, options) => spawn(program, args, { ...options, windowsHide:true });
require('node:module').syncBuiltinESMExports();
const runtime = require('./decision-test-runtime.cjs');
const puppeteer = runtime.puppeteer();
const root = path.resolve(__dirname, '../frontend');
const out = path.resolve(__dirname, '../.linger-recon/client-picker-design');
const settings = fs.readFileSync(path.join(__dirname, 'settings-smoke.cjs'), 'utf8');
const responses = new Function(settings.slice(settings.indexOf('const settingsJson ='), settings.indexOf('const stubJs =')) + '\nreturn responses;')();
responses.get_state.bridgeConnected = true;
const waitingFixture = require('./fixtures/client-waiting-counts.cjs');
responses.get_state.sessions = waitingFixture.sessions;
for (const [id, title, lastTs] of [
  ['cursor-waitingUser', 'Cursor 旧回复', 1000],
  ['mcp-fixture-cursor', 'Cursor 最新回复', 2000],
  ['claude-waitingUser', 'Claude 架构审查', 3000],
  ['chatgpt-waitingUser', 'ChatGPT 当前客户端回复', 4000],
]) {
  Object.assign(responses.get_state.sessions.find(session => session.id === id), { title, lastTs });
}
responses.get_state.waitSnapshot.sessionRuntimeStatuses = waitingFixture.statuses;
const stub = `if(!localStorage.getItem('linger:client-engine'))localStorage.setItem('linger:client-engine','chatgpt');
window.__responses=${JSON.stringify(responses)};let counter=1;const listeners=new Map();
window.__emitState=()=>{for(const [id,row] of listeners)if(row.event==='linger:state')window['_cb'+row.handler]({event:row.event,id,payload:structuredClone(window.__responses.get_state)});};
window.__emitReply=payload=>{for(const [id,row] of listeners)if(row.event==='linger:reply')window['_cb'+row.handler]({event:row.event,id,payload});};
window.__TAURI_INTERNALS__={invoke:async(cmd,payload)=>{
if(cmd==='plugin:event|listen'){const id=counter++;listeners.set(id,payload);return id;}
if(cmd==='plugin:event|unlisten'){listeners.delete(payload.eventId);return null;}
if(cmd==='set_active_session'){window.__activeSessionId=payload.id;window.__responses.get_state.activeSessionId=payload.id;}
return structuredClone(window.__responses[cmd]??null);},
transformCallback:cb=>{const id=counter++;window['_cb'+id]=cb;return id;},
metadata:{currentWindow:{label:'linger-authorized-main'},currentWebview:{label:'linger-authorized-main'}},
plugins:{path:{sep:'\\\\',delimiter:';'}}};`;
const server = http.createServer((req,res) => {
  const url = new URL(req.url, 'http://localhost');
  const file = path.join(root, url.pathname === '/' ? 'index.html' : url.pathname.slice(1));
  if (!file.startsWith(root + path.sep) || !fs.existsSync(file)) {res.statusCode=404;return res.end();}
  res.setHeader('content-type', file.endsWith('.js') ? 'text/javascript' : file.endsWith('.css') ? 'text/css' : file.endsWith('.html') ? 'text/html' : file.endsWith('.svg') ? 'image/svg+xml' : 'application/octet-stream');
  let content = fs.readFileSync(file);
  if (url.pathname === '/') content = content.toString().replace('<head>', '<head><script>'+stub+'</script>');
  res.end(content);
});
(async () => {
  fs.mkdirSync(out, {recursive:true});
  await new Promise(r=>server.listen(0,'127.0.0.1',r));
  let browser;
  try {
    browser = await puppeteer.launch({executablePath:runtime.browserPath(),headless:true,args:['--no-first-run','--disable-gpu']});
    const page = await browser.newPage(), errors=[], icons=new Set();
    page.on('pageerror',e=>errors.push(e.message));
    page.on('response',r=>{if(r.url().includes('/assets/client-icons/') && r.status()===200) icons.add(r.url().split('/').pop());});
    await page.setViewport({width:1280,height:820});
    await page.goto('http://127.0.0.1:'+server.address().port,{waitUntil:'networkidle2'});
    const trigger='.linger-client-picker__trigger', popup='.linger-client-picker__dropdown';
    await page.waitForSelector(trigger);
    // The global client context sits by the brand, independent of the settings group.
    for (const theme of ['daylight','indigoCyan']) for (const width of [800,980,1280,1920]) {
      await page.setViewport({width,height:820});
      await page.evaluate(theme=>{
        window.__responses.get_state.settings.colorTheme=theme;
        window.__responses.get_local_settings.colorTheme=theme;
        window.__emitState();
      },theme);
      await page.waitForFunction(theme=>document.documentElement.dataset.lingerTheme===theme,{},theme);
      const layout=await page.evaluate(()=>{
        const box=selector=>document.querySelector(selector).getBoundingClientRect().toJSON();
        const picker=document.querySelector('.linger-client-engine');
        const controls=[...document.querySelectorAll('.linger-ui-titlebar .base-select__trigger,.linger-titlebar-settings,.linger-env-status__btn')];
        return {logo:box('.linger-ui-titlebar__logo'),client:box('.linger-client-engine'),actions:box('.linger-ui-titlebar__actions'),
          inBrand:!!picker.closest('.linger-ui-titlebar__drag'),label:!!picker.querySelector('.linger-app-mode__label'),
          inActions:!!document.querySelector('.linger-ui-titlebar__actions > .linger-ui-titlebar__status'),
          controls:controls.map(el=>{const r=el.getBoundingClientRect(),hit=document.elementFromPoint(r.x+r.width/2,r.y+r.height/2);
            return {left:r.left,right:r.right,height:r.height,reachable:hit===el||el.contains(hit)};})};
      });
      assert.ok(layout.inBrand && layout.inActions && !layout.label,'Client and configuration have separate groups');
      assert.ok(layout.logo.width>=24 && layout.logo.right<layout.client.left && layout.client.right<layout.actions.left,JSON.stringify(layout));
      assert.ok(layout.controls.every(r=>r.left>=0&&r.right<=width&&r.height>=39&&r.reachable),JSON.stringify({theme,width,layout}));
      if(width===1280) await page.screenshot({path:path.join(out,'titlebar-'+theme+'.png'),clip:{x:0,y:0,width,height:64}});
    }
    await page.setViewport({width:1280,height:820});
    await page.evaluate(()=>{
      window.__responses.get_state.settings.colorTheme='daylight';
      window.__responses.get_local_settings.colorTheme='daylight';
      window.__emitState();
    });
    await page.waitForFunction(()=>document.documentElement.dataset.lingerTheme==='daylight');
    const currentIcon=trigger+' > .linger-client-picker__logo';
    assert.ok(await page.$eval(currentIcon,n=>n.style.getPropertyValue('--client-icon').includes('openai.svg')));
    await page.click(trigger);
    await page.waitForSelector(popup);
    await page.$eval(popup,async n=>Promise.all(n.getAnimations().map(a=>a.finished)));
    const placement=await page.evaluate(()=>({anchor:document.querySelector('.linger-client-picker__trigger').getBoundingClientRect().left,
      popup:document.querySelector('.linger-client-picker__dropdown').getBoundingClientRect().left}));
    assert.ok(Math.abs(placement.anchor-placement.popup)<1,'Menu aligns with the client selector on the left');
    await page.waitForFunction(()=>Array.from(document.querySelectorAll('.linger-client-picker__mark')).every(n=>n.textContent===''));
    assert.equal(await page.$$eval(popup+' [role="option"]',a=>a.length),8);
    assert.equal(await page.$eval('[data-value="chatgpt"]',n=>n.getAttribute('aria-selected')),'true');
    assert.equal(await page.$eval('[data-value="kiro-ide"]',n=>n.disabled),true);
    assert.equal(await page.evaluate(()=>document.activeElement.dataset.value),'chatgpt');
    const displayedCounts=()=>page.$$eval(popup+' [role="option"]:not([disabled])',rows=>Object.fromEntries(rows.map(n=>[n.dataset.value,n.querySelector('.linger-client-picker__count').textContent])));
    assert.deepEqual(await displayedCounts(),Object.fromEntries(Object.entries(waitingFixture.expected).map(([k,v])=>[k,'待回复 '+v])));
    assert.equal(await page.$(popup+' [disabled] .linger-client-picker__count'),null);
    await page.evaluate(()=>{
      const state=window.__responses.get_state;
      state.waitSnapshot.sessionRuntimeStatuses['chatgpt-waitingUser']={status:'replying'};
      state.waitSnapshot.sessionRuntimeStatuses['mcp-fixture-chatgpt']={status:'replying'};
      window.__emitState();
    });
    await page.waitForFunction(()=>document.querySelector('[data-value="chatgpt"] .linger-client-picker__count')?.textContent==='待回复 0');
    assert.equal(await page.$eval('[data-value="chatgpt"] .linger-client-picker__count',n=>n.hidden),true,'Zero waits are hidden');
    assert.equal(await page.evaluate(()=>document.activeElement.dataset.value),'chatgpt','Status updates preserve keyboard focus');
    await page.evaluate(statuses=>{window.__responses.get_state.waitSnapshot.sessionRuntimeStatuses=statuses;window.__emitState();},waitingFixture.statuses);
    await page.waitForFunction(()=>document.querySelector('[data-value="chatgpt"] .linger-client-picker__count')?.textContent==='待回复 2');
    assert.equal(await page.$eval('[data-value="chatgpt"] .linger-client-picker__count',n=>n.hidden),false,'New waits reveal the count');
    await page.keyboard.press('ArrowRight');
    assert.equal(await page.evaluate(()=>document.activeElement.dataset.value),'cursor');
    await page.keyboard.press('Home');
    assert.equal(await page.evaluate(()=>document.activeElement.dataset.value),'chatgpt');
    await page.keyboard.press('End');
    assert.equal(await page.evaluate(()=>document.activeElement.dataset.value),'kiro');
    await page.keyboard.press('Escape');
    assert.equal(await page.$(popup),null);
    assert.equal(await page.$eval(trigger,n=>n===document.activeElement),true);
    await page.click(trigger);
    await page.$eval(popup,async n=>Promise.all(n.getAnimations().map(a=>a.finished)));
    await page.screenshot({path:path.join(out,'desktop-light.png'),captureBeyondViewport:false});
    const clip=await page.$eval(popup,n=>{const r=n.getBoundingClientRect();return {x:r.x,y:r.y,width:r.width,height:r.height};});
    const titleClip={x:clip.x-8,y:0,width:clip.width+16,height:clip.y+clip.height+8};
    await page.screenshot({path:path.join(out,'picker-light.png'),clip,captureBeyondViewport:false});
    await page.screenshot({path:path.join(out,'titlebar-picker-light.png'),clip:titleClip,captureBeyondViewport:false});
    await page.evaluate(async () => {
      const theme=await import('/assets/colorTheme-CIeXqpaX.js');
      theme.n('cyberpunk');
      // AppShell scopes its selected theme with inline tokens; mirror the fixture theme there too.
      const tokens=theme.r('cyberpunk');
      for(const el of document.querySelectorAll('#app [style]')) {
        if(el.style.getPropertyValue('--linger-ui-bg')) for(const [key,value] of Object.entries(tokens)) el.style.setProperty(key,value);
      }
    });
    assert.equal(await page.$eval(popup,n=>getComputedStyle(n).backgroundColor),'rgb(28, 31, 34)');
    await page.screenshot({path:path.join(out,'picker-dark.png'),clip,captureBeyondViewport:false});
    await page.screenshot({path:path.join(out,'titlebar-picker-dark.png'),clip:titleClip,captureBeyondViewport:false});
    assert.deepEqual([...icons].sort(),['antigravity-color.svg','claude-color.svg','cursor.svg','grok.svg','kiro-color.svg','openai.svg']);
    // Cross-client unread badges on trigger and cards, live in-place updates, and click-to-open latest unread.
    assert.equal(await page.$(trigger+' .linger-client-picker__trigger-unread'),null,'No trigger unread badge when unread set is empty');
    assert.equal(await page.$eval( popup+' .linger-client-picker__heading > span',n=>n.textContent),'最近使用的客户端优先显示');
    await page.evaluate(()=>{
      window.__emitReply({sessionId:'cursor-waitingUser',messageId:'m-cur-1'});
      window.__emitReply({sessionId:'mcp-fixture-cursor',messageId:'m-cur-2'});
      window.__emitReply({sessionId:'claude-waitingUser',messageId:'m-cla-1'});
      window.__emitReply({sessionId:'chatgpt-waitingUser',messageId:'m-cgp-1'});
    });
    await page.waitForFunction(()=>document.querySelector('[data-value="cursor"] .linger-client-picker__unread-text')?.textContent==='未读 2');
    assert.equal(await page.$eval(trigger+' .linger-client-picker__trigger-unread-count',n=>n.textContent),'3','Trigger counts unread in other clients only (2 cursor + 1 claude)');
    assert.ok((await page.$eval(trigger,n=>n.getAttribute('aria-label'))).includes('其他客户端有 3 条未读回复'));
    assert.equal(await page.$eval(popup+' .linger-client-picker__heading > span',n=>n.textContent),'3 个客户端有新回复');
    assert.equal(await page.$eval('[data-value="cursor"] .linger-client-picker__latest',n=>n.textContent),'最新：Cursor 最新回复');
    assert.equal(await page.$eval('[data-value="claude"] .linger-client-picker__unread-text',n=>n.textContent),'未读 1');
    assert.equal(await page.$eval('[data-value="claude"] .linger-client-picker__latest',n=>n.textContent),'最新：Claude 架构审查');
    assert.equal(await page.$eval('[data-value="grok"] .linger-client-picker__unread',n=>n.hidden),true,'Zero unread badge stays hidden');
    assert.equal(await page.$eval('[data-value="grok"] .linger-client-picker__latest',n=>n.hidden),true,'Zero unread latest line stays hidden');
    // Opening the newest unread selects its actual runtime-status list.
    await page.click('[data-value="cursor"]');
    await page.waitForFunction(()=>localStorage.getItem('linger:client-engine')==='cursor');
    assert.equal(await page.evaluate(()=>localStorage.getItem('linger.sidebar.statusFilter.v1')),'waitingUser','Opened unread session lands on its actual state');
    assert.equal(await page.evaluate(()=>window.__activeSessionId),'mcp-fixture-cursor','Latest unread session is activated');
    assert.deepEqual(await page.$$eval('.linger-ui-sidebar__list [data-session-id]',a=>a.map(n=>n.getAttribute('data-session-id'))),['mcp-fixture-cursor','cursor-waitingUser'],'Opened and remaining unread sessions stay visible in the waiting list');
    assert.equal(await page.$eval(trigger+' .linger-client-picker__trigger-unread-count',n=>n.textContent),'2','Other-client unread now counts chatgpt (1) + claude (1)');
    // Reset recency to ['chatgpt'] so the existing recency assertions below start from the same baseline, then click claude (1 unread).
    await page.evaluate(()=>localStorage.setItem('linger:client-engine-recents:v1',JSON.stringify(['chatgpt'])));
    await page.click(trigger);
    await page.waitForSelector(popup);
    await page.click('[data-value="claude"]');
    await page.waitForFunction(()=>localStorage.getItem('linger:client-engine')==='claude');
    assert.equal(await page.evaluate(()=>window.__activeSessionId),'claude-waitingUser','Single unread session is activated');
    assert.equal(await page.evaluate(()=>localStorage.getItem('linger.sidebar.statusFilter.v1')),'waitingUser','Last unread session transitions to its runtime status filter');
    await page.waitForFunction(()=>document.querySelector('.linger-client-picker__trigger').textContent.includes('Claude'));
    assert.equal(await page.evaluate(()=>localStorage.getItem('linger:client-engine')),'claude');
    const recentKey='linger:client-engine-recents:v1';
    let recent=['claude','chatgpt'];
    assert.deepEqual(await page.evaluate(key=>JSON.parse(localStorage.getItem(key)),recentKey),recent);
    for(const [value,file,color] of [['cursor','cursor',false],['grok','grok',false],['grok-bot','grok',false],['chatgpt','openai',false],['claude','claude-color',true],['antigravity','antigravity-color',true],['kiro','kiro-color',true]]) {
      if(!await page.$(popup)) await page.click(trigger);
      await page.click('[data-value="'+value+'"]');
      await page.waitForFunction(({selector,file,color,value})=>{
        const n=document.querySelector(selector);
        return localStorage.getItem('linger:client-engine')===value && n.style.getPropertyValue('--client-icon').includes('/'+file+'.svg') && n.classList.contains(color?'is-color':'is-mono');
      },{}, {selector:currentIcon,file,color,value});
      recent=[value,...recent.filter(v=>v!==value)];
      assert.deepEqual(await page.evaluate(key=>JSON.parse(localStorage.getItem(key)),recentKey),recent);
    }
    const order=()=>page.$$eval(popup+' [data-value]',a=>a.map(n=>n.dataset.value));
    await page.click(trigger);
    assert.deepEqual(await order(),[...recent,'kiro-ide'],'Recent clients cross vendor groups; unavailable client last');
    await page.click('[data-value="kiro"]');
    assert.deepEqual(await page.evaluate(key=>JSON.parse(localStorage.getItem(key)),recentKey),recent,'No duplicate on reselect');
    await page.reload({waitUntil:'networkidle2'});
    await page.waitForSelector(currentIcon);
    assert.ok(await page.$eval(currentIcon,n=>n.style.getPropertyValue('--client-icon').includes('kiro-color.svg')));
    await page.click(trigger);
    assert.deepEqual(await order(),[...recent,'kiro-ide'],'Recency survives a page reload');
    await page.$eval(popup,async n=>Promise.all(n.getAnimations().map(a=>a.finished)));
    await page.screenshot({path:path.join(out,'desktop-recent.png'),clip:titleClip,captureBeyondViewport:false});
    await page.keyboard.press('Escape');
    await page.evaluate(key=>localStorage.setItem(key,'{invalid'),recentKey);
    await page.click(trigger);
    assert.equal((await order())[0],'kiro','Invalid history falls back to current client');
    await page.keyboard.press('Escape');
    // Constrained-window placement, scrollability, and keyboard dismissal.
    for (const size of [{width:640,height:360},{width:320,height:480}]) {
      await page.setViewport(size);
      await page.evaluate(()=>new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r))));
      await page.evaluate(async () => {
        const {lingerOpenClientEnginePicker}=await import('/assets/linger-client-picker.js');
        const anchor=document.querySelector('.linger-client-picker__trigger');
        const groups=[{vendor:'fixture',label:'Fixture',items:Array.from({length:12},(_,i)=>({value:'client-'+i,label:'Client '+i,kind:'CLI'}))}];
        lingerOpenClientEnginePicker(anchor,{groups,value:'client-11'});
      });
      const bounds=await page.$eval(popup,n=>{const r=n.getBoundingClientRect(),l=n.querySelector('.linger-client-picker__list');return {left:r.left,right:r.right,top:r.top,bottom:r.bottom,scroll:l.scrollHeight>l.clientHeight};});
      assert.ok(bounds.left>=0 && bounds.right<=size.width && bounds.top>=0 && bounds.bottom<=size.height,JSON.stringify(bounds));
      assert.equal(bounds.scroll,true);
      await page.keyboard.press('Tab');
      assert.equal(await page.$eval('.linger-client-picker__manage', n => n === document.activeElement), true);
      await page.keyboard.press('Tab');
      assert.equal(await page.$(popup),null);
    }
    await page.setViewport({width:1280,height:820});
    await page.evaluate(async groups => {
      const state = window.__responses.get_state;
      state.sessions.push(
        { id:'kiro-cli-proof', platform:'kiro', title:'CLI history', messages:[], lastTs:5000 },
        { id:'kiro-ide-sess_8ad261f8-3bdd-4f9d-8cfc-4e86e14f606f', platform:'kiro-ide',
          title:'IDE history', messages:[], lastTs:6000 },
      );
      window.__responses.get_state.sessionClients = groups;
      window.__emitState();
      await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
      window.__emitReply({sessionId:'kiro-cli-proof', messageId:'proof-cli'});
      window.__emitReply({sessionId:'kiro-ide-sess_8ad261f8-3bdd-4f9d-8cfc-4e86e14f606f', messageId:'proof-ide'});
    }, require('./fixtures/session-client-catalog.cjs')());
    await page.waitForFunction(() => document.querySelector('.linger-client-picker__trigger .base-select__label')?.textContent === 'Kiro');
    await page.click(trigger);
    assert.equal(await page.$$eval(popup+' [role="option"]', nodes => nodes.length), 7);
    assert.equal(await page.$(popup+' [data-value="kiro-ide"]'), null);
    assert.equal(await page.$eval(popup+' [data-value="chatgpt"] .linger-client-picker__name', n => n.textContent), 'ChatGPT');
    assert.equal(await page.$(popup+' [data-value="codex"]'), null);
    await page.waitForFunction(() =>
      document.querySelector('[data-value="kiro"] .linger-client-picker__unread-text')?.textContent === '未读 2');
    await page.keyboard.press('Escape');
    assert.deepEqual(errors,[]);
    console.log('Client picker passed: recent ordering/persistence/deduplication/invalid storage, shipped UI, 8 clients, 6 local SVGs, title bar icon updates for all 7 available clients, disabled placeholder, keyboard navigation, switch persistence, focus return, constrained window bounds and scrolling. Screenshots: '+out);
  } finally {
    if(browser) await browser.close();
    await new Promise(r=>server.close(r));
  }
})().catch(e=>{console.error(e);process.exitCode=1;});
