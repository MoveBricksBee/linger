// Real shipped desktop/phone views, isolated IPC and HTTP. No model submissions.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path');
const {spawn}=require('node:child_process');
const puppeteer=require(process.env.LINGER_PUPPETEER_PATH||path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const fixture=fs.readFileSync(path.join(__dirname,'desktop-input-smoke.cjs'),'utf8');
const {server,stub}=new Function('require','__dirname',fixture.slice(0,fixture.indexOf('(async()=>{'))+'\nreturn {server,stub};')(require,__dirname);
const output=path.resolve(process.env.LINGER_QUEUE_SMOKE_OUTPUT || '.linger-recon/replying-queue-first-20261111');
const pause=ms=>new Promise(resolve=>setTimeout(resolve,ms));
function report(results,errors) {
  assert.deepEqual(errors,[]);
  fs.writeFileSync(path.join(output,'result.json'),JSON.stringify({results,errors},null,2));
  console.log(JSON.stringify({results,output}));
}
async function observe(page,selector,text){
  await page.evaluate((selector,text)=>{
    window.__bubbleFlashes=[];
    window.__queueObserver?.disconnect();
    const scan=()=>{if([...document.querySelectorAll(selector)].some(n=>n.textContent.includes(text)))window.__bubbleFlashes.push(text);};
    window.__queueObserver=new MutationObserver(scan);
    window.__queueObserver.observe(document.body,{subtree:true,childList:true,characterData:true});scan();
  },selector,text);
}
(async()=>{
  let browser,mock,mobileRequest;
  const errors=[],results=[];
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
  try{
    browser=await puppeteer.launch({executablePath:process.env.CHROME_PATH||'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true,windowsHide:true,args:['--no-first-run','--disable-gpu']});
    fs.mkdirSync(output,{recursive:true});
    const image=path.join(output,'attachment.png');
    fs.writeFileSync(image,Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+j15kAAAAASUVORK5CYII=','base64'));
    const desktop=await browser.newPage();desktop.on('pageerror',e=>errors.push('desktop: '+e.message));
    await desktop.setViewport({width:1280,height:820});
    await desktop.setRequestInterception(true);
    desktop.on('request',req=>new URL(req.url()).pathname==='/fixture.js'?req.respond({status:200,contentType:'text/javascript',body:stub+`
__responses.get_state.sessions.forEach(s=>{s.messages=[];s.id='chatgpt-'+s.id;});
__responses.get_state.activeSessionId='chatgpt-input-a';
__responses.get_state.waitSnapshot.front=null;
__responses.get_state.waitSnapshot.sessionFronts={};
__responses.get_state.waitSnapshot.sessionQueueCounts={};
__responses.get_state.waitSnapshot.sessionRuntimeStatuses={'chatgpt-input-a':{status:'replying'}};
if(new URLSearchParams(location.search).has('cancel')){
  const session=__responses.get_state.sessions[0];
  session.chatgptTransport='silent';
  session.messages=[{id:'cancel-original-user',role:'user',body:'The original turn',ts:Date.now()-30000}];
}
const originalInvoke=__TAURI_INTERNALS__.invoke;
window.__holdQueue=true;window.__acceptInput=false;
__TAURI_INTERNALS__.invoke=async(cmd,args)=>{
  if(/^submit_reply/.test(cmd)){
    __calls.push([cmd,args]);
    if(args.afterUserMessageId)await new Promise(resolve=>window.__releaseAdvance=resolve);
    else if(__holdQueue)await new Promise(resolve=>window.__releaseQueue=resolve);
    if(__acceptInput){
      __responses.get_state.sessions.find(s=>s.id===args.sessionId).messages.push({id:'accepted-'+args.deliveryId,role:'user',body:args.text,ts:Date.now()});
      __emitState();return true;
    }
    return false;
  }
  return originalInvoke(cmd,args);
};` }):req.continue());
    await desktop.goto('http://127.0.0.1:'+server.address().port,{waitUntil:'networkidle2'});
    const editor='.linger-ui-composer__editable',text='Replying desktop queues without a bubble';
    await desktop.waitForSelector(editor);
    await observe(desktop,'.linger-ui-msg-row.user',text);
    await desktop.$eval(editor,(n,text)=>{n.textContent=text;n.dispatchEvent(new InputEvent('input',{bubbles:true,inputType:'insertText',data:text}));},text);
    await desktop.click('.linger-ui-composer__send-inline');
    await desktop.waitForFunction(()=>typeof __releaseQueue==='function');
    await desktop.waitForSelector('.linger-ui-composer__queue--outbox');
    assert.match(await desktop.$eval('.linger-ui-composer__queue--outbox',n=>n.textContent),new RegExp(text));
    await pause(250);
    assert.deepEqual(await desktop.evaluate(()=>__bubbleFlashes),[],'Pending IPC must never insert a chat bubble');
    assert.equal(await desktop.$eval(editor,n=>n.textContent),'');
    await desktop.screenshot({path:path.join(output,'desktop-pending.png')});
    await desktop.evaluate(()=>{__holdQueue=false;__releaseQueue();});
    await desktop.waitForFunction(()=>JSON.parse(localStorage.getItem('linger.desktopOutbox.v1'))?.['chatgpt-input-a']?.[0]?.deliveryUnknown===false,{timeout:3000});
    assert.deepEqual(await desktop.evaluate(()=>__bubbleFlashes),[],'Busy ACK leaves the question only in the queue');
    await desktop.evaluate(()=>{__queueObserver.disconnect();__acceptInput=true;__responses.get_state.waitSnapshot.sessionRuntimeStatuses={'chatgpt-input-a':{status:'waitingUser'}};__emitState();});
    await desktop.waitForFunction(()=>!document.querySelector('.linger-ui-composer__queue--outbox'),{timeout:6000}).catch(async error=>{
      console.error(JSON.stringify(await desktop.evaluate(()=>({calls:__calls.filter(([c])=>/^submit_reply/.test(c)),storage:localStorage.getItem('linger.desktopOutbox.v1'),html:document.querySelector('.linger-ui-composer__queue--outbox')?.textContent}))));throw error;
    });
    await desktop.waitForFunction(()=>document.querySelectorAll('.linger-ui-msg-row.user').length===1,{timeout:3000});
    const sends=await desktop.evaluate(()=>__calls.filter(([c])=>/^submit_reply/.test(c)).map(([,a])=>a));
    assert.equal(sends.length,2);assert.equal(sends[0].deliveryId,sends[1].deliveryId);
    results.push('desktop: immediate queue, no transient bubble, original ID, accepted once');

    await desktop.goto('http://127.0.0.1:'+server.address().port+'/?cancel',{waitUntil:'networkidle2'});
    const queuedText='Send this after cancelling the wait';
    const cancel='.linger-ui-typing-cancel-hit';
    await desktop.waitForSelector(editor);
    await observe(desktop,'.linger-ui-msg-row.user',queuedText);
    await desktop.$eval(editor,(n,text)=>{n.textContent=text;n.dispatchEvent(new InputEvent('input',{bubbles:true,inputType:'insertText',data:text}));},queuedText);
    await desktop.click('.linger-ui-composer__send-inline');
    await desktop.waitForFunction(()=>typeof __releaseQueue==='function');
    await desktop.waitForSelector(cancel+'[title="取消等待并发送待发消息"]',{visible:true,timeout:5000});
    await desktop.click(cancel);
    await desktop.waitForSelector(cancel+'[title="结束当前回复并发送？"]');
    await desktop.click(cancel);
    await desktop.waitForSelector(cancel+'[aria-disabled="true"]');
    assert.equal(await desktop.evaluate(()=>__calls.filter(([cmd])=>/^submit_reply/.test(cmd)).length),1,'Cancel must wait for the in-flight receipt');
    await desktop.evaluate(()=>{__holdQueue=false;__releaseQueue();});
    await desktop.waitForFunction(()=>typeof __releaseAdvance==='function',{timeout:3000});
    const advanced=await desktop.evaluate(()=>__calls.filter(([cmd])=>/^submit_reply/.test(cmd)));
    assert.equal(advanced.length,2);
    assert.equal(advanced[1][0],'submit_reply_payload');
    assert.equal(advanced[1][1].deliveryId,advanced[0][1].deliveryId);
    assert.equal(advanced[1][1].afterUserMessageId,'cancel-original-user');
    assert.deepEqual(await desktop.evaluate(()=>__bubbleFlashes),[],'The next user bubble still needs an accepted receipt');
    await desktop.evaluate(()=>{__acceptInput=true;__releaseAdvance();});
    await desktop.waitForFunction(()=>!document.querySelector('.linger-ui-composer__queue--outbox'));
    await desktop.waitForFunction(text=>[...document.querySelectorAll('.linger-ui-msg-row.user')].filter(n=>n.textContent.includes(text)).length===1,{},queuedText);
    assert.equal(await desktop.evaluate(()=>__calls.some(([cmd])=>cmd==='stop_session'||cmd==='append_message')),false,'Cancel must keep the original conversation open');
    results.push('desktop: confirmed cancel waits for in-flight receipt and sends the same queue head once');
    if(process.argv.includes('--desktop-only')){
      report(results,errors);
      return;
    }

    mock=spawn(process.execPath,[path.join(__dirname,'mobile-ui-mock.cjs')],{env:{...process.env,LINGER_MOBILE_MOCK_PORT:'0'},windowsHide:true,stdio:['ignore','pipe','pipe']});
    const origin=await new Promise((resolve,reject)=>{let log='';const timer=setTimeout(()=>reject(Error(log)),10000);mock.once('error',e=>{clearTimeout(timer);reject(e);});mock.stdout.on('data',b=>{log+=b;const m=log.match(/http:\/\/127\.0\.0\.1:\d+/);if(m){clearTimeout(timer);resolve(m[0]);}});});
    const phone=await browser.newPage();phone.on('pageerror',e=>errors.push('phone: '+e.message));
    await phone.setViewport({width:390,height:844,isMobile:true,hasTouch:true});
    await phone.setRequestInterception(true);
    phone.on('request',req=>new URL(req.url()).pathname==='/api/reply'?(mobileRequest=req):req.continue());
    await phone.goto(origin+'/#k=mock',{waitUntil:'networkidle2'});
    await phone.$eval('.session-item[data-session-id="s3"]',n=>n.click());
    await phone.waitForFunction(()=>!document.getElementById('chat-screen').hidden);
    for(const outcome of ['queued','rejected','unknown']){
      const prompt='Phone queue without flashing '+outcome;
      mobileRequest=null;
      await observe(phone,'#messages .msg-user',prompt);
      await phone.$eval('#input',(n,text)=>{n.value=text;n.dispatchEvent(new Event('input',{bubbles:true}));},prompt);
      if(outcome!=='unknown'){
        const upload=await phone.$('#attach-input');await upload.uploadFile(image);await upload.dispose();
        await phone.waitForSelector('#attach-strip .attach-chip');
      }
      await phone.click('#send-btn');
      for(let i=0;i<100&&!mobileRequest;i++)await pause(20);
      assert.ok(mobileRequest,'Submission reaches the backend');
      assert.equal(JSON.parse(mobileRequest.postData()).images.length,1,'Queued questions preserve the attachment, including the restored failed draft');
      await phone.waitForSelector('#outbox:not([hidden])');
      assert.match(await phone.$eval('#outbox',n=>n.textContent),new RegExp(prompt));
      assert.equal(await phone.$eval('#input',n=>n.value),'');
      assert.equal(await phone.$eval('#outbox .outbox-item:last-child .outbox-remove',n=>n.disabled),true,'In-flight queue cannot be edited or withdrawn');
      await pause(300);
      assert.deepEqual(await phone.evaluate(()=>__bubbleFlashes),[]);
      if(outcome==='queued'){
        await phone.screenshot({path:path.join(output,'phone-pending.png')});
        await mobileRequest.continue();
        await phone.waitForFunction(()=>document.querySelector('#send-btn').getAttribute('aria-busy')==='false');
        await phone.waitForFunction(()=>document.querySelector('#outbox')?.textContent.includes('Phone queue without flashing queued'));
        assert.equal(await phone.$$('.outbox-item').then(ns=>ns.length),1,'Queued response and frame must not duplicate the local intent');
      }else{
        await mobileRequest.respond({status:200,contentType:'application/json',body:JSON.stringify(outcome==='unknown'?{ok:false,deliveryUnknown:true}:{ok:false,deliveryRejected:true,error:'fixture rejection'})});
        await phone.waitForFunction(()=>document.getElementById('send-btn').getAttribute('aria-busy')==='false');
        if(outcome==='rejected'){
          assert.equal(await phone.$eval('#input',n=>n.value),prompt,'Definite rejection restores the draft');
          assert.equal(await phone.$$('#attach-strip .attach-chip').then(ns=>ns.length),1,'Definite rejection restores its image');
        }
        else assert.equal(await phone.$eval('#input',n=>n.value),'','Unknown receipt never restores a resendable draft');
      }
      assert.deepEqual(await phone.evaluate(()=>__bubbleFlashes),[],'No optimistic bubble across '+outcome);
      results.push('phone: '+outcome+' stays outside chat history');
    }
    report(results,errors);
  }finally{
    if(mobileRequest&&!mobileRequest.isInterceptResolutionHandled())await mobileRequest.abort().catch(()=>{});
    if(browser)await browser.close();
    await new Promise(resolve=>server.close(resolve));
    if(mock&&mock.exitCode===null){mock.kill();await new Promise(resolve=>mock.once('exit',resolve));}
  }
})().catch(e=>{console.error(e.stack);process.exitCode=1;});
