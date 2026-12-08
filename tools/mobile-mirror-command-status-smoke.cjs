// Shipped phone shell, isolated HTTP/SSE, no model prompts or desktop mutations.
'use strict';
const assert = require('node:assert/strict'), fs = require('node:fs'), path = require('node:path');
const http = require('node:http'), {pathToFileURL} = require('node:url');
const cp = require('node:child_process'), spawn = cp.spawn;
cp.spawn = (command, args, options) => spawn(command, args, {...options, windowsHide:true});
require('node:module').syncBuiltinESMExports();
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const fixture = fs.readFileSync(path.join(__dirname, 'mobile-turn-state-smoke.cjs'), 'utf8');
const setup = fixture.slice(0, fixture.indexOf('(async()=>'));
const host = new Function('require', '__dirname', setup + `
  return {server,streams,emit,errors,failedAssets,
    configure(map){files=map;engine='chatgpt';messages=[{id:'command-question',role:'user',body:'检查命令执行状态',ts:Date.parse('2026-11-04T00:00:00Z')}];}, sid};`)(require, __dirname);
const command = (id, status, exitCode, script = 'echo ' + id, output = '') => ({
  bubbleId:'codex-item-' + id, kind:'tool', label:'run_terminal_command_v2', status,
  detail:script, expandable:true, createdAt:'2026-11-05T00:00:00Z',
  facet:{type:'chatgpt',activity:'command',command:script,exitCode,outputEmpty:!output.trim(),shell:'pwsh.exe'},
});
let browser;
(async()=>{
  const {phoneSourceFiles} = await import(pathToFileURL(path.resolve(__dirname, '../relay/phone-shell.mjs')).href);
  host.configure(phoneSourceFiles());
  const rows = [command('ok','completed',0), command('bad','error',7,'node missing.cjs','Cannot find module'),
    command('empty','error',1,'rg absent file.txt'), command('active','loading',null), command('stop','cancelled',null)];
  host.emit(rows);
  await new Promise(resolve=>host.server.listen(0,'127.0.0.1',resolve));
  browser = await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true});
  const page = await browser.newPage(); page.setDefaultTimeout(15000);
  page.on('pageerror',error=>host.errors.push(error.message));
  await page.setViewport({width:390,height:844,isMobile:true,hasTouch:true});
  await page.evaluateOnNewDocument(()=>{
    const scope=JSON.stringify([location.origin,'fixture-user','turn-fixture']);
    localStorage.setItem('linger.partition.'+scope+'.linger.mobile.clientEngine.v1','chatgpt');
  });
  await page.goto('http://127.0.0.1:'+host.server.address().port+'/#k=fixture',{waitUntil:'domcontentloaded'});
  const tap=selector=>page.$eval(selector,node=>node.click());
  await page.waitForSelector('.session-item[data-session-id="'+host.sid+'"]');
  await tap('.session-item[data-session-id="'+host.sid+'"]');
  await page.waitForSelector('#chat-screen:not([hidden])');
  await page.waitForFunction(()=>document.querySelector('#turn-live .turn-live-outcomes')?.textContent.includes('1 条命令进行中'));
  const summary=await page.$eval('#turn-live .turn-live-outcomes',node=>node.textContent);
  assert.equal(summary,'1 条命令完成 · 1 条搜索无匹配 · 1 条命令未成功 · 1 条命令已停止 · 1 条命令进行中');
  for(const [id,label,dot] of [['ok','命令成功 · 退出码 0','completed'],['bad','命令未成功 · 退出码 7','error'],
    ['empty','搜索无匹配 · 退出码 1','no-match'],['active','命令未完成','loading'],['stop','已停止命令','cancelled']]){
    const row='#turn-live [data-step-id="codex-item-'+id+'"]';
    assert.ok((await page.$eval(row+' summary',node=>node.textContent)).includes(label),id);
    assert.equal(await page.$eval(row,node=>node.dataset.state),dot,id+' uses the presented outcome for its indicator');
  }
  for(const width of [320,390,430]){
    await page.setViewport({width,height:844,isMobile:true,hasTouch:true});
    assert.ok(await page.$eval('#turn-live',node=>node.scrollWidth<=node.clientWidth+1),'No overflow at '+width);
  }
  // Opening a body can supply an exit code absent from the initial metadata.
  // The collapsed label must agree with the expanded result, including cache hits.
  const late=await page.evaluate(async()=>{
    const step={bubbleId:'codex-item-late',kind:'tool',status:'completed',revision:'v1',facet:{type:'chatgpt',activity:'command',command:'false'}};
    let calls=0;
    const options={composerId:'late-fixture',request:async()=>{calls++;return {text:'false\n\nfailed',revision:'v1',nextOffset:13,totalChars:13,done:true,
      terminal:{commandStart:0,commandChars:5,outputStart:7,outputChars:6,exitCode:9}};}};
    const mount=document.createElement('div');document.body.append(mount);
    const open=async()=>{const row=window.lingerFormat.renderStep(step,options);mount.replaceChildren(row);row.open=true;
      for(let i=0;i<100&&!row.textContent.includes('退出码 9');i++)await new Promise(resolve=>setTimeout(resolve,10));
      return {summary:row.querySelector('summary').textContent,body:row.textContent};};
    const first=await open(),second=await open();mount.remove();return {first,second,calls};
  });
  assert.ok(late.first.summary.includes('退出码 9'));assert.ok(late.second.summary.includes('退出码 9'));assert.equal(late.calls,1);
  host.emit(rows.map(row=>row.bubbleId==='codex-item-active'?command('active','completed',0):row));
  await page.waitForFunction(()=>document.querySelector('#turn-live .turn-live-outcomes').textContent.startsWith('2 条命令完成'));
  // A settled process folds into its summary; reopen it through the real
  // disclosure control before checking per-command badges.
  if(await page.$('#turn-live.collapsed .turn-live-head'))await tap('#turn-live .turn-live-head');
  if(await page.$('#turn-live .turn-done-more'))await tap('#turn-live .turn-done-more');
  await page.waitForFunction(()=>document.querySelector('#turn-live [data-step-id="codex-item-ok"] .turn-step-state')?.textContent==='成功');
  const out=path.resolve(__dirname,'../.linger-recon/phone-command-20261105');fs.mkdirSync(out,{recursive:true});
  await page.screenshot({path:path.join(out,'phone-command-status.png'),fullPage:true});
  assert.deepEqual(host.errors,[]);assert.deepEqual(host.failedAssets,[]);
  console.log('PASS: real phone shell shows success/failure/no-match/running/stopped independently, counts mixed results, updates after completion, fits 320/390/430px, and keeps loaded/cached body labels consistent.');
})().catch(error=>{console.error(error.stack);process.exitCode=1;}).finally(async()=>{
  if(browser)await browser.close();for(const stream of host.streams)stream.end();host.server.closeAllConnections();
  await new Promise(resolve=>host.server.close(resolve));
});
