'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path'),os=require('node:os'),http=require('node:http'),cp=require('node:child_process');
const spawn=cp.spawn;cp.spawn=(c,a,o)=>spawn(c,a,{...o,windowsHide:true});require('node:module').syncBuiltinESMExports();
const puppeteer=require(process.env.LINGER_PUPPETEER_PATH||path.join(os.tmpdir(),'linger-mobile-probe/node_modules/puppeteer-core'));
const root=path.resolve(__dirname,'..'),out=path.join(root,'.linger-recon/relay-settings-ui');fs.mkdirSync(out,{recursive:true});let browser;const errors=[];
const server=http.createServer((req,res)=>{
 if(req.url.startsWith('/assets/')){const file=path.basename(req.url.split('?')[0]);if(!['linger-account.js','linger-auth.css','linger-icon.png'].includes(file)){res.statusCode=404;return res.end();}res.setHeader('Content-Type',file.endsWith('.js')?'text/javascript':file.endsWith('.css')?'text/css':'image/png');return res.end(fs.readFileSync(path.join(root,'frontend/assets',file)));}
 res.setHeader('Content-Type','text/html; charset=utf-8');res.end(`<!doctype html><meta charset="utf-8"><meta name="viewport" content="width=device-width"><link rel="stylesheet" href="/assets/linger-auth.css"><script>
window.calls=[];window.state={revision:1,relayOrigin:'https://relay.example.invalid',accounts:[],activeAccountId:null,recoveryRequired:false};window.ops={};window.lose=true;window.__TAURI_INTERNALS__={invoke:async(command,args={})=>{calls.push({command,args:JSON.parse(JSON.stringify(args))});if(command==='mobile_account_list')return JSON.parse(JSON.stringify(state));if(command==='mobile_sync_status')return {e2eeRequired:!!state.required};if(command==='mobile_relay_select'){if(!ops[args.operationId]){if(args.expectedRevision!==state.revision)throw Error('account_revision_conflict');state.relayOrigin=args.origin;state.revision++;ops[args.operationId]=true;}if(lose){lose=false;throw Error('response lost');}return JSON.parse(JSON.stringify(state));}if(command==='mobile_sync_security'){state.required=args.required;return {ok:true};}if(command==='mobile_sync_open_pair')return {opened:true};throw Error(command);}};
</script><script src="/assets/linger-account.js"></script>`);
});
(async()=>{
 await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));browser=await puppeteer.launch({executablePath:process.env.CHROME_PATH||'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true,args:['--no-first-run']});
 for(const width of [1100,390]){
  const page=await browser.newPage();page.on('pageerror',e=>errors.push(e.message));await page.setViewport({width,height:850});await page.goto('http://127.0.0.1:'+server.address().port);await page.waitForFunction(()=>!document.getElementById('linger-auth').hidden);
  await page.waitForFunction(()=>getComputedStyle(document.querySelector('.linger-auth__card')).transform==='none');await page.click('#linger-auth [data-relay]');
  try{await page.waitForSelector('.linger-relay-settings[open]');}catch(error){console.error(await page.evaluate(()=>({calls,dialogs:[...document.querySelectorAll('dialog')].map(n=>n.outerHTML.slice(0,1000))})),errors);throw error;}
  await page.$eval('.linger-relay-settings input[name=origin]',n=>{n.value='https://private.example';n.dispatchEvent(new Event('input'));});
  await page.click('.linger-relay-settings [type=submit]');await page.waitForFunction(()=>document.querySelector('[data-relay-error]').textContent.includes('response lost'));await page.click('.linger-relay-settings [type=submit]');await page.waitForFunction(()=>document.querySelector('[data-relay-error]').textContent.includes('已保存'));
  assert.equal(await page.evaluate(()=>{const c=calls.filter(c=>c.command==='mobile_relay_select');return c.length===2&&c[0].args.operationId===c[1].args.operationId&&c[0].args.expectedRevision===c[1].args.expectedRevision;}),true);
  await page.click('[data-secure-required]');await page.$$eval('.linger-relay-settings button',buttons=>buttons.find(b=>b.textContent==='保存加密要求').click());await page.waitForFunction(()=>state.required===true);await page.$$eval('.linger-relay-settings button',buttons=>buttons.find(b=>b.textContent==='打开手机配对页').click());
  assert.equal(await page.$eval('[data-secure-required]',n=>n.getBoundingClientRect().width<30),true);assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),true);assert.equal(await page.$eval('.linger-relay-settings',n=>n.scrollWidth<=n.clientWidth),true);
  await page.screenshot({path:path.join(out,'settings-'+width+'.png')});assert.equal(await page.evaluate(()=>calls.filter(c=>c.command==='mobile_account_login'||c.command==='update_settings').length),0);await page.close();
 }
 assert.deepEqual(errors,[]);console.log('PASS relay origin UI, stable retry IDs, security policy, pair action, narrow layout and no credential/settings projection writes');
})().catch(e=>{console.error(e);process.exitCode=1;}).finally(async()=>{await browser?.close();server.close();});
