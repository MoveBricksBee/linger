// Shipped desktop UI: configuration errors must never replace the chat.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const fixture = fs.readFileSync(path.join(__dirname, 'desktop-input-smoke.cjs'), 'utf8');
const {server, stub} = new Function('require', '__dirname', fixture.slice(0, fixture.indexOf('(async()=>{')) + '\nreturn {server,stub};')(require, __dirname);
const setup = `
localStorage.setItem('linger:client-engine', 'cursor');
__responses.get_state.sessions = [{id:'rules-fixture',platform:'cursor',title:'Rules fixture',messages:[]}];
__responses.get_state.activeSessionId = 'rules-fixture';
__responses.get_state.waitSnapshot.sessionRuntimeStatuses = {'rules-fixture':{status:'waitingUser'}};
__responses.get_state.rulesStatus = {status:'error',workspace:'C:/rules-fixture',timestamp:1,
 message:'Automatic configuration failed',deploymentError:'EACCES: fixture directory is read-only'};
const originalInvoke = __TAURI_INTERNALS__.invoke;
window.__ruleWrites = 0;
__TAURI_INTERNALS__.invoke = async (cmd,args) => {
 if(cmd === 'write_rules') {
  __calls.push([cmd,args]);
  __ruleWrites++;
  await new Promise(resolve => setTimeout(resolve,150));
  if(__ruleWrites === 1)throw new Error('EACCES: fixture directory is read-only');
  __responses.get_state.rulesStatus = {status:'ok',timestamp:Date.now(),workspace:'C:/rules-fixture'};
  __emitState();
  return 'C:/rules-fixture/.cursor/rules/linger.mdc';
 }
 return originalInvoke(cmd,args);
};`;
(async () => {
 await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
 const browser = await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true,args:['--no-first-run','--disable-gpu']});
 try {
  const page = await browser.newPage(), errors = [];
  page.setDefaultTimeout(10000);
  page.on('pageerror', error => errors.push(error.message));
  await page.setRequestInterception(true);
  page.on('request', request => request.url().endsWith('/fixture.js') ? request.respond({status:200,contentType:'text/javascript',body:stub+setup}) : request.continue());
  await page.goto('http://127.0.0.1:'+server.address().port, {waitUntil:'networkidle2'});
  await page.waitForSelector('.linger-ui-composer__editable');
  const ruleRow = () => page.$$('.linger-env-status__row').then(async rows => {
   for(const row of rows)if((await row.evaluate(node => node.textContent)).includes('规则'))return row;
   throw new Error('Rules retry row was not rendered');
  });
  await page.waitForSelector('.linger-ui-msgs-empty');
  assert.ok(!(await page.$eval('.linger-ui-msgs', node=>node.textContent)).includes('协议未部署'));
  let row = await ruleRow();
  assert.match(await row.evaluate(node=>node.textContent), /重试/);
  await row.evaluate(node=>node.click());
  await page.waitForFunction(()=>__ruleWrites===1).catch(async error=>{
   console.error(await page.evaluate(()=>({calls:__calls.slice(-10).map(([cmd])=>cmd),rows:[...document.querySelectorAll('.linger-env-status__row')].map(node=>node.textContent)})));throw error;
  });
  // Failure details live in the status tooltip; toast delivery may be native.
  await page.waitForFunction(()=>[...document.querySelectorAll('.linger-env-status__row')].some(node=>(node.title||node.dataset.lingerTitle||'').includes('EACCES')));
  assert.equal(await page.evaluate(()=>__ruleWrites), 1);
  // Error remains actionable and the composer remains present after a failed retry.
  await page.waitForFunction(()=>!document.querySelector('.linger-env-status__row--loading'));
  assert.ok(await page.$('.linger-ui-composer__editable'));
  row = await ruleRow();
  await row.evaluate(node=>node.click());
  await page.waitForFunction(()=>[...document.querySelectorAll('.linger-env-status__row--ok')].some(node=>node.textContent.includes('规则')));
  assert.equal(await page.evaluate(()=>__ruleWrites), 2);
  // A subsequent backend error must not hide existing replies or stop state updates.
  await page.evaluate(()=>{
   __responses.get_state.rulesStatus={status:'missing',timestamp:Date.now(),message:'Pending automatic setup'};
   __responses.get_state.sessions[0].messages=[{id:'reply-rules',role:'assistant',ts:Date.now(),body:'AI 回复仍然正常显示'}];
   __emitState();
  });
  await page.waitForFunction(()=>document.querySelector('.linger-ui-msgs')?.textContent.includes('AI 回复仍然正常显示'));
  for(const status of ['missing','error','conflict','ok']) {
   await page.evaluate(status=>{
    __responses.get_state.sessions[0].messages=[];
    __responses.get_state.rulesStatus={status,timestamp:Date.now(),peers:[]};__emitState();
   }, status);
   await page.waitForSelector('.linger-ui-msgs-empty');
   assert.ok(!(await page.$eval('.linger-ui-msgs', node=>node.textContent)).includes('协议未部署'), status+' must not gate chat');
  }
  assert.equal(await page.evaluate(()=>__calls.filter(([cmd])=>cmd==='resolve_exclusive_wait').length),0,'No automatic removal of conflicting MCPs');
  assert.deepEqual(errors, []);
  console.log(JSON.stringify({ok:true,tests:'empty chat, failed retry, successful recovery, incoming replies, missing/error/conflict/ok states'}));
 } finally { await browser.close();server.close();server.closeAllConnections(); }
})().catch(error=>{console.error(error);process.exitCode=1;server.close();server.closeAllConnections();});
