// Shipped PC compose -> queue/draft -> retry, against local IPC fixtures.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const root = path.join(__dirname, '../frontend');
const settings = fs.readFileSync(path.join(__dirname, 'settings-smoke.cjs'), 'utf8');
const responses = new Function(settings.slice(settings.indexOf('const settingsJson ='), settings.indexOf('const stubJs =')) + '\nreturn responses;')();
responses.get_state.sessions = [{ id: 'chatgpt-original', platform: 'chatgpt', workspace: 'C:/projects/first', title: 'Original', messages: [] }];
responses.get_state.activeSessionId = 'chatgpt-original';
responses.get_state.bridgeCwd = 'C:/projects/first';
const stub = `
localStorage.clear(); localStorage.setItem('linger:client-engine', 'chatgpt');
window.__responses=${JSON.stringify(responses)};
window.__calls=[]; window.__mode='busy'; window.__delivered=[];
const listeners=new Map(); let counter=1;
window.__emitState=()=>{for(const [id,row] of listeners) if(row.event==='linger:state')
  window['_cb'+row.handler]({event:row.event,id,payload:structuredClone(window.__responses.get_state)});};
window.__TAURI_INTERNALS__={invoke:async(cmd,payload)=>{
  window.__calls.push([cmd,payload]);
  if(cmd==='plugin:event|listen'){const id=counter++;listeners.set(id,payload);return id;}
  if(cmd==='plugin:event|unlisten'){listeners.delete(payload.eventId);return null;}
  if(cmd==='set_active_session'){window.__responses.get_state.activeSessionId=payload.id;window.__emitState();return null;}
  if(cmd==='linger_create_chatgpt_desktop_session'){
    const row={id:'chatgpt-draft-'+counter++,platform:'chatgpt',workspace:payload.cwd,workspace_source:'authoritative',draft:true,messages:[]};
    window.__responses.get_state.sessions.push(row);window.__emitState();
    return {ok:true,sessionId:row.id,draft:true};
  }
  if(cmd==='submit_reply'||cmd==='submit_reply_payload'){
    if(window.__mode==='error')throw new Error('fixture connection failed');
    if(window.__mode==='busy')return false;
    window.__delivered.push(payload);return true;
  }
  return structuredClone(window.__responses[cmd]??null);
},transformCallback:cb=>{const id=counter++;window['_cb'+id]=cb;return id;},
metadata:{currentWindow:{label:'linger-authorized-main'},currentWebview:{label:'linger-authorized-main'}},plugins:{path:{sep:'\\\\',delimiter:';'}}};`;
const server = http.createServer((req,res)=>{
  const pathname = new URL(req.url,'http://localhost').pathname;
  if(pathname==='/fixture.js'){res.setHeader('content-type','text/javascript; charset=utf-8');return res.end(stub);}
  const file=path.join(root,pathname==='/'?'index.html':pathname.slice(1));
  if(!file.startsWith(root+path.sep)||!fs.existsSync(file)){res.statusCode=404;return res.end();}
  res.setHeader('content-type',file.endsWith('.js')?'text/javascript; charset=utf-8':file.endsWith('.css')?'text/css':file.endsWith('.html')?'text/html; charset=utf-8':'application/octet-stream');
  let content=fs.readFileSync(file);
  if(pathname==='/')content=content.toString().replace('<head>','<head><script src="/fixture.js"></script>');
  res.end(content);
});
(async()=>{
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
  const browser=await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true});
  const image=path.join(process.env.TEMP,'linger-first-message-fixture.png');
  fs.writeFileSync(image,Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+j15kAAAAASUVORK5CYII=','base64'));
  try{
    for(const scenario of ['busy','error','sent','group-sent']){
      const mode=scenario==='group-sent'?'sent':scenario;
      const page=await browser.newPage(),errors=[];
      page.setDefaultTimeout(10000);
      page.on('pageerror',e=>errors.push(e.message));
      page.on('console',msg=>{if(['error','warn'].includes(msg.type())&&/TypeError|ReferenceError|Unhandled error|not iterable/.test(msg.text()))errors.push(msg.text());});
      await page.goto('http://127.0.0.1:'+server.address().port,{waitUntil:'networkidle2'});
      await page.evaluate(mode=>window.__mode=mode,mode);
      await page.waitForSelector('.linger-ui-sidebar__new-session[aria-haspopup="menu"]');
      await page.waitForFunction(()=>!!window.lingerDesktopCreateModes);
      if(scenario==='group-sent'){
        await page.click('.linger-ui-sidebar__group-head[data-group-key="c:/projects/first"] .linger-ui-sidebar__group-more');
        await page.click('.linger-ui-sidebar-group-menu .linger-ui-sidebar__group-add');
      }else{
        await page.click('.linger-ui-sidebar__new-session');
        await page.waitForSelector('#linger-desktop-create-menu [data-create-mode="conversation"]', { visible: true });
        await page.click('#linger-desktop-create-menu [data-create-mode="conversation"]');
      }
      await page.waitForSelector('.linger-compose textarea', { visible: true });
      console.log(mode+' compose opened');
      const text='<img src=x onerror=window.__unexpected=true>\n第二行\n\nlast line';
      await page.type('.linger-compose textarea',text);
      assert.equal(await page.$eval('.linger-compose textarea',n=>n.value),text,'Visible compose field receives the complete prompt');
      const file=await page.$('.linger-compose input[type=file]');
      assert.ok(file);
      await file.uploadFile(image);
      await page.waitForFunction(()=>document.querySelectorAll('.linger-compose__shots img').length>0);
      assert.equal(await page.$eval('.linger-compose textarea',n=>n.value),text,'Image upload preserves the prompt');
      console.log(mode+' image ready');
      await page.waitForFunction(()=>!document.querySelector('.linger-compose .linger-btn-pri').disabled);
      await page.$eval('.linger-compose .linger-btn-pri',n=>{n.click();n.click();});
      await page.waitForFunction(()=>window.__responses.get_state.activeSessionId.startsWith('chatgpt-draft-'));
      const id=await page.evaluate(()=>window.__responses.get_state.activeSessionId);
      const creates=()=>page.evaluate(()=>window.__calls.filter(([cmd])=>cmd==='linger_create_chatgpt_desktop_session').length);
      assert.equal(await creates(),1,'Double click creates one chat');
      if(mode==='sent'){
        await page.waitForFunction(()=>localStorage.getItem('linger.sidebar.statusFilter.v1')==='replying');
        assert.equal(await page.$eval('.linger-ui-sidebar__status-chip[aria-checked="true"] .linger-ui-sidebar__status-chip-label',n=>n.textContent),'回复中','First send selects replying before runtime status arrives');
        await page.evaluate(id=>{
          window.__responses.get_state.waitSnapshot.sessionRuntimeStatuses[id]={status:'replying',label:'回复中'};
          window.__emitState();
        },id);
        await page.waitForSelector('.linger-ui-sidebar__item[data-session-id="'+id+'"].active');
        await page.evaluate(()=>window.__emitState());
        assert.equal(await page.evaluate(()=>localStorage.getItem('linger.sidebar.statusFilter.v1')),'replying','Subsequent state sync preserves replying filter');
      }
      if(mode==='busy'){
        await page.waitForFunction(()=>document.body.textContent.includes('第一句已排队'));
        await page.waitForFunction(()=>document.querySelector('.linger-ui-composer__outbox')?.textContent.includes('第二行') || document.body.textContent.includes('last line'));
        assert.equal(await page.evaluate(()=>window.__delivered.length),0);
        await page.evaluate(()=>{window.__mode='sent';window.__emitState();});
        await page.waitForFunction(()=>window.__delivered.length===1);
      }else if(mode==='error'){
        await page.waitForFunction(()=>window.__calls.some(([cmd])=>cmd==='submit_reply'||cmd==='submit_reply_payload'));
        await page.waitForFunction(()=>document.querySelector('.linger-ui-composer__editable')?.innerText.includes('第二行'));
        assert.equal(await page.evaluate(()=>!!window.__unexpected),false,'Recovered prompt is text, not HTML');
        assert.equal(await page.$eval('.linger-ui-composer__editable',n=>n.querySelector('img')),null);
        await page.evaluate(()=>window.__mode='sent');
        await page.waitForSelector('.linger-ui-composer__send-inline');
        await page.click('.linger-ui-composer__send-inline');
        await page.waitForFunction(()=>window.__delivered.length===1);
      }else await page.waitForFunction(()=>window.__delivered.length===1);
      const delivered=await page.evaluate(()=>JSON.parse(JSON.stringify(window.__delivered)));
      assert.equal(delivered.length,1);
      assert.equal(delivered[0].sessionId,id);
      assert.equal(delivered[0].text,text);
      assert.equal(delivered[0].images.length,1,'First image survives queue/draft handoff');
      assert.equal(await creates(),1,'Retry keeps the original created chat');
      assert.deepEqual(errors,[]);
      await page.close();
      console.log('PC first message '+scenario+': exact text/image, one chat, one accepted send, no page errors'+(mode==='sent'?', replying filter and active row located':''));
    }
  }catch(error){
    const page=(await browser.pages()).at(-1);
    console.error(await page.evaluate(()=>({calls:window.__calls?.slice(-8),body:document.body.innerText.slice(-1800)})));
    throw error;
  }finally{await browser.close();server.close();}
})().catch(error=>{console.error(error);process.exitCode=1;server.close();});
