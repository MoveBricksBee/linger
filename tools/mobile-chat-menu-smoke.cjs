// Real phone resources in an isolated browser: all menu rows must share layout and states.
'use strict';
const assert = require('node:assert/strict'), fs = require('node:fs'), path = require('node:path');
const http = require('node:http'), {pathToFileURL} = require('node:url');
const cp = require('node:child_process'), spawn = cp.spawn;
cp.spawn = (command, args, options) => spawn(command, args, {...options, windowsHide:true});
require('node:module').syncBuiltinESMExports();
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const sid = 'chatgpt-menu-fixture', streams = new Set(), errors = [];
const out = process.env.LINGER_CHAT_MENU_SCREENSHOTS || path.resolve(__dirname, '../output/chat-menu-unified');
let files, browser, automationMode = 'off';
function frame(view = null) {
  const session = {id:sid, platform:'chatgpt', title:'会话操作菜单', messages:[], lastTs:1,
    sessionAutonomyMode:automationMode==='goal'?'unattended':automationMode==='reply'?'auto_reply':'off'};
  return {sessions:[session], viewSessionId:view, activeSession:view?session:null, bridgeConnected:true, chatgptPortUp:true,
    waitSnapshot:{pendingWaits:[], sessionRuntimeStatuses:{[sid]:{status:'waitingUser', since:1}}},
    busyAuto:{sessions:automationMode==='reply'?{[sid]:{enabled:true,minutes:0,untilMs:0,note:'fixture'}}:{}, sent:{}, pending:[], draftSessionIds:[]}, composerLive:{}, ts:Date.now()};
}
const server = http.createServer(async (req, res) => {
  const url = new URL(req.url, 'http://fixture'), route = url.pathname;
  const json = value => {res.setHeader('content-type', 'application/json'); res.end(JSON.stringify(value));};
  if (route === '/api/events') {
    res.writeHead(200, {'content-type':'text/event-stream'}); streams.add(res); res.on('close',()=>streams.delete(res));
    return res.write('event: state\ndata: '+JSON.stringify(frame())+'\n\n');
  }
  let raw=''; for await (const chunk of req) raw+=chunk;
  const body=raw?JSON.parse(raw):{};
  if (route === '/api/connection') return json({ok:true, workspaceId:'menu-fixture', userId:null, generation:1, capabilities:['workspace-guard-v1']});
  if (route === '/api/state') return json(frame(url.searchParams.get('view')));
  if (route === '/api/view') return json({ok:true, frame:frame(body.sessionId)});
  if (route === '/api/instructions') return json({inventoryRevision:'fixture', resources:[], coverage:{gaps:[]}});
  if (route === '/api/session-autonomy') return json({available:true, concurrency:2, goals:[]});
  if (route === '/api/mirror/subscribe' || route === '/api/mirror/get') return json({ok:true, composerId:sid, steps:[], order:[], totalSteps:0, sourceGeneration:'menu-source'});
  if (route === '/api/mirror/archive' && body.kind === 'native') return json({steps:[], cursor:1, totalSteps:0, sourceGeneration:'menu-source', reset:!body.since});
  if (route.startsWith('/api/')) return json({ok:true, commands:[], models:[], steps:[], order:[]});
  const file = files.get(route==='/'?'/index.html':route);
  if (!file) {res.statusCode=404; return res.end();}
  res.setHeader('content-type',file.endsWith('.js')?'text/javascript':file.endsWith('.css')?'text/css':file.endsWith('.woff2')?'font/woff2':file.endsWith('.png')?'image/png':'text/html');
  res.end(fs.readFileSync(file));
});
(async () => {
  files = (await import(pathToFileURL(path.resolve(__dirname,'../relay/phone-shell.mjs')).href)).phoneSourceFiles();
  if (process.env.LINGER_CHAT_MENU_CANDIDATE) for (const name of ['app.js','app.css','index.html','automation.js','automation.css','instructions.js','instructions.css']) {
    files.set('/'+name,path.join(process.env.LINGER_CHAT_MENU_CANDIDATE,'public-candidate-'+name));
  }
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve)); fs.mkdirSync(out,{recursive:true});
  browser = await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true});
  const page = await browser.newPage(); page.setDefaultTimeout(10000); page.on('pageerror',error=>errors.push(error.message));
  const publicOrigin=process.env.LINGER_CHAT_MENU_PUBLIC_ORIGIN;
  if(publicOrigin) {
    // Use real public assets with isolated API fixtures; never act on a real conversation.
    await page.setRequestInterception(true);
    page.on('request',async request=>{
      try {
        const url=new URL(request.url());
        if(url.origin!==new URL(publicOrigin).origin||!url.pathname.startsWith('/api/')) return request.continue();
        if(url.pathname==='/api/events') return request.respond({status:200,contentType:'text/event-stream',body:'event: state\ndata: '+JSON.stringify(frame())+'\n\n'});
        const response=await fetch('http://127.0.0.1:'+server.address().port+url.pathname+url.search,
          {method:request.method(),body:['GET','HEAD'].includes(request.method())?undefined:request.postData()});
        await request.respond({status:response.status,contentType:'application/json',body:await response.text()});
      }catch(error){errors.push(error.message);await request.abort().catch(()=>{});}
    });
  }
  await page.setViewport({width:390,height:844,isMobile:true,hasTouch:true});
  await page.evaluateOnNewDocument(()=>localStorage.setItem('linger.partition.'+JSON.stringify([location.origin,null,'menu-fixture'])+'.linger.mobile.clientEngine.v1','chatgpt'));
  await page.goto(publicOrigin?publicOrigin+'/phone/#k=fixture':'http://127.0.0.1:'+server.address().port+'/#k=fixture',{waitUntil:'networkidle2'});
  const tap = async selector => {
    const point = await page.$eval(selector,node=>{
      const r=node.getBoundingClientRect(),x=r.x+r.width/2,y=r.y+r.height/2,hit=document.elementFromPoint(x,y);
      return {x,y,reachable:hit===node||node.contains(hit)};
    });
    assert.ok(point.reachable, selector+' is touch reachable'); await page.touchscreen.tap(point.x,point.y);
  };
  await page.waitForSelector('.session-item[data-session-id="'+sid+'"]'); await tap('.session-item[data-session-id="'+sid+'"]');
  assert.equal(await page.$('#mirror-btn'),null,'Execution has no separate mirror entry');
  assert.equal(await page.$('#mirror-sheet'),null,'Execution stays in the conversation');
  if (!publicOrigin) {
    const legacyEntryHidden = await page.$eval('#chat-screen > .topbar', topbar => {
      const button = document.createElement('button');
      button.id = 'mirror-btn';
      button.className = 'text-btn chat-action-entry';
      button.textContent = '镜像';
      topbar.append(button);
      const hidden = getComputedStyle(button).display === 'none' && button.getClientRects().length === 0;
      button.remove();
      return hidden;
    });
    assert.equal(legacyEntryHidden,true,'A retained legacy header cannot show the retired entry with current CSS');
    const legacyPage = await browser.newPage();
    try {
      await legacyPage.setContent('<section id="chat-screen"><header class="topbar"><button id="mirror-btn" hidden>镜像</button></header></section>');
      await legacyPage.addScriptTag({path:files.get('/automation.js')});
      const remainedHidden = await legacyPage.$eval('#mirror-btn', button => {
        lingerInitChatActions({root:document.body,life:new AbortController()});
        button.hidden = false; // The old session renderer still owns this attribute.
        return button.isConnected && button.getClientRects().length === 0;
      });
      assert.equal(remainedHidden,true,'The current menu script suppresses an old mirror entry without current CSS');
    } finally {
      await legacyPage.close();
    }
  }
  assert.equal(await page.$('#chat-screen > .topbar > .chat-auto-entry'),null,'Automation is inside the menu only');
  for (const theme of ['light','dark']) for (const width of [320,390,430]) {
    await page.setViewport({width,height:844,isMobile:true,hasTouch:true});
    await page.evaluate(theme=>lingerMobileApplyTheme(theme),theme); await tap('.chat-more-entry');
    await page.evaluate(()=>document.activeElement.blur());
    await page.$eval('#chat-actions-menu',async n=>Promise.all(n.getAnimations({subtree:true}).map(a=>a.finished.catch(()=>{}))));
    const layout = await page.evaluate(()=>{
      const menu=document.querySelector('#chat-actions-menu'),rect=menu.getBoundingClientRect();
      const rows=[...menu.querySelectorAll(':scope > button:not([hidden])')].map(n=>{
        const s=getComputedStyle(n),r=n.getBoundingClientRect();
        const child=c=>{const x=n.querySelector(c),r=x.getBoundingClientRect(),s=getComputedStyle(x);return {left:r.left,top:r.y-n.getBoundingClientRect().y,width:r.width,height:r.height,font:s.fontSize,weight:s.fontWeight};};
        return {height:r.height,width:r.width,display:s.display,padding:s.padding,radius:s.borderRadius,background:s.backgroundColor,
          icon:child('.chat-action-icon'),label:child('.chat-action-label'),hint:child('.chat-action-hint'),arrow:child('.chat-action-arrow'),
          name:document.getElementById(n.getAttribute('aria-labelledby'))?.textContent};
      });
      return {rows,left:rect.left,right:rect.right,full:document.documentElement.scrollWidth};
    });
    assert.equal(layout.rows.length,2); assert.deepEqual(layout.rows.map(r=>r.name),['自动执行','Skills / Rules']);
    const [a,...others]=layout.rows; for (const b of others) assert.deepEqual({...a,name:''},{...b,name:''},'Same geometry, typography and surface: '+width+' '+theme);
    assert.equal(a.display,'grid'); assert.ok(a.height>=64 && layout.left>=0 && layout.right<=width && layout.full<=width);
    if (width===390) {
      await new Promise(resolve=>setTimeout(resolve,180));
      await page.screenshot({path:path.join(out,theme+'.png')});
    }
    await page.keyboard.press('Escape'); assert.equal(await page.$eval('#chat-actions-menu',n=>n.hidden),true);
    assert.equal(await page.evaluate(()=>document.activeElement.classList.contains('chat-more-entry')),true);
  }
  await page.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'no-preference'}]);
  await tap('.chat-more-entry');
  const opening = await page.$eval('.chat-auto-entry', launcher => {
    launcher.click();
    const dialog = document.getElementById('chat-automation');
    const close = dialog.querySelector('.chat-auto-close');
    const closeReachable = () => {
      const {x,y,width,height} = close.getBoundingClientRect();
      return close.contains(document.elementFromPoint(x + width / 2, y + height / 2));
    };
    const firstFrame = { modal:dialog.matches(':modal'), opacity:getComputedStyle(dialog).opacity, close:closeReachable() };
    // A short-lived visual viewport reading must never collapse the open dialog.
    const viewport = window.visualViewport;
    Object.defineProperty(viewport, 'height', {value:1, configurable:true});
    try {
      viewport.dispatchEvent(new Event('resize'));
      return {firstFrame, closeDuringResize:closeReachable()};
    } finally {
      delete viewport.height;
      viewport.dispatchEvent(new Event('resize'));
    }
  });
  assert.deepEqual(opening, {firstFrame:{modal:true, opacity:'1', close:true}, closeDuringResize:true},
    'The first frame and transient viewport resize both keep the modal visible and dismissible');
  await tap('.chat-auto-close');
  await page.waitForFunction(()=>!history.state?.automation);
  await tap('.chat-more-entry');
  await page.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'reduce'}]);
  await page.keyboard.press('Tab');
  for (const selector of ['.chat-auto-entry','.instructions-menu-entry']) {
    await page.focus(selector);
    assert.equal(await page.$eval(selector,n=>getComputedStyle(n).outlineStyle),'solid');
    assert.equal(await page.$eval(selector,n=>getComputedStyle(n).transitionDuration),'0s');
  }
  for (const [mode,hint] of publicOrigin?[]:[['goal','按目标执行中'],['reply','自动回复中'],['off','按目标执行或自动回复']]) {
    automationMode=mode;
    for (const stream of streams) stream.write('event: state\ndata: '+JSON.stringify(frame(sid))+'\n\n');
    await page.waitForFunction(hint=>document.querySelector('#chat-automation-entry-hint')?.textContent===hint,{},hint);
    assert.equal(await page.$eval('.chat-more-entry',n=>n.classList.contains('has-automation')),mode!=='off');
    assert.equal(await page.$eval('.chat-auto-entry',n=>n.classList.contains('is-active')),mode!=='off');
    if(mode!=='off') assert.ok((await page.$eval('.chat-more-entry',n=>n.getAttribute('aria-label'))).includes(hint));
  }
  await tap('.chat-auto-entry'); await page.waitForSelector('#chat-automation:modal');
  assert.equal(await page.$eval('#chat-actions-menu',n=>n.hidden),true);
  await tap('[data-mode="reply"]'); await page.waitForSelector('#busy-sheet:not([hidden])');
  await page.keyboard.press('Escape');
  await page.waitForFunction(()=>!document.querySelector('#chat-automation').open&&!history.state?.automation);
  assert.equal(await page.evaluate(()=>document.activeElement.classList.contains('chat-more-entry')),true,'Close restores the visible launcher');
  await tap('.chat-more-entry');
  await tap('.instructions-menu-entry'); await page.waitForSelector('.linger-instructions[open]');
  assert.deepEqual(errors,[]);
  console.log('PASS: '+(publicOrigin?'real public assets with isolated APIs; ':'')+'two matching menu rows at 320/390/430 in light/dark; automation moved, '+(publicOrigin?'':'goal/reply/off indicators, ')+'settings/reply tabs and focus return; no separate mirror page, Skills dialog, reduced motion. Screenshots: '+out);
})().catch(error=>{console.error(error.stack); process.exitCode=1;}).finally(async()=>{
  if(browser) await browser.close(); for(const stream of streams) stream.end(); server.closeAllConnections();
  await new Promise(resolve=>server.close(resolve));
});
