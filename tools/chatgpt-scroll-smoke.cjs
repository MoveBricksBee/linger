// Render the shipped desktop UI and reproduce small upward scrolls during streamed replies.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const cp = require('node:child_process'), spawn = cp.spawn;
cp.spawn = (command, args, options) => spawn(command, args, { ...options, windowsHide: true });
require('node:module').syncBuiltinESMExports();
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const root = path.join(__dirname, '../frontend');
const settings = fs.readFileSync(path.join(__dirname, 'settings-smoke.cjs'), 'utf8');
const responses = new Function(settings.slice(settings.indexOf('const settingsJson ='), settings.indexOf('const stubJs =')) + '\nreturn responses;')();
const makeSession = (id, project, platform = 'chatgpt') => ({ id, platform, title: project + ' chat',
  workspace: 'C:/projects/' + project, workspace_source: 'authoritative', messages: [] });
responses.get_state.sessions = [makeSession('chatgpt-scroll', 'scroll')];
responses.get_state.sessions[0].messages = Array.from({length: 48}, (_, i) => ({
  id: 'message-' + i, role: i % 2 ? 'assistant' : 'user', ts: Date.now() - (48 - i) * 1000,
  body: ('History row ' + i + ': scroll regression content.\n').repeat(3),
}));
responses.get_state.activeSessionId = 'chatgpt-scroll';
responses.get_state.waitSnapshot.sessionRuntimeStatuses = {'chatgpt-scroll': {status: 'replying'}};
const stub = `
if (!sessionStorage.seeded) {
  localStorage.clear(); sessionStorage.seeded = '1';
  localStorage.setItem('linger:client-engine','chatgpt');
}
window.__responses=${JSON.stringify(responses)};
window.__calls=[];
window.__mirror={composerId:'chatgpt-scroll',seq:0,order:['step'],totalSteps:1,
  steps:[{bubbleId:'step',kind:'think',label:'Thinking',detail:'Initial mirror text.',status:'loading',createdAt:new Date().toISOString()}]};
const listeners=new Map(); let counter=1;
window.__emitState=()=>{for(const [id,row] of listeners) if(row.event==='linger:state')
  window['_cb'+row.handler]({event:row.event,id,payload:structuredClone(window.__responses.get_state)});};
window.__emitMirror=()=>{window.__mirror.seq++;for(const [id,row] of listeners) if(row.event==='mirror:steps')
  window['_cb'+row.handler]({event:row.event,id,payload:structuredClone(window.__mirror)});};
window.__TAURI_INTERNALS__={
  invoke:async(cmd,payload)=>{
    window.__calls.push([cmd,payload]);
    if(cmd==='plugin:event|listen'){ const id=counter++; listeners.set(id,payload); return id; }
    if(cmd==='plugin:event|unlisten'){listeners.delete(payload.eventId);return null;}
    if(cmd==='mirror_subscribe'||cmd==='mirror_get')return structuredClone(window.__mirror);
    if(cmd==='set_active_session'){
      window.__responses.get_state.activeSessionId=payload.id;window.__emitState();return null;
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
  const browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
    headless: true, args: ['--no-first-run', '--disable-gpu'] });
  try {
    const page = await browser.newPage(), errors = [];
    page.on('pageerror', e => errors.push(e.message));
    await page.setViewport({width: 1280, height: 820});
    await page.goto('http://127.0.0.1:' + server.address().port, {waitUntil: 'networkidle2'});
    await page.waitForSelector('.linger-ui-msgs [data-linger-message-id]');
    await page.waitForSelector('.linger-ui-mirror-live');
    assert.ok(await page.evaluate(()=>window.__calls.some(([cmd])=>cmd==='mirror_subscribe')), 'Execution mirror is subscribed');
    await page.$$eval('.linger-ui-history-load-more', els => els.find(el => el.textContent.includes('全部展示')).click());
    await new Promise(r=>setTimeout(r,1800));
    const geometry = () => page.$eval('.linger-ui-msgs', el => ({top: el.scrollTop, max: el.scrollHeight-el.clientHeight,
      height: el.clientHeight, overflow: getComputedStyle(el).overflowY, rect: el.getBoundingClientRect().toJSON()}));
    const before = await geometry();
    assert.ok(before.max > 1500, 'Long history must overflow the messages viewport');
    await page.mouse.move(before.rect.x + before.rect.width / 2, before.rect.y + before.rect.height / 2);
    await page.mouse.wheel({deltaY: -48});
    await new Promise(r => setTimeout(r, 300));
    const up = await geometry();
    assert.ok(up.top < before.top - 20, 'Wheel must scroll into earlier messages');
    const stream = async () => {
      for(let i=0;i<10;i++) {
        await page.evaluate(() => {
          const session=window.__responses.get_state.sessions[0];
          session.messages[session.messages.length-1].body += '\nStreaming update.';
          window.__emitState();
          window.__mirror.steps[0].detail += '\nMirror stream update.';
          window.__emitMirror();
        });
        await new Promise(r=>setTimeout(r,60));
      }
    };
    await stream();
    const after = await geometry();
    assert.ok(Math.abs(after.top-up.top)<4, 'Streaming updates must preserve manual history position');
    // Keep native wheel behavior, including reaching the bottom in one event.
    await page.mouse.wheel({deltaY: 2000});
    await new Promise(r=>setTimeout(r,200));
    await stream();
    let bottom = await geometry();
    assert.ok(bottom.max-bottom.top<=2, 'Reaching bottom restores streamed reply following');
    await page.mouse.wheel({deltaY: 48});
    await new Promise(r=>setTimeout(r,100));
    await stream();
    bottom=await geometry();
    assert.ok(bottom.max-bottom.top<=2, 'Downward wheel at the bottom keeps following');
    // Scrollbar dragging and touch gestures must also release follow before the first update.
    for (const kind of ['pointerdown', 'touchstart', 'keydown']) {
      await page.$eval('.linger-ui-msgs', (el, kind) => {
        const event = kind==='keydown' ? new KeyboardEvent(kind,{key:'PageUp',bubbles:true}) : new Event(kind,{bubbles:true});
        el.dispatchEvent(event);
        el.scrollTop -= 48;
      }, kind);
      await new Promise(r=>setTimeout(r,100));
      const held = (await geometry()).top;
      await stream();
      assert.ok(Math.abs((await geometry()).top-held)<4, kind + ' preserves manual history position');
      const rect = (await geometry()).rect;
      await page.mouse.move(rect.x + rect.width / 2, rect.y + rect.height / 2);
      await page.mouse.wheel({ deltaY: 16 });
      const latestButton = '.linger-chat-jumps:not([inert]) [data-chat-edge="bottom"]';
      await page.waitForSelector(latestButton, { visible: true });
      await page.click(latestButton);
      await stream();
      bottom=await geometry();
      assert.ok(bottom.max-bottom.top<=2, 'Latest button restores following after '+kind);
    }
    assert.deepEqual(errors, []);
    console.log('PASS: small upward wheel, streamed refresh, pointer/touch/keyboard, bottom and latest-button resume.');
  } finally {await browser.close(); await new Promise(resolve=>server.close(resolve));}
})().catch(e=>{console.error(e); process.exitCode=1; server.close();});
