// Mobile card picker with physical touch input; separate browser, no native WebView.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path');
const cp=require('node:child_process');
const spawn=cp.spawn;
cp.spawn=(program,args,options)=>spawn(program,args,{...options,windowsHide:true});
require('node:module').syncBuiltinESMExports();
const {once}=require('node:events');
const runtime=require('./decision-test-runtime.cjs');
const puppeteer=runtime.puppeteer();
const out=path.resolve(__dirname,'../.linger-recon/client-picker-design');
(async()=>{
  fs.mkdirSync(out,{recursive:true});
  const mock=spawn(process.execPath,[path.join(__dirname,'mobile-ui-mock.cjs')],{env:{...process.env,LINGER_MOBILE_MOCK_PORT:'0'},windowsHide:true,stdio:['ignore','pipe','pipe']});
  let browser;
  try {
    const origin=await new Promise((resolve,reject)=>{
      let log='';const timer=setTimeout(()=>reject(Error(log||'Mock startup timeout')),10000);
      mock.on('error',reject);mock.stderr.on('data',b=>{log+=b;});
      mock.stdout.on('data',b=>{log+=b;const match=log.match(/http:\/\/127\.0\.0\.1:\d+/);if(match){clearTimeout(timer);resolve(match[0]);}});
    });
    browser=await puppeteer.launch({executablePath:runtime.browserPath(),headless:true,args:['--no-first-run','--disable-gpu']});
    const page=await browser.newPage(), errors=[],iconRequests=[];
    page.on('pageerror',e=>errors.push(e.message));
    page.on('request',r=>{if(r.url().includes('/assets/client-icons/'))iconRequests.push(r.url());});
    await page.setViewport({width:390,height:844,isMobile:true,hasTouch:true,deviceScaleFactor:2});
    await page.goto(origin+'/#k=mock',{waitUntil:'networkidle2'});
    await page.waitForSelector('#engine-filter [data-engine]');
    for(const width of [320,390,430,844]) {
      await page.setViewport({width,height:844,isMobile:true,hasTouch:true,deviceScaleFactor:2});
      const layout=await page.evaluate(()=>{
        const box=selector=>document.querySelector(selector).getBoundingClientRect().toJSON();
        const trigger=document.getElementById('engine-more'),r=trigger.getBoundingClientRect();
        const hit=document.elementFromPoint(r.x+r.width/2,r.y+r.height/2);
        return {logo:box('#list-topbar .brand-icon, #list-topbar .brand'),trigger:r.toJSON(),tools:box('#list-topbar .topbar-right'),
          inHeader:!!trigger.closest('#list-topbar .list-brand-context'),reachable:hit===trigger||trigger.contains(hit),
          clients:document.querySelectorAll('#engine-filter [data-engine]').length,pageWidth:document.documentElement.scrollWidth};
      });
      assert.ok(layout.inHeader&&layout.clients===1&&layout.reachable,'One current-client trigger sits by the mobile brand');
      assert.ok(layout.logo.right<=layout.trigger.left&&layout.logo.top<layout.trigger.bottom&&layout.trigger.top<layout.logo.bottom,JSON.stringify(layout));
      assert.ok(layout.trigger.height>=44&&layout.trigger.width>=44&&layout.trigger.right<=layout.tools.left&&layout.pageWidth<=width,JSON.stringify({width,layout}));
      await page.screenshot({path:path.join(out,'mobile-header-'+width+'.png'),captureBeyondViewport:false});
    }
    await page.setViewport({width:390,height:844,isMobile:true,hasTouch:true,deviceScaleFactor:2});
    const fixture=require('./fixtures/client-waiting-counts.cjs');
    const waiting=await page.evaluate(({sessions,statuses})=>lingerMobileEngineWaitingCounts(sessions,statuses),fixture);
    assert.deepEqual(waiting,fixture.expected,'Phone counts waiting sessions across all clients, excluding replies/idle/deleted');
    const parsed=await page.evaluate(()=>({
      invalid:lingerMobileParseRecentEngines('{broken'),
      filtered:lingerMobileParseRecentEngines('["claude","kiro-ide","unknown","claude","grok",null]'),
    }));
    assert.deepEqual(parsed,{invalid:[],filtered:['claude','grok']});
    const menu='#engine-more-menu',open=()=>page.$eval(menu,n=>!n.hidden);
    const tap=async selector=>{
      const point=await page.$eval(selector,n=>{const r=n.getBoundingClientRect();const hit=document.elementFromPoint(r.x+r.width/2,r.y+r.height/2);return {x:r.x+r.width/2,y:r.y+r.height/2,reachable:hit===n||n.contains(hit),hit:hit?.id||hit?.className};});
      assert.ok(point.reachable,selector+' is reachable: '+JSON.stringify(point));await page.touchscreen.tap(point.x,point.y);
    };
    await tap('#engine-more');assert.equal(await open(),true);
    assert.equal(await page.$$eval(menu+' .engine-more-item',a=>a.length),8);
    assert.equal(await page.$eval(menu+' [data-engine="kiro-ide"]',n=>n.disabled),true);
    assert.equal(await page.$eval(menu+' [aria-checked="true"]',n=>n.dataset.engine),'cursor');
    assert.equal(await page.$$eval('#engine-filter [data-engine] .client-icon',a=>a.length),1);
    const waitingSelector=menu+' [data-engine="cursor"] .engine-more-count';
    assert.equal(await page.$eval(waitingSelector,n=>n.textContent),'待回复 1','Replying session excluded');
    assert.equal(await page.$eval(menu+' [data-engine="chatgpt"] .engine-more-count',n=>n.hidden),true,'Zero waits are hidden');
    await page.evaluate(()=>fetch('/mock/turn',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({sessionId:'s2'})}));
    await page.waitForFunction(selector=>document.querySelector(selector)?.textContent==='待回复 2',{},waitingSelector);
    assert.equal(await open(),true,'Incoming frames update an open menu');
    await page.evaluate(()=>Promise.all(['s1','s2'].map(sessionId=>fetch('/api/reply',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({sessionId,text:'fixture reply'})}))));
    await page.waitForFunction(selector=>document.querySelector(selector)?.hidden===true,{},waitingSelector);
    await page.evaluate(()=>fetch('/mock/reset',{method:'POST'}));
    await page.waitForFunction(selector=>document.querySelector(selector)?.textContent==='待回复 1',{},waitingSelector);
    assert.equal(await page.$eval(waitingSelector,n=>n.hidden),false,'New waits reveal the count');
    await new Promise(r=>setTimeout(r,350)); // Let the browser's native touch highlight finish.
    await page.screenshot({path:path.join(out,'mobile-dark.png'),captureBeyondViewport:false});
    await page.evaluate(()=>lingerMobileApplyTheme('light'));
    const detailSizes = await page.$$eval(menu + ' :is(.engine-more-meta,.engine-more-count,.engine-more-state)', nodes =>
      nodes.filter(node => node.textContent && node.getBoundingClientRect().height)
        .map(node => parseFloat(getComputedStyle(node).fontSize)));
    assert.ok(detailSizes.length >= 8 && detailSizes.every(size => size >= 12), 'Visible client details use at least 12px text');
    await page.screenshot({path:path.join(out,'mobile-light.png'),captureBeyondViewport:false});
    assert.equal(await page.$$eval('symbol[id^="client-icon-"]',a=>a.length),6,'All six SVGs embedded');
    assert.equal(await page.$$eval(menu+' .client-icon use',a=>a.filter(n=>document.querySelector(n.getAttribute('href'))).length),8,'All eight cards resolve a local SVG symbol');
    assert.deepEqual(iconRequests,[],'Phone icons need no new relay routes or network requests');
    await page.$eval(menu+' [data-engine="kiro-ide"]',n=>n.click());
    assert.equal(await page.$eval('#engine-filter .on',n=>n.dataset.engine),'cursor');
    // Cross-client unread summary, header unread badge, card unread + latest title, and tap-to-open latest unread.
    const unreadCheck=await page.evaluate(({sessions,statuses})=>{
      const rows=sessions.map((s,i)=>({...s,lastTs:(i+1)*100}));
      const summary=lingerMobileEngineUnreadSummary(rows,statuses,['cursor-waitingUser','mcp-fixture-cursor','claude-waitingUser','deleted-session']);
      return {
        cursor:summary.cursor,
        claude:summary.claude,
        chatgpt:summary.chatgpt,
        othersFromCursor:lingerMobileEngineUnreadOthers(summary,'cursor'),
        othersFromChatgpt:lingerMobileEngineUnreadOthers(summary,'chatgpt'),
      };
    },fixture);
    assert.deepEqual(unreadCheck,{
      cursor:{count:2,latestId:'mcp-fixture-cursor',latestTitle:'mcp-fixture-cursor'},
      claude:{count:1,latestId:'claude-waitingUser',latestTitle:'claude-waitingUser'},
      chatgpt:{count:0,latestId:'',latestTitle:''},
      othersFromCursor:1,
      othersFromChatgpt:3,
    },'Mobile unread summary counts per client and picks latest unread session');
    assert.equal(await page.$('#engine-more .engine-unread-badge'),null,'Current client unread is not duplicated on the client trigger');
    assert.equal(await page.$eval(menu+' .engine-more-heading > div > span',n=>n.textContent),'1 个客户端有新回复');
    assert.equal(await page.$eval(menu+' [data-engine="cursor"] .engine-more-unread-text',n=>n.textContent),'未读 1');
    assert.equal(await page.$eval(menu+' [data-engine="cursor"] .engine-more-destination',n=>n.textContent),'打开 · 重构订单模块');
    assert.equal(await page.$eval(menu+' [data-engine="chatgpt"] .engine-more-unread',n=>n.hidden),true);
    assert.equal(await page.$eval(menu+' [data-engine="chatgpt"] .engine-more-destination',n=>n.textContent),'查看会话列表');
    await tap(menu+' [data-engine="grok"]');
    await page.waitForSelector('#engine-more .engine-unread-dot');
    assert.equal(await page.$('#engine-more .engine-unread-count'),null,'Other-client unread uses a dot without a second numeric badge');
    assert.equal(await page.$('#engine-more .engine-waiting-badge'),null,'Waiting count remains in the status filter and client cards');
    assert.ok((await page.$eval('#engine-more',n=>n.getAttribute('aria-label'))).includes('其他客户端有 1 条未读回复'));
    await tap('#engine-more');
    await tap(menu+' [data-engine="cursor"]');
    await page.waitForFunction(()=>!document.getElementById('chat-screen').hidden);
    assert.equal(await page.$eval('#chat-title',n=>n.textContent),'重构订单模块');
    const getPref=key=>page.evaluate(k=>{for(let i=0;i<localStorage.length;i++){const name=localStorage.key(i);if(name===k||name.endsWith('.'+k))return localStorage.getItem(name);}return null;},key);
    assert.equal(await getPref('linger.mobile.statusFilter.v1'),'waitingUser','Opening the last unread session transitions to its runtime status filter');
    await tap('#back-btn');
    await page.waitForFunction(()=>!document.getElementById('list-screen').hidden);
    assert.equal(await page.$('#engine-more .engine-unread-badge'),null,'Unread badge clears after reading the session');
    let recent=['cursor'];
    for(const value of ['grok','grok-bot','antigravity','chatgpt','claude','kiro','cursor']) {
      await tap('#engine-more');await tap(menu+' [data-engine="'+value+'"]');
      await page.waitForFunction(value=>document.querySelector('#engine-filter .on')?.dataset.engine===value,{},value);
      assert.equal(await open(),false);
      assert.equal(await getPref('linger.mobile.clientEngine.v1'),value);
      assert.ok(await page.$('#engine-filter .on .client-icon'));
      if(await page.$eval('#chat-screen',n=>!n.hidden)) {
        await tap('#back-btn');
        await page.waitForFunction(()=>!document.getElementById('list-screen').hidden);
      }
      assert.equal(await page.evaluate(()=>document.activeElement.id),'engine-more','Selection returns focus to the header trigger');
      recent=[value,...recent.filter(v=>v!==value)];
      assert.deepEqual(JSON.parse(await getPref('linger.mobile.clientEngineRecents.v1')),recent);
    }
    await tap('#engine-more');await tap(menu+' [data-engine="chatgpt"]');
    recent=['chatgpt',...recent.filter(v=>v!=='chatgpt')];
    await tap('#engine-more');
    const order=()=>page.$$eval(menu+' [data-engine]',a=>a.map(n=>n.dataset.engine));
    assert.deepEqual(await order(),[...recent,'kiro-ide'],'Most recent client first; disabled entry last');
    await new Promise(r=>setTimeout(r,350));
    await page.screenshot({path:path.join(out,'mobile-recent-light.png'),captureBeyondViewport:false});
    await tap(menu+' [data-engine="chatgpt"]');
    assert.deepEqual(JSON.parse(await getPref('linger.mobile.clientEngineRecents.v1')),recent,'Reselecting current client does not duplicate it');
    await page.reload({waitUntil:'networkidle2'});
    await page.waitForSelector('#engine-filter [data-engine]');
    if(await page.$eval('#chat-screen',n=>!n.hidden))await tap('#back-btn');
    await tap('#engine-more');
    assert.deepEqual(await order(),[...recent,'kiro-ide'],'Recent order survives reload and automatic busy-client selection');
    await tap('#engine-more-close');
    for(const size of [{width:320,height:568},{width:844,height:390}]) {
      await page.setViewport({...size,isMobile:true,hasTouch:true});
      await page.evaluate(()=>new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r))));
      await tap('#engine-more');
      const box=await page.$eval(menu,n=>{const r=n.getBoundingClientRect(),g=n.querySelector('.engine-more-grid');return {left:r.left,right:r.right,top:r.top,bottom:r.bottom,scroll:g.scrollHeight>g.clientHeight};});
      assert.ok(box.left>=0&&box.right<=size.width&&box.top>=0&&box.bottom<=size.height,JSON.stringify(box));
      if(size.height===390)assert.equal(box.scroll,true);
      await page.$eval(menu+' [data-engine="kiro"]',n=>n.scrollIntoView({block:'nearest'}));
      await tap(menu+' [data-engine="kiro"]');assert.equal(await open(),false);
      await tap('#engine-more');await tap('#engine-more-close');assert.equal(await open(),false);
    }
    await tap('#engine-more');
    await page.setViewport({width:320,height:568,isMobile:true,hasTouch:true});
    await page.evaluate(()=>new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r))));
    assert.equal(await open(),true,'Rotation keeps the menu open');
    const rotated=await page.$eval(menu,n=>n.getBoundingClientRect().bottom);
    assert.ok(rotated<=568,'Open menu repositions after rotation');
    const columns = () => page.$eval(menu + ' .engine-more-grid', grid =>
      getComputedStyle(grid).gridTemplateColumns.trim().split(/\s+/).length);
    assert.equal(await columns(), 2, 'Standard-sized text fits a compact two-column picker');
    await page.evaluate(() => { document.documentElement.style.fontSize = '200%'; });
    assert.equal(await columns(), 1, 'Text zoom switches to one column');
    const enlarged = await page.$eval(menu, panel => {
      const grid = panel.querySelector('.engine-more-grid');
      const fits = [...grid.querySelectorAll('.engine-more-item')].every(card => {
        const text = card.querySelector('.engine-more-text').getBoundingClientRect();
        const bounds = card.getBoundingClientRect();
        return text.left >= bounds.left && text.right <= bounds.right + 1
          && text.top >= bounds.top && text.bottom <= bounds.bottom + 1;
      });
      return { fits, hasHorizontalScroll: grid.scrollWidth > grid.clientWidth,
        canScroll: grid.scrollHeight > grid.clientHeight };
    });
    assert.deepEqual(enlarged, { fits: true, hasHorizontalScroll: false, canScroll: true });
    await page.$eval(menu + ' [data-engine="kiro"]', item => item.scrollIntoView({ block: 'nearest' }));
    await tap(menu + ' [data-engine="kiro"]');
    assert.equal(await open(), false, 'Touch can select the last enabled client at large text size');
    await page.evaluate(() => { document.documentElement.style.removeProperty('font-size'); });
    await tap('#engine-more');
    await page.keyboard.press('Escape');assert.equal(await open(),false);
    const groups = require('./fixtures/session-client-catalog.cjs')();
    Object.assign(groups.find(group=>group.id==='kiro'), {
      defaultEngine:'kiro-ide', defaultVariant:'kiro-desktop', defaultKind:'desktop',
    });
    await page.evaluate(groups=>fetch('/mock/session-clients',{method:'POST',body:JSON.stringify(groups)}), groups);
    await page.waitForFunction(()=>lingerMobileEngineOptions().find(option=>option.value==='kiro')?.label==='Kiro');
    await tap('#engine-more');
    assert.equal(await page.$$eval(menu+' .engine-more-item', nodes=>nodes.length),7);
    assert.equal(await page.$(menu+' [data-engine="kiro-ide"]'),null);
    assert.equal(await page.$(menu+' [data-engine="codex"]'),null);
    assert.equal(await page.evaluate(()=>lingerMobileEngineForCreation('chatgpt')),'chatgpt');
    assert.deepEqual(await page.evaluate(()=>{
      const cli={id:'kiro-cli-proof',platform:'kiro',lastTs:1};
      const ide={id:'kiro-ide-proof',platform:'kiro-ide',lastTs:2};
      const rows=[cli,ide];
      return {
        create:lingerMobileEngineForCreation('kiro'),
        grouped:lingerMobileSessionsForEngine(rows,'kiro').map(row=>row.id),
        unread:lingerMobileEngineUnreadSummary(rows,{},rows.map(row=>row.id)).kiro.count,
        cliMatchesIde:lingerMobileSessionMatchesConcreteEngine(ide,'kiro'),
      };
    }),{create:'kiro-ide',grouped:['kiro-cli-proof','kiro-ide-proof'],unread:2,cliMatchesIde:false});
    await page.keyboard.press('Escape');
    assert.deepEqual(errors,[]);
    console.log('Mobile client picker passed: legacy host compatibility, shared host catalog, badges, recency, touch, rotation and text zoom. Screenshots: '+out);
  } finally {
    try { if(browser)await browser.close(); }
    finally {
      if(mock.pid && mock.exitCode===null && mock.signalCode===null) {
        const exited=once(mock,'exit');
        mock.kill();
        await exited;
      }
    }
  }
})().catch(e=>{console.error(e);process.exitCode=1;});
