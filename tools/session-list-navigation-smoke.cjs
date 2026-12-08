// Exercise the shipped desktop sidebar with IPC fixtures; sends no prompts.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const root = process.env.LINGER_SIDEBAR_FIXTURE_ROOT ? path.resolve(process.env.LINGER_SIDEBAR_FIXTURE_ROOT) : path.join(__dirname, '../frontend');
const output = process.argv[2] ? path.resolve(process.argv[2]) : null;
if (output) fs.mkdirSync(output, { recursive: true });
const sidebarSource = fs.readFileSync(path.join(root, 'assets/AppShell-BD2qs8dX.js'), 'utf8');
const compactSource = sidebarSource.match(/function lingerSidebarCompactCount\(value\) \{[\s\S]*?\n\}/);
assert.ok(compactSource, 'Compact counter helper exists in the shipped source');
const compactCounter = new Function('return ' + compactSource[0])();
assert.deepEqual([-1, 0, 99, 100, 99999].map(compactCounter), ['0', '0', '99', '99+', '99+']);
const settings = fs.readFileSync(path.join(__dirname, 'settings-smoke.cjs'), 'utf8');
const responses = new Function(settings.slice(settings.indexOf('const settingsJson ='), settings.indexOf('const stubJs =')) + '\nreturn responses;')();
responses.read_dir_tree = [];
responses.mirror_subscribe = { seq: 0, order: [], blocks: {} };
responses.check_mcp_installed = { installed: true };
responses.install_mcp = { mcpPath: 'fixture', installed: true };
responses.mobile_account_list = { ok: true, revision: 1, activeAccountId: 'motion-fixture', recoveryRequired: false,
  accounts: [{ id: 'motion-fixture', userId: 'motion-user', email: 'motion@example.com', status: 'saved' }] };
responses.linger_account_quota = { percent: 99, chatgpt: { plan: 'pro', primary: {
  usedPercent: 23, windowDurationMins: 10080, resetsAt: 1793513443 }, updatedAt: Date.now() } };
const makeSession = (id, project, platform = 'chatgpt') => ({ id, platform, title: project + ' chat',
  workspace: 'C:/projects/' + project, workspace_source: 'authoritative',
  messages: [{ id: 'base-' + id, role: 'assistant', body: 'Earlier fixture answer', ts: 1 }] });
responses.get_state.sessions = [makeSession('chatgpt-a', 'alpha'), makeSession('chatgpt-b', 'beta'),
  makeSession('chatgpt-z', 'zeta'), makeSession('cursor-d', 'delta', 'cursor')];
responses.get_state.activeSessionId = 'chatgpt-a';
responses.get_state.bridgeConnected = true;
responses.get_state.bridgeCwd = 'C:/projects/zeta';
responses.get_state.waitSnapshot.sessionRuntimeStatuses = {
  'chatgpt-a': { status: 'replying', label: '回复中' },
  'chatgpt-z': { status: 'replying', label: '回复中' },
};
const key = 'linger.sidebar.groupOrder.chatgpt.v1';
const legacyKey = 'linger.sidebar.groupOrder.v1';
const groupKey = name => 'c:/projects/' + name;
const projects=['activation-code-admin','cursor-token-login','hellome','huizhi_open_ai_platform','linger','nexora','one-click-delivery','xianyu-automatic-delivery','git-manager','未分类'];
const legacy=projects.map(groupKey);
responses.get_state.sessions=projects.flatMap((project,p)=>Array.from({length:[1,1,8,1,48,1,2,11,1,3][p]},(_,i)=>({...makeSession('chatgpt-preview-'+p+'-'+i,project),title:['优化桌面会话侧栏','项目设置与交互检查','整理任务进度'][i%3]})));
responses.get_state.activeSessionId='chatgpt-preview-4-0';
responses.get_state.bridgeCwd='C:/projects/linger';
responses.get_state.waitSnapshot.sessionRuntimeStatuses={'chatgpt-preview-4-0':{status:'replying',label:'回复中'},'chatgpt-preview-2-0':{status:'waitingUser',label:'等待回复'}};
responses.get_state.settings.colorTheme='indigoCyan';responses.get_local_settings.colorTheme='indigoCyan';

// Keep the latest conversation away from the first project and below an old pin.
for (const [index, session] of responses.get_state.sessions.entries()) {
  session.messages[0].ts = 1000 - index;
  responses.get_state.waitSnapshot.sessionRuntimeStatuses[session.id] = {status: index % 2 ? 'replying' : 'waitingUser'};
}
responses.get_state.sessions.find(s => s.id === 'chatgpt-preview-7-5').messages[0].ts = 9999;
responses.get_state.waitSnapshot.sessionRuntimeStatuses['chatgpt-preview-7-5'] = {status:'waitingUser'};
responses.get_state.sessions.find(s => s.id === 'chatgpt-preview-7-0').pinned = true;
responses.get_state.sessions.push(...Array.from({length:40}, (_,i) => ({...makeSession('cursor-nav-'+i,'z-cursor','cursor'),
  messages:[{id:'cursor-m-'+i,role:'assistant',body:'fixture',ts:500-i}]})));

const stub = `
if (!sessionStorage.seeded) {
  localStorage.clear(); sessionStorage.seeded = '1';
  localStorage.setItem('linger:client-engine','chatgpt');
  localStorage.setItem('linger.sidebar.unread.v1', JSON.stringify(['chatgpt-b', 'cursor-d']));
  localStorage.setItem('${legacyKey}',${JSON.stringify(JSON.stringify(legacy))});
}
window.__responses=${JSON.stringify(responses)};
const savedReplies=JSON.parse(sessionStorage.getItem('unreadFixtureReplies')||'{}');
for(const row of window.__responses.get_state.sessions) {
  if(savedReplies[row.id]) row.messages=savedReplies[row.id];
}
window.__calls=[];
const listeners=new Map(); let counter=1;
window.__emitState=()=>{for(const [id,row] of listeners) if(row.event==='linger:state')
  window['_cb'+row.handler]({event:row.event,id,payload:structuredClone(window.__responses.get_state)});};
window.__emitReply=payload=>{
  const session=window.__responses.get_state.sessions.find(row=>row.id===payload.sessionId);
  if(session&&payload.messageId&&!session.messages.some(row=>row.id===payload.messageId)) {
    session.messages.push({id:payload.messageId,role:'assistant',body:'New fixture answer',ts:Date.now()});
    savedReplies[session.id]=session.messages;
    sessionStorage.setItem('unreadFixtureReplies',JSON.stringify(savedReplies));
    window.__emitState();
  }
  for(const [id,row] of listeners) if(row.event==='linger:reply')
    window['_cb'+row.handler]({event:row.event,id,payload});
};
window.__TAURI_INTERNALS__={
  invoke:async(cmd,payload)=>{
    window.__calls.push([cmd,payload]);
    if(cmd==='plugin:event|listen'){ const id=counter++; listeners.set(id,payload); return id; }
    if(cmd==='plugin:event|unlisten'){listeners.delete(payload.eventId);return null;}
    if(cmd==='set_active_session'){
      window.__responses.get_state.activeSessionId=payload.id;window.__emitState();return null;
    }
    if(cmd==='linger_create_chatgpt_desktop_session'){
      const session={id:'chatgpt-draft-fixture-'+counter++,platform:'chatgpt',title:'New draft',
        workspace:payload.cwd,workspace_source:'authoritative',draft:true,pageThreadId:'',messages:[]};
      window.__responses.get_state.sessions.push(session);window.__emitState();
      return {ok:true,engine:'chatgpt',sessionId:session.id,draft:true,threadId:''};
    }
    return structuredClone(window.__responses[cmd]??null);
  },
  transformCallback:cb=>{const id=counter++;window['_cb'+id]=cb;return id;},
  metadata:{currentWindow:{label:'linger-authorized-main'},currentWebview:{label:'linger-authorized-main'}},
  plugins:{path:{sep:'\\\\',delimiter:';'}}
};`;
const server = http.createServer((req, res) => {
  const pathname = new URL(req.url, 'http://localhost').pathname;
  if (pathname === '/fixture.js') { res.setHeader('content-type', 'text/javascript; charset=utf-8'); return res.end(stub); }
  const file = path.join(root, pathname === '/' ? 'index.html' : pathname.slice(1));
  if (!file.startsWith(root + path.sep) || !fs.existsSync(file)) { res.statusCode = 404; return res.end(); }
  res.setHeader('content-type', file.endsWith('.js') ? 'text/javascript; charset=utf-8' : file.endsWith('.css') ? 'text/css; charset=utf-8' : file.endsWith('.html') ? 'text/html; charset=utf-8' : 'application/octet-stream');
  let content = fs.readFileSync(file);
  if (pathname === '/') content = content.toString().replace('<head>', '<head><script src="/fixture.js"></script>');
  res.end(content);
});



(async () => {
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless:true, args:['--no-first-run','--disable-gpu'] });
  try {
    for (const reduced of [false,true]) {
      const page = await browser.newPage(), errors=[];
      page.on('pageerror', e => errors.push(e.message));
      await page.setViewport({width:1280,height:720});
      await page.emulateMediaFeatures([{name:'prefers-reduced-motion',value:reduced?'reduce':'no-preference'}]);
      await page.goto('http://127.0.0.1:'+server.address().port,{waitUntil:'networkidle2'});
      await page.waitForSelector('.linger-ui-sidebar__item');
      const bottom = () => page.$eval('.linger-ui-sidebar__list',el => {el.scrollTop=el.scrollHeight;});
      const filter = value => page.$eval('.linger-ui-sidebar__status-chip[data-filter="'+value+'"]',el=>el.click());
      const visible = async id => {
        await page.waitForFunction(() => !document.querySelector('.linger-ui-sidebar__list').getAnimations({subtree:true}).some(a=>a.id.startsWith('linger-group-')));
        return page.waitForFunction(id => {
        const list=document.querySelector('.linger-ui-sidebar__list');
        const row=[...list.querySelectorAll('[data-session-id]')].find(el=>el.dataset.sessionId===id);
        if(!row)return false;
        let head=row.previousElementSibling;
        while(head&&!head.classList.contains('linger-ui-sidebar__group-head'))head=head.previousElementSibling;
        const box=list.getBoundingClientRect(),r=row.getBoundingClientRect();
        return r.top>=box.top+(head?.getBoundingClientRect().height||0)-1&&r.bottom<=box.bottom+1;
      },{timeout:8000},id);
      };
      await bottom(); await filter('waitingUser'); await visible('chatgpt-preview-7-5');
      await bottom(); await filter('replying'); await visible('chatgpt-preview-1-0');
      await bottom(); await filter('all'); await visible('chatgpt-preview-7-5');
      await bottom();
      const before = await page.$eval('.linger-ui-sidebar__list',el=>el.scrollTop);
      await page.evaluate(()=>window.__emitState());
      await page.waitForFunction(top=>Math.abs(document.querySelector('.linger-ui-sidebar__list').scrollTop-top)<1,{},before);
      // Engine switches restore the last opened session and reveal its actual status/project.
      const client = async value => {
        await page.evaluate(()=>{const el=[...document.querySelectorAll('.base-select')].find(el=>/ChatGPT|Cursor/.test(el.textContent));(el.querySelector('.base-select__trigger')||el).click();});
        await page.waitForSelector('.linger-client-picker__item[data-value="'+value+'"]');
        await page.click('.linger-client-picker__item[data-value="'+value+'"]');
      };
      await client('cursor'); await visible('cursor-nav-0');
      await bottom(); await client('chatgpt'); await visible('chatgpt-preview-4-0');
      await filter('all');
      // Explicit expand all also reveals the newest session after layout opens.
      await page.click('.linger-ui-sidebar__groups-toggle');
      await page.waitForFunction(()=>!document.querySelector('.linger-ui-sidebar__item'));
      await page.click('.linger-ui-sidebar__groups-toggle');
      await visible('chatgpt-preview-7-5');
      assert.deepEqual(errors,[]);
      assert.equal(await page.evaluate(()=>window.__calls.some(([cmd])=>/submit|send_reply/.test(cmd))),false);
      await page.close();
    }
    console.log('Desktop list navigation passed: status/client switches, expand all, cross-project newest behind old pin, live scroll preserved, normal/reduced motion; no prompts sent.');
  } finally { await browser.close(); server.close(); }
})().catch(e=>{console.error(e);process.exitCode=1;server.close();});
