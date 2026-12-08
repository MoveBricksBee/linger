// Focused real-browser regression for the shipped uncertain-delivery recovery.
// Uses isolated fixture chats; never connects to the native desktop or models.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path');
const {chromium,webkit}=require(process.env.LINGER_PLAYWRIGHT_MODULE||(process.platform==='win32'?'D:/Python/Lib/site-packages/playwright/driver/package':'playwright'));
const fixture=fs.readFileSync(path.join(__dirname,'desktop-input-smoke.cjs'),'utf8');
const {server,stub}=new Function('require','__dirname',fixture.slice(0,fixture.indexOf('(async()=>{'))+'\nreturn {server,stub};')(require,__dirname);
const useWebkit=process.argv.includes('--webkit');
const mac=useWebkit||process.argv.includes('--mac')||process.platform==='darwin';
const chrome=process.env.CHROME_PATH||(process.platform==='win32'?'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe':process.platform==='darwin'?'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome':null);
const output=path.resolve(process.argv.slice(2).find(arg=>!arg.startsWith('--'))||('.linger-recon/queued-send-review-20261105/desktop-'+(useWebkit?'webkit-mac':mac?'mac':'windows')));
const originalId='desktop-unknown-original';
const seed={ 'input-a':[{_key:'uncertain-1',type:'text',draft:'核验界面增加进度交互',images:[{name:'reference.png',mimeType:'image/png',data:'AA=='}],deliveryId:originalId,deliveryUnknown:true}] };
(async()=>{
 let browser;
 await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
 try{
  browser=await (useWebkit?webkit:chromium).launch({headless:true,...(!useWebkit&&chrome?{executablePath:chrome}:{})});
  const page=await browser.newPage({viewport:{width:1280,height:820},...(mac?{userAgent:'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 Version/17.0 Safari/605.1.15'}:{})}),errors=[],results=[];
  page.on('pageerror',error=>{errors.push(error.message);console.error(error.stack);});
  await page.route('**/fixture.js',route=>route.fulfill({status:200,contentType:'text/javascript',body:stub+`
localStorage.setItem('linger.desktopOutbox.v1',${JSON.stringify(JSON.stringify(seed))});
__responses.get_state.sessions.forEach(row=>row.platform='chatgpt');
window.__sendResult='unknown';const originalInvoke=__TAURI_INTERNALS__.invoke;
__TAURI_INTERNALS__.invoke=async(cmd,args)=>{
 if(cmd==='reply_delivery_status'){
  __calls.push([cmd,args]);if(window.__holdQueue)await new Promise(resolve=>window.__releaseQueue=resolve);
  if(window.__sendResult==='cancelled')return {ok:false,deliveryCancelled:true,error:'原消息已在发送前取消'};
  return window.__sendResult==='accepted'?{ok:true,accepted:true}:{ok:false,deliveryUnknown:true};
 }
 if(/^submit_reply/.test(cmd)){
  __calls.push([cmd,args]);
  if(window.__holdQueue)await new Promise(resolve=>window.__releaseQueue=resolve);
  if(window.__sendResult==='accepted')return true;
  if(window.__sendResult==='cancelled')return {ok:false,deliveryCancelled:true,error:'原消息已在发送前取消'};
  if(args.deliveryId===${JSON.stringify(originalId)}||window.__sendResult==='unknown')throw Error('[delivery_unknown] fixture lost original ACK');
  return true;
 }
 return originalInvoke(cmd,args);
};
` }));
  await page.goto('http://127.0.0.1:'+server.address().port,{waitUntil:'networkidle'});
  await page.waitForSelector('.linger-ui-composer__queue-restart',{timeout:10000});
  const sends=()=>page.evaluate(()=>JSON.parse(JSON.stringify(__calls.filter(([cmd])=>/^submit_reply/.test(cmd)))));
  const queries=()=>page.evaluate(()=>JSON.parse(JSON.stringify(__calls.filter(([cmd])=>cmd==='reply_delivery_status'))));
  const head=()=>page.evaluate(async()=>JSON.parse(JSON.stringify((await import('/assets/sessionStore-CmvC1bsE.js')).t().outbox_by_session['input-a']?.[0]||null)));
  assert.equal((await sends()).length,0,'Unknown heads never auto-submit');
  assert.match(await page.$eval('.linger-ui-composer__queue--outbox .linger-ui-composer__queue-header',el=>el.textContent),/待核对，请先处理/);
  const visible=await page.$eval('.linger-ui-composer__queue-restart',el=>{const r=el.getBoundingClientRect();return r.width>0&&r.right<=innerWidth&&r.left>=0;});
  assert.equal(visible,true,'Recovery is visible without hovering the queue');results.push('visible paused recovery');
  fs.mkdirSync(output,{recursive:true});
  await page.screenshot({path:path.join(output,'paused.png')});
  await page.click('button[title="核对发送状态"]');
  await page.waitForFunction(()=>__calls.some(([cmd])=>cmd==='reply_delivery_status'));
  assert.equal((await head()).deliveryId,originalId);assert.equal((await head()).deliveryUnknown,true);
  results.push('status check retains original intent');
  const before=(await sends()).length;
  await page.click('.linger-ui-composer__queue-restart');
  assert.match(await page.$eval('.linger-ui-composer__queue-restart',el=>el.textContent),/确认未发送/);
  await page.screenshot({path:path.join(output,'confirmation.png')});
  assert.equal((await sends()).length,before,'First click only explains the decision');results.push('first click requires explicit unsent confirmation');
  await page.click('.linger-ui-composer__queue-restart');
  await page.waitForFunction(async original=>{
   const h=(await import('/assets/sessionStore-CmvC1bsE.js')).t().outbox_by_session['input-a']?.[0];
   return h?.deliveryId!==original&&!h?._lingerRestarting;
  },originalId);
  const replacement=await head();
  assert.notEqual(replacement.deliveryId,originalId);assert.equal(replacement.deliveryUnknown,true);
  assert.deepEqual(replacement.replacedDeliveryIds,[originalId]);
  const calls=await sends();assert.equal(calls.length,before+1,'Only the confirmed replacement is submitted');
  assert.equal((await queries()).length,2,'Both original receipt checks are read-only');
  assert.deepEqual(calls.at(-1)[1].images,replacement.images);
  results.push('replacement keeps image and original receipt audit');
  const stored=await page.evaluate(()=>JSON.parse(localStorage.getItem('linger.desktopOutbox.v1'))['input-a'][0]);
  assert.equal(stored._lingerRestarting,undefined);assert.equal(stored._lingerRetryConfirmation,undefined);
  assert.equal(stored.deliveryId,replacement.deliveryId);results.push('reload excludes transient locks and confirmation');
  await page.evaluate(()=>{window.__sendResult='accepted';});
  await page.click('.linger-ui-composer__queue-restart');
  await page.click('.linger-ui-composer__queue-restart');
  await page.waitForFunction(async()=>!(await import('/assets/sessionStore-CmvC1bsE.js')).t().outbox_by_session['input-a']?.length);
  const finalCalls=await sends();assert.equal(finalCalls.length,calls.length);
  assert.equal((await queries()).at(-1)[1].deliveryId,replacement.deliveryId,'Late accepted receipt removes head without another submission');
  results.push('late accepted receipt wins');
  await page.evaluate(async()=>{
    window.__sendResult='unknown';window.__holdQueue=true;
    const store=(await import('/assets/sessionStore-CmvC1bsE.js')).t();
    store.enqueueAction('input-a',{type:'text',draft:'为客户反馈分析智能体生成描述与封面图',deliveryId:'failed-modern-picker',sendError:'ChatGPT 模型选择器尚未就绪；内容已保留'});
  });
  await page.waitForSelector('[aria-label="检查发送状态"]');
  const beforeCheck=(await sends()).length, beforeQueries=(await queries()).length;
  await page.focus('[aria-label="检查发送状态"]');
  await page.keyboard.press('Enter');
  await page.waitForSelector('[aria-label="检查发送状态"][aria-busy="true"]',{timeout:5000});
  assert.equal(await page.$eval('[aria-label="重试发送"]',n=>n.disabled),true);
  await page.screenshot({path:path.join(output,'checking.png')});
  const shellStyle=await page.locator('.linger-ui-app-shell').getAttribute('style');
  await page.evaluate(async()=>{const themes=await import('/assets/colorTheme-CIeXqpaX.js');const theme=themes.t.find(t=>t.id==='midnight')||themes.t.find(t=>t.id!=='daylight');const tokens=themes.r(theme.id);for(const [key,value] of Object.entries(tokens))document.documentElement.style.setProperty(key,value);for(const n of document.querySelectorAll('.linger-ui-app-shell,.linger-ui-main,.linger-ui-composer'))for(const [key,value] of Object.entries(tokens))n.style.setProperty(key,value);});
  await page.screenshot({path:path.join(output,'checking-dark.png')});
  await page.locator('.linger-ui-app-shell').evaluate((n,style)=>n.setAttribute('style',style||''),shellStyle);
  await page.emulateMedia({reducedMotion:'reduce'});
  assert.equal(await page.locator('.linger-queue-action__orbit.is-active').evaluate(n=>getComputedStyle(n).animationName),'none');
  await page.emulateMedia({reducedMotion:'no-preference'});
  await page.evaluate(()=>{document.querySelector('[aria-label="检查发送状态"]').click();__holdQueue=false;__releaseQueue();});
  await page.waitForSelector('[aria-label="检查发送状态"][aria-busy="false"]');
  assert.equal((await sends()).length,beforeCheck);
  assert.equal((await queries()).length,beforeQueries+1);
  assert.match((await head()).sendError,/模型选择器/);
  results.push('failed-head check shows live loading, blocks double click and never submits');
  await page.emulateMedia({reducedMotion:'reduce'});
  await page.setViewportSize({width:640,height:820});
  const fits=await page.$eval('.linger-queue-recovery',n=>{const r=n.getBoundingClientRect();return r.left>=0&&r.right<=innerWidth;});
  assert.equal(fits,true);
  await page.screenshot({path:path.join(output,'compact-reduced-motion.png')});
  await page.setViewportSize({width:1280,height:820});
  await page.emulateMedia({reducedMotion:'no-preference'});
  await page.evaluate(()=>{__sendResult='accepted';__holdQueue=true;});
  await page.click('[aria-label="重试发送"]');
  await page.waitForSelector('[aria-label="重试发送"][aria-busy="true"]');
  await page.screenshot({path:path.join(output,'retrying.png')});
  await page.evaluate(()=>{document.querySelector('[aria-label="重试发送"]').click();__holdQueue=false;__releaseQueue();});
  await page.waitForFunction(async()=>!(await import('/assets/sessionStore-CmvC1bsE.js')).t().outbox_by_session['input-a']?.length);
  assert.equal((await sends()).length,beforeCheck+1);
  assert.equal((await sends()).at(-1)[1].deliveryId,'failed-modern-picker');
  results.push('retry keeps both controls stable, submits once with original ID and clears after acceptance');
  const beforeCancellation=(await sends()).length;
  await page.evaluate(async()=>{
    __sendResult='cancelled';
    const store=(await import('/assets/sessionStore-CmvC1bsE.js')).t();
    store.enqueueAction('input-a',{type:'text',draft:'已取消的投递',deliveryId:'cancelled-before-send',deliveryUnknown:true});
  });
  await page.click('button[title="核对发送状态"]');
  await page.waitForFunction(async()=>!(await import('/assets/sessionStore-CmvC1bsE.js')).t().outbox_by_session['input-a']?.length);
  assert.equal((await sends()).length,beforeCancellation);
  assert.equal((await queries()).at(-1)[1].deliveryId,'cancelled-before-send');
  await page.evaluate(async()=>{
    const store=(await import('/assets/sessionStore-CmvC1bsE.js')).t();
    store.enqueueAction('input-a',{type:'text',draft:'另一个已取消的投递',deliveryId:'cancelled-retry',sendError:'原消息可查询'});
  });
  await page.click('[aria-label="重试发送"]');
  await page.waitForFunction(async()=>!(await import('/assets/sessionStore-CmvC1bsE.js')).t().outbox_by_session['input-a']?.length);
  assert.equal((await sends()).length,beforeCancellation+1);
  assert.equal((await sends()).at(-1)[1].deliveryId,'cancelled-retry');
  results.push('cancelled receipt retires exactly its head on status check or same-ID retry');
  const cancelledPayload=await page.evaluate(async()=>{
    const store=(await import('/assets/sessionStore-CmvC1bsE.js')).t();
    try {
      await store.submitReplyPayload('input-a','已取消的图片投递',[{name:'reference.png',mimeType:'image/png',data:'AA=='}],'cancelled-payload');
      return null;
    } catch (error) {
      return {cancelled:error.deliveryCancelled,message:error.message};
    }
  });
  assert.deepEqual(cancelledPayload,{cancelled:true,message:'原消息已在发送前取消'});
  assert.equal((await sends()).at(-1)[1].deliveryId,'cancelled-payload');
  results.push('direct desktop submission reports cancellation instead of acceptance');
  assert.deepEqual(errors,[]);
  fs.mkdirSync(output,{recursive:true});
  await page.screenshot({path:path.join(output,'recovered.png')});
  fs.writeFileSync(path.join(output,'report.json'),JSON.stringify({ok:true,results,modelPromptsSent:0,nativeViewportChanged:false},null,2));
  console.log(JSON.stringify({ok:true,engine:useWebkit?'webkit-mac-fixture':mac?'mac-chromium-fixture':'windows-chromium',results,modelPromptsSent:0}));
 }finally{await browser?.close();await new Promise(resolve=>server.close(resolve));}
})().catch(error=>{console.error(error.stack);process.exitCode=1;});
