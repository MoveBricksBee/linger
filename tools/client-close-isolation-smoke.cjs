// Real desktop resources consuming before/after frames exported by the Rust
// client_navigation_browser_fixtures test. No live app, waits or chats touched.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path'), http = require('node:http');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const root = path.resolve(__dirname, '../frontend');
const fixturePath = process.argv[2];
assert.ok(fixturePath, 'Pass the JSON output from LINGER_TEST_CLIENT_NAVIGATION_OUTPUT');
const fixtures = JSON.parse(fs.readFileSync(fixturePath, 'utf8'));
assert.equal(fixtures.length, 6);
const settings = fs.readFileSync(path.join(__dirname, 'settings-smoke.cjs'), 'utf8');
const responses = new Function(settings.slice(settings.indexOf('const settingsJson ='), settings.indexOf('const stubJs =')) + '\nreturn responses;')();
const stub = `
localStorage.clear();localStorage.setItem('linger:client-engine','cursor');
window.__fixture=${JSON.stringify(fixtures)}[Number(new URL(location.href).searchParams.get('case'))||0];
window.__responses=${JSON.stringify(responses)};window.__calls=[];
Object.assign(window.__responses.get_state,structuredClone(window.__fixture.before));
window.__responses.get_state.bridgeConnected=true;
window.__responses.get_state.waitSnapshot.sessionRuntimeStatuses=Object.fromEntries(window.__fixture.before.sessions.map(s=>[s.id,{status:'waitingUser'}]));
window.__responses.get_state.waitSnapshot.sessionQueueCounts=Object.fromEntries(window.__fixture.before.sessions.map(s=>[s.id,1]));
const listeners=new Map();let counter=1;
window.__emitState=()=>{for(const [id,row]of listeners)if(row.event==='linger:state')window['_cb'+row.handler]({event:row.event,id,payload:structuredClone(window.__responses.get_state)});};
window.__finish=()=>{
 Object.assign(window.__responses.get_state,structuredClone(window.__fixture.after));
 delete window.__responses.get_state.waitSnapshot.sessionRuntimeStatuses['cursor-active'];
 delete window.__responses.get_state.waitSnapshot.sessionQueueCounts['cursor-active'];
 window.__emitState();
};
window.__TAURI_INTERNALS__={invoke:async(cmd,payload)=>{
 window.__calls.push([cmd,payload]);
 if(cmd==='plugin:event|listen'){const id=counter++;listeners.set(id,payload);return id;}
 if(cmd==='plugin:event|unlisten'){listeners.delete(payload.eventId);return null;}
 if(cmd==='stop_session'||cmd==='delete_session'){window.__finish();return cmd==='delete_session'?true:{ok:true};}
 if(cmd==='set_active_session'){window.__responses.get_state.activeSessionId=payload.id;return {activeRevision:window.__responses.get_state.activeRevision};}
 return structuredClone(window.__responses[cmd]??null);
},transformCallback:cb=>{const id=counter++;window['_cb'+id]=cb;return id;},
metadata:{currentWindow:{label:'linger-authorized-main'},currentWebview:{label:'linger-authorized-main'}},plugins:{path:{sep:'\\\\',delimiter:';'}}};`;
const server = http.createServer((req,res)=>{
  const pathname = new URL(req.url, 'http://localhost').pathname;
  const file = path.resolve(root, pathname === '/' ? 'index.html' : '.' + pathname);
  if (!file.startsWith(root + path.sep) || !fs.existsSync(file)) {res.statusCode=404;return res.end();}
  res.setHeader('content-type',file.endsWith('.js')?'text/javascript; charset=utf-8':file.endsWith('.css')?'text/css':file.endsWith('.html')?'text/html; charset=utf-8':'application/octet-stream');
  let body=fs.readFileSync(file);
  if(pathname==='/')body=body.toString().replace('<head>','<head><script>'+stub+'</script>');
  res.end(body);
});
(async()=>{
  let browser;
  const reports=[],errors=[];
  try {
    await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
    browser=await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true,windowsHide:true,args:['--no-first-run','--disable-gpu']});
    const page=await browser.newPage();page.setDefaultTimeout(15000);
    page.on('pageerror',error=>errors.push(error.message));
    await page.setViewport({width:1280,height:820});
    for(const [index,fixture]of fixtures.entries()){
      await page.goto('http://127.0.0.1:'+server.address().port+'/?case='+index,{waitUntil:'networkidle2'});
      await page.waitForFunction(()=>document.querySelector('.linger-ui-sidebar__item.active')?.dataset.sessionId==='cursor-active');
      if(fixture.operation==='stop'){
        await page.click('.linger-ui-main__tool-btn--stop');
        await page.click('.linger-ui-main__tool-btn--stop');
        await page.waitForFunction(()=>window.__calls.some(([cmd])=>cmd==='stop_session'));
      }else if(fixture.operation==='delete'){
        await page.click('.linger-ui-sidebar__item[data-session-id="cursor-active"]',{button:'right'});
        await page.waitForSelector('.linger-ui-session-ctx-menu__item--delete');
        await page.click('.linger-ui-session-ctx-menu__item--delete');
        await page.waitForSelector('.linger-ui-session-confirm-overlay .linger-ui-btn-pri');
        await page.click('.linger-ui-session-confirm-overlay .linger-ui-btn-pri');
        await page.waitForFunction(()=>window.__calls.some(([cmd])=>cmd==='delete_session'));
      }else{
        // Receive the real atomic batch-delete frame, independent of the UI's
        // per-row delete transport. Batch selection itself is a backend test.
        await page.evaluate(()=>window.__finish());
      }
      await page.waitForFunction(hasNext=>hasNext
        ? document.querySelector('.linger-ui-sidebar__item.active')?.dataset.sessionId==='cursor-next'
        : !document.querySelector('.linger-ui-sidebar__item.active'),{},fixture.hasNext);
      const result=await page.evaluate(()=>({engine:localStorage.getItem('linger:client-engine'),
        active:document.querySelector('.linger-ui-sidebar__item.active')?.dataset.sessionId||null,
        foreignVisible:document.querySelector('.linger-ui-msgs')?.textContent.includes('FOREIGN_CLIENT_HISTORY')||false,
        localVisible:document.querySelector('.linger-ui-msgs')?.textContent.includes('LOCAL_CLIENT_HISTORY')||false,
        stopVisible:!!document.querySelector('.linger-ui-main__tool-btn--stop')}));
      assert.equal(result.engine,'cursor');assert.equal(result.foreignVisible,false);
      assert.equal(result.active,fixture.hasNext?'cursor-next':null);
      assert.equal(result.localVisible,fixture.hasNext);
      if(!fixture.hasNext)assert.equal(result.stopVisible,false);
      reports.push({operation:fixture.operation,hasNext:fixture.hasNext,...result});
    }
    assert.deepEqual(errors,[]);
    fs.writeFileSync(path.resolve(path.dirname(fixturePath),'client-close-isolation-result.json'),JSON.stringify({passed:true,reports},null,2));
    console.log('PASS: 6 desktop cases from real Rust stop/delete/batch-delete frames; same-client fallback and empty view; no foreign history');
  }finally{
    if(browser)await browser.close();
    await new Promise(resolve=>server.close(resolve));
  }
})().catch(error=>{console.error(error);process.exitCode=1;});
