// Exercise real desktop client switching with isolated IPC and browser storage.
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
const key = 'linger:client-last-session:v1';
const settings = fs.readFileSync(path.join(__dirname, 'settings-smoke.cjs'), 'utf8');
const responses = new Function(settings.slice(settings.indexOf('const settingsJson ='), settings.indexOf('const stubJs =')) + '\nreturn responses;')();
const fixture = require('./fixtures/client-waiting-counts.cjs');
responses.get_state.sessions = structuredClone(fixture.sessions);
responses.get_state.waitSnapshot.sessionRuntimeStatuses = fixture.statuses;
responses.get_state.activeSessionId = 'chatgpt-waitingUser';
responses.get_state.bridgeConnected = true;
for (const [index, session] of responses.get_state.sessions.entries()) session.lastTs = index + 1;
for (const session of responses.get_state.sessions) {
  const engine = session.platform || session.extra?.platform || 'grok-bot';
  session.workspace = 'C:/history/' + engine + '-target';
  session.workspace_source = 'authoritative';
}
// Off-screen target below another expanded project, plus an unrelated folded group.
for (let i = 0; i < 30; i++) {
  responses.get_state.sessions.push({id:'cursor-filler-'+i,platform:'cursor',title:'Earlier project '+i,
    workspace:'C:/history/a-filler',workspace_source:'authoritative',lastTs:-100-i,messages:[]});
  responses.get_state.waitSnapshot.sessionRuntimeStatuses['cursor-filler-'+i] = {status:'waitingUser'};
}
responses.get_state.sessions.push({id:'cursor-folded',platform:'cursor',workspace:'C:/history/keep-folded',workspace_source:'authoritative',lastTs:-999,messages:[]});
responses.get_state.sessions.find(s => s.id === 'cursor-waitingUser').pinned = true;
const stub = `
if (!sessionStorage.seeded) {localStorage.clear();sessionStorage.seeded='1';localStorage.setItem('linger:client-engine','chatgpt');
localStorage.setItem('linger.sidebar.statusFilter.v1','offline');
localStorage.setItem('linger.sidebar.groupCollapsed.v1',JSON.stringify(['c:/history/chatgpt-target','c:/history/cursor-target','c:/history/keep-folded']));}
window.__responses=${JSON.stringify(responses)};
if(sessionStorage.frame)window.__responses.get_state=JSON.parse(sessionStorage.frame);
window.__calls=[];window.__delay=false;const listeners=new Map();let counter=1;
window.__emitState=()=>{for(const [id,row] of listeners)if(row.event==='linger:state')window['_cb'+row.handler]({event:row.event,id,payload:structuredClone(window.__responses.get_state)});};
window.__emitReply=payload=>{for(const [id,row] of listeners)if(row.event==='linger:reply')window['_cb'+row.handler]({event:row.event,id,payload});};
window.__TAURI_INTERNALS__={invoke:async(cmd,payload)=>{
window.__calls.push([cmd,payload]);
if(cmd==='plugin:event|listen'){const id=counter++;listeners.set(id,payload);return id;}
if(cmd==='plugin:event|unlisten'){listeners.delete(payload.eventId);return null;}
if(cmd==='set_active_session'){
 window.__activeSessionId=payload.id;window.__responses.get_state.activeSessionId=payload.id;
 if(window.__delay)await new Promise(resolve=>(window.__pending??=[]).push(resolve));
 return null;
}
return structuredClone(window.__responses[cmd]??null);},
transformCallback:cb=>{const id=counter++;window['_cb'+id]=cb;return id;},
metadata:{currentWindow:{label:'linger-authorized-main'},currentWebview:{label:'linger-authorized-main'}},plugins:{path:{sep:'\\\\',delimiter:';'}}};`;
const server = http.createServer((req, res) => {
  const pathname = new URL(req.url, 'http://localhost').pathname;
  const file = path.resolve(root, pathname === '/' ? 'index.html' : '.' + pathname);
  if (!file.startsWith(root + path.sep) || !fs.existsSync(file)) {res.statusCode = 404;return res.end();}
  res.setHeader('content-type', file.endsWith('.js') ? 'text/javascript' : file.endsWith('.css') ? 'text/css' : file.endsWith('.html') ? 'text/html' : 'application/octet-stream');
  let body = fs.readFileSync(file);
  if (pathname === '/') body = body.toString().replace('<head>', '<head><script>' + stub + '</script>');
  res.end(body);
});
(async () => {
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  let browser;
  try {
    browser = await puppeteer.launch({executablePath:runtime.browserPath(), headless:true, args:['--no-first-run','--disable-gpu']});
    const page = await browser.newPage(), errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.setViewport({width:1280, height:820});
    await page.goto('http://127.0.0.1:' + server.address().port, {waitUntil:'networkidle2'});
    const history = () => page.evaluate(key => JSON.parse(localStorage.getItem(key) || '{}'), key);
    const selected = async id => {
      await page.waitForFunction(id => document.querySelector('.linger-ui-sidebar__item.active')?.dataset.sessionId === id, {}, id);
      await page.waitForFunction(id => {
        const runtime=window.__responses.get_state.waitSnapshot.sessionRuntimeStatuses[id];
        const expected=runtime?.status==='waitingUser' ? runtime.idleOnline ? 'all' : 'waitingUser' : runtime?.status==='replying' ? 'replying' : 'offline';
        return document.querySelector('.linger-ui-sidebar__status-chip[aria-checked="true"]')?.dataset.filter===expected;
      }, {}, id);
    };
    const located = async id => {
      await selected(id);
      await page.waitForFunction(id => {
        const list=document.querySelector('.linger-ui-sidebar__list');
        if(list.getAnimations({subtree:true}).some(a=>a.id.startsWith('linger-group-')))return false;
        const row=list.querySelector('[data-session-id="'+id+'"]');
        if(!row)return false;
        let head=row.previousElementSibling;
        while(head&&!head.classList.contains('linger-ui-sidebar__group-head'))head=head.previousElementSibling;
        const box=list.getBoundingClientRect(),r=row.getBoundingClientRect();
        const session=window.__responses.get_state.sessions.find(s=>s.id===id);
        return head?.dataset.groupKey===session.workspace.toLowerCase()
          &&r.top>=box.top+(head?.getBoundingClientRect().height||0)-1&&r.bottom<=box.bottom+1;
      }, {timeout:8000}, id);
    };
    const pick = async engine => {
      await page.click('.linger-client-picker__trigger');
      await page.waitForSelector('.linger-client-picker__dropdown [data-value="' + engine + '"]');
      await page.click('.linger-client-picker__dropdown [data-value="' + engine + '"]');
      await page.waitForFunction(engine => localStorage.getItem('linger:client-engine') === engine, {}, engine);
    };
    const open = async id => {
      await page.$eval('.linger-ui-sidebar__status-chip[data-filter="all"]', el=>el.click());
      await page.waitForSelector('.linger-ui-sidebar__list [data-session-id="' + id + '"]');
      await page.click('.linger-ui-sidebar__list [data-session-id="' + id + '"]');
      await selected(id);
    };
    await located('chatgpt-waitingUser');
    assert.equal(await page.evaluate(()=>JSON.parse(localStorage.getItem('linger.sidebar.groupCollapsed.v1')).includes('c:/history/chatgpt-target')),false,'Startup unfolds its project after restoring cached folds');
    assert.equal((await history()).chatgpt, 'chatgpt-waitingUser', 'Initial active session is remembered');
    await pick('cursor');
    await located('mcp-fixture-cursor');
    assert.equal(await page.evaluate(()=>JSON.parse(localStorage.getItem('linger.sidebar.groupCollapsed.v1')).includes('c:/history/keep-folded')),true,'Other project stays folded');
    assert.equal(await page.evaluate(() => window.__activeSessionId), 'mcp-fixture-cursor', 'No history falls back to newest activity, independent of storage order and pins');
    await open('cursor-offline');
    await pick('chatgpt');
    await selected('chatgpt-waitingUser');
    // Replies in another client must not replace its last opened conversation.
    await page.evaluate(() => {
      window.__responses.get_state.sessions.find(s => s.id === 'cursor-waitingUser').lastTs = 99999;
      window.__emitState();
      window.__emitReply({sessionId:'cursor-waitingUser',messageId:'unread-cursor'});
    });
    await pick('cursor');
    await selected('cursor-offline');
    assert.equal(await page.evaluate(() => localStorage.getItem('linger.sidebar.statusFilter.v1')), 'offline', 'Restored offline session selects its actual state');
    assert.equal(await page.evaluate(() => JSON.parse(localStorage.getItem('linger.sidebar.unread.v1'))?.includes('cursor-waitingUser')), true, 'Other unread reply remains unread');
    // Same-client selection preserves the conversation even with another unread reply.
    await pick('cursor');
    await selected('cursor-offline');
    // Exercise all client classifications, including payload metadata and Grok Bot.
    for (const engine of ['grok', 'grok-bot', 'claude', 'kiro', 'antigravity']) {
      await pick(engine);
      const id = engine === 'grok-bot' ? 'grokbot-offline' : engine + '-offline';
      await open(id);
      await pick('chatgpt');
      await selected('chatgpt-waitingUser');
      await pick(engine);
      await selected(id);
      assert.equal((await history())[engine], id, engine + ' has an independent history');
    }
    // Reload while elsewhere, then return to the stored Cursor conversation.
    await pick('chatgpt');
    await selected('chatgpt-waitingUser');
    await page.evaluate(() => sessionStorage.frame = JSON.stringify(window.__responses.get_state));
    await page.reload({waitUntil:'networkidle2'});
    await pick('cursor');
    await selected('cursor-offline');
    // Delete the remembered target. Unread fallback wins over newer, already-read rows.
    await pick('chatgpt');
    await page.evaluate(() => {
      const state = window.__responses.get_state;
      state.sessions = state.sessions.filter(s => s.id !== 'cursor-offline');
      state.sessions.find(s => s.id === 'mcp-fixture-cursor').lastTs = 999999;
      window.__emitState();
    });
    await pick('cursor');
    await selected('cursor-waitingUser');
    assert.equal((await history()).cursor, 'cursor-waitingUser', 'Deleted history is replaced by a valid unread fallback');
    // Delayed activation replies may settle out of order without corrupting history.
    await page.click('.linger-ui-sidebar__status-chip[data-filter="all"]');
    await page.waitForSelector('.linger-ui-sidebar__list [data-session-id="cursor-replying"]');
    await page.evaluate(() => window.__delay = true);
    await open('cursor-replying');
    await pick('chatgpt');
    await selected('chatgpt-waitingUser');
    await pick('cursor');
    await selected('cursor-replying');
    await page.evaluate(() => { window.__delay = false; for (const resolve of (window.__pending || []).reverse()) resolve(); });
    await selected('cursor-replying');
    assert.equal((await history()).cursor, 'cursor-replying');
    await located('cursor-replying');
    // A live status snapshot must preserve manually selected filters; locate is an explicit intent.
    await page.$eval('.linger-ui-sidebar__status-chip[data-filter="all"]',el=>el.click());
    await page.evaluate(()=>window.__emitState());
    assert.equal(await page.$eval('.linger-ui-sidebar__status-chip[aria-checked="true"]',el=>el.dataset.filter),'all');
    await page.click('.linger-ui-sidebar__locate');
    await located('cursor-replying');
    await open('cursor-idle');
    assert.equal(await page.$eval('.linger-ui-sidebar__status-chip[aria-checked="true"]',el=>el.dataset.filter),'all','Idle-online has no dedicated filter and uses All');
    await open('cursor-waitingUser');
    await located('cursor-waitingUser');
    const out=path.resolve(__dirname,'../.linger-recon/client-session-history');
    fs.mkdirSync(out,{recursive:true});
    await page.screenshot({path:path.join(out,'waiting-project-navigation.png')});
    // Malformed and cross-client saved values must not navigate to the wrong client.
    await page.evaluate(key => {
      localStorage.setItem(key, JSON.stringify({grok:'chatgpt-waitingUser',claude:42,chatgpt:[],unknown:'x'}));
      sessionStorage.frame = JSON.stringify(window.__responses.get_state);
    }, key);
    await page.reload({waitUntil:'networkidle2'});
    await pick('grok');
    await selected('mcp-fixture-grok');
    await page.evaluate(key => {localStorage.setItem(key, '{invalid');sessionStorage.frame = JSON.stringify(window.__responses.get_state);}, key);
    await page.reload({waitUntil:'networkidle2'});
    await pick('claude');
    await selected('mcp-fixture-claude');
    assert.deepEqual(errors, []);
    assert.equal(await page.evaluate(() => window.__calls.some(([cmd]) => /submit_reply|send_prompt/.test(cmd))), false, 'Fixture sends no prompts');
    console.log('PASS: seven-client history, actual-state filters, startup and project unfolding, off-screen target positioning, idle-online fallback, explicit locate, manual-filter preservation, reload/deleted/invalid history and delayed activation.');
  } finally {
    if (browser) await browser.close();
    await new Promise(resolve => server.close(resolve));
  }
})().catch(error => {console.error(error);process.exitCode = 1;});
