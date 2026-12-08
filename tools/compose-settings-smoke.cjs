// Exercise creation settings in the shipped dialog without any native client or model turn.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path'), http = require('node:http');
const cp = require('node:child_process'), spawn = cp.spawn;
cp.spawn = (command, args, options) => spawn(command, args, { ...options, windowsHide: true });
require('node:module').syncBuiltinESMExports();
const puppeteer = require(process.env.LINGER_PUPPETEER_MODULE ||
  path.join(require('node:os').tmpdir(), 'linger-mobile-probe/node_modules/puppeteer-core'));
const assets = path.join(__dirname, '../frontend/assets');
const output = path.join(__dirname, '../.linger-recon/compose-settings');
fs.mkdirSync(output, {recursive:true});
const server = http.createServer((req,res) => {
  const name = new URL(req.url,'http://fixture').pathname.slice(1);
  if (['linger-compose.js','linger-compose.css','linger-interactions.js','linger-interactions.css'].includes(name)) {
    res.setHeader('content-type',name.endsWith('.js')?'text/javascript':'text/css');
    return res.end(fs.readFileSync(path.join(assets,name)));
  }
  res.setHeader('content-type','text/html; charset=utf-8');
  res.end(`<!doctype html><html><head><meta charset="utf-8"><link rel="stylesheet" href="/linger-compose.css"><style>
  :root{--linger-ui-bg:#0d1021;--linger-ui-text:#e8eaf5;--linger-ui-text-muted:#9ba4c4;--linger-ui-border:#292d4b;--linger-ui-overlay:#080a16bb;--linger-ui-accent:#8c78ff}body{background:#111426;font:14px system-ui}.linger-btn-pri,.linger-btn-sec{padding:12px 20px;background:#8c78ff;color:#fff;border:0;border-radius:8px}</style></head><body><script>
  window.calls=[];window.created=[];window.fail=false;window.prefFail=false;window.delay=0;window.emptyModes=false;window.protocolDefault=false;
  window.catalogScopes={desktop:'desktop-account-a',silent:'silent-account-a'};
  window.holdCatalog='';window.catalogSuffix='';window.catalogResponses=[];
  window.__TAURI_INTERNALS__={invoke:async(cmd,args={})=>{
    calls.push([cmd,structuredClone(args)]);
    if(cmd==='linger_workspace_branches')return {};
    if(cmd==='get_recent_workspaces')return ['C:/projects/fixture'];
    if(cmd==='linger_compose_catalog'||cmd==='linger_cursor_compose_models'){
      const engine=args.engine||'cursor',channel=engine==='chatgpt'?args.transport:'cli';
      const catalogScope=catalogScopes[channel],suffix=catalogSuffix;
      if(catalogScope&&args.cachedScope===catalogScope)return {ok:true,catalogScope,unchanged:true};
      if(holdCatalog===channel)await new Promise(resolve=>window.releaseCatalog=resolve);
      const wait=delay,shouldFail=fail,noModes=emptyModes;await new Promise(r=>setTimeout(r,wait));
      if(shouldFail)throw Error('fixture catalog offline');
      if(catalogScope)catalogResponses.push({channel,suffix});
      return {ok:true,engine,catalogScope,model:protocolDefault?'':engine+'-'+channel+'-a',defaultModel:engine+'-'+channel+'-b',mode:'plan',effort:'low',modes:engine==='claude'&&!noModes?[{id:'default',name:'正常'},{id:'plan',name:'Plan'},{id:'agent-special',name:'Agent Custom'}]:[],
        models:(engine==='claude'?['a','b','c']:['a','b']).map(id=>({id:engine+'-'+channel+'-'+id,label:engine+' '+id+suffix,effortHeading:engine==='claude'?'Effort':undefined,efforts:id==='c'?[]:id==='a'?[{id:'max',label:'Max'},{id:'low',label:'轻度',default:true},{id:'ultra',label:'Ultra'}]:[{id:'high',label:'高',default:true}],params:engine==='chatgpt'?[{id:'serviceTier',name:'原生速度字段',values:[{value:'standard',label:'标准'},{value:'priority',label:'快速',description:'1.5 倍速，增加使用量',default:true}]}]:engine==='claude'&&id==='a'?[{id:'fast',name:'Fast mode',values:[{value:'on',label:'On'},{value:'off',label:'Off',default:true}]}]:[]}))};
    }
    if(cmd.startsWith('linger_create_')){await new Promise(r=>setTimeout(r,window.createDelay||0));return {ok:true,sessionId:(args.engine||'chatgpt')+'-created',transport:args.transport,...(prefFail?{modelError:'fixture selection rejected'}:{})};}
    if(cmd==='submit_reply')return true;
    throw Error('unexpected '+cmd);
  }};
  </script><link rel="stylesheet" href="/linger-interactions.css"><script src="/linger-interactions.js"></script><script src="/linger-compose.js"></script></body></html>`);
});
const tap = (page,selector) => page.$eval(selector,n=>n.click());
const ready = page => page.waitForFunction(()=>!document.querySelector('.linger-compose .linger-btn-pri').disabled);
async function show(page,engine) {
  await page.evaluate(engine=>window['lingerOpen'+engine+'Compose']({paths:['C:/projects/fixture'],preferred:'C:/projects/fixture',onCreated:row=>created.push(row)}),engine);
  await page.waitForSelector('.linger-compose textarea',{visible:true});
}
async function open(page,engine) {
  await show(page,engine);
  await ready(page);
}
async function pick(page,model) {
  await tap(page,'.linger-compose__select[aria-label="模型"]');
  await tap(page,'[data-model="'+model+'"]');
}
(async()=>{
  await new Promise(r=>server.listen(0,'127.0.0.1',r));
  let browser;
  try {
    browser=await puppeteer.launch({executablePath:process.env.LINGER_BROWSER_EXECUTABLE ||
      (process.platform==='darwin'?'/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge':'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe'),
      headless:true,args:['--no-first-run','--disable-gpu']});
    const page=await browser.newPage(),errors=[];page.on('pageerror',e=>errors.push(e.message));page.setDefaultTimeout(15000);
    await page.setViewport({width:960,height:820});await page.goto('http://127.0.0.1:'+server.address().port);
    await open(page,'Chatgpt');
    assert.equal(await page.$eval('.linger-compose__select[aria-label="模型"]',n=>n.closest('div').hidden),false);
    assert.deepEqual(await page.$$eval('.linger-compose [data-effort]',nodes=>nodes.map(n=>[n.dataset.effort,n.textContent])),[['max','Max'],['low','轻度'],['ultra','Ultra']]);
    assert.equal(await page.$eval('[data-effort="low"]',n=>n.getAttribute('aria-pressed')),'true');
    assert.equal(await page.$eval('[data-param-id="serviceTier"][data-value="priority"]',n=>n.getAttribute('aria-pressed')),'true','Native default need not be the first option');
    assert.equal(await page.$eval('[data-param-id="serviceTier"][data-value="priority"]',n=>n.title),'1.5 倍速，增加使用量');
    assert.equal(await page.$eval('.linger-compose__param-name',n=>n.textContent),'原生速度字段');
    assert.equal(await page.$eval('.linger-compose__chips:has([data-mode])',n=>n.hidden).catch(()=>true),true,'ChatGPT has no fabricated agent modes');
    await pick(page,'chatgpt-desktop-b');await tap(page,'[data-param-id="serviceTier"][data-value="priority"]');
    await page.type('.linger-compose textarea','First question');
    await page.evaluate(()=>window.createDelay=1200);
    await tap(page,'.linger-compose .linger-btn-pri');
    await page.waitForSelector('.linger-compose .linger-btn-pri.linger-action-busy');
    const pending=await page.$eval('.linger-compose .linger-btn-pri',n=>({disabled:n.disabled,busy:n.getAttribute('aria-busy'),animation:getComputedStyle(n,'::before').animationName,label:n.textContent,opacity:getComputedStyle(n).opacity}));
    assert.equal(pending.disabled,true);assert.equal(pending.busy,'true');assert.equal(pending.animation,'linger-action-spin');assert.equal(pending.opacity,'1');assert.match(pending.label,/正在创建/);
    assert.equal(await page.$$eval('.linger-compose__draft ~ .linger-compose__note:not([hidden])', notes => notes.length), 0, 'The button shows creation progress by itself');
    await tap(page,'.linger-compose .linger-btn-pri');
    await page.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'reduce'}]);
    assert.equal(await page.$eval('.linger-compose .linger-btn-pri',n=>getComputedStyle(n,'::before').animationName),'none');
    await page.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'no-preference'}]);
    await page.screenshot({path:path.join(output,'creation-loading.png')});
    await page.waitForFunction(()=>created.length===1);
    assert.equal(await page.evaluate(()=>calls.filter(([cmd])=>cmd==='linger_create_chatgpt_desktop_session').length),1,'Repeated click does not duplicate creation');
    await page.evaluate(()=>window.createDelay=0);
    let args=await page.evaluate(()=>calls.find(([cmd])=>cmd==='linger_create_chatgpt_desktop_session')[1]);
    assert.equal(args.model,'chatgpt-desktop-b');assert.equal(args.effort,'high');assert.deepEqual(args.modelParams,[{id:'serviceTier',value:'priority'}]);
    assert.equal(await page.evaluate(()=>calls.filter(([cmd])=>cmd==='submit_reply').length),1);
    console.log('PASS ChatGPT desktop model/effort/parameters reach creation before first send');
    await open(page,'Chatgpt');
    assert.equal(await page.$eval('.linger-compose .linger-btn-pri',n=>n.getAttribute('aria-busy')),'false','Reopening clears loading feedback');
    assert.equal(await page.$eval('.linger-compose__select[aria-label="模型"]',n=>n.textContent),'chatgpt b');
    await page.evaluate(()=>{delay=200;calls=[];});await tap(page,'[data-chatgpt-transport="silent"]');
    assert.equal(await page.$eval('.linger-compose .linger-btn-pri',n=>n.disabled),true);
    await ready(page);await pick(page,'chatgpt-silent-b');await tap(page,'.linger-compose .linger-btn-pri');
    await page.waitForFunction(()=>calls.some(([cmd])=>cmd==='linger_create_chatgpt_desktop_session'));
    args=await page.evaluate(()=>calls.find(([cmd])=>cmd==='linger_create_chatgpt_desktop_session')[1]);
    assert.equal(args.transport,'silent');assert.equal(args.model,'chatgpt-silent-b');
    console.log('PASS transport switch reloads capabilities and blocks creation during loading');

    const modelTrigger='.linger-compose__select[aria-label="模型"]';
    const send='.linger-compose .linger-btn-pri';
    const catalogCalls=()=>page.evaluate(()=>calls.filter(([cmd])=>cmd==='linger_compose_catalog').map(([,args])=>args));
    await page.evaluate(()=>{calls=[];delay=0;holdCatalog='silent';});
    await show(page,'Chatgpt');
    assert.equal(await page.$eval(modelTrigger,n=>n.disabled),false);
    assert.equal(await page.$eval(modelTrigger,n=>n.hasAttribute('aria-busy')),false);
    assert.equal(await page.$eval(send,n=>n.disabled),false);
    assert.equal(await page.$eval(send,n=>n.getAttribute('aria-busy')),'false');
    assert.deepEqual(await catalogCalls(),[{engine:'chatgpt',transport:'silent',cachedScope:'silent-account-a'}]);
    await tap(page,'[data-chatgpt-transport="desktop"]');
    await ready(page);
    assert.equal((await catalogCalls()).at(-1).cachedScope,'desktop-account-a');
    await tap(page,'[data-chatgpt-transport="silent"]');
    await ready(page);
    assert.equal((await catalogCalls()).at(-1).cachedScope,'silent-account-a');
    console.log('PASS reopening and switching to a known channel reuse scoped capabilities without loading');

    await page.evaluate(()=>{
      const now=performance.now.bind(performance);
      performance.now=()=>now()+31_000;
      calls=[];catalogSuffix=' updated';
    });
    await open(page,'Chatgpt');
    await page.waitForFunction(()=>typeof window.releaseCatalog==='function');
    await pick(page,'chatgpt-silent-b');
    assert.equal(await page.$eval(modelTrigger,n=>n.textContent),'chatgpt b');
    await tap(page,send);
    await page.waitForFunction(()=>calls.some(([cmd])=>cmd==='linger_create_chatgpt_desktop_session'));
    args=await page.evaluate(()=>calls.find(([cmd])=>cmd==='linger_create_chatgpt_desktop_session')[1]);
    assert.equal(args.transport,'silent');assert.equal(args.model,'chatgpt-silent-b');
    await page.evaluate(()=>{holdCatalog='';releaseCatalog();});
    await page.waitForFunction(()=>catalogResponses.some(row=>row.channel==='silent'&&row.suffix===' updated'));
    await page.waitForFunction(()=>created.length===3);
    await open(page,'Chatgpt');
    await page.waitForFunction(()=>document.querySelector('.linger-compose__select[aria-label="模型"]').textContent==='chatgpt b updated');
    console.log('PASS background refresh leaves creation usable and updates the next dialog');

    await page.evaluate(()=>{catalogScopes.silent='silent-account-b';holdCatalog='silent';releaseCatalog=null;catalogSuffix=' new account';});
    await show(page,'Chatgpt');
    await page.waitForFunction(()=>typeof window.releaseCatalog==='function');
    await page.waitForSelector(modelTrigger+'[aria-busy=true]');
    assert.equal(await page.$eval(send,n=>n.disabled),true);
    await page.evaluate(()=>{holdCatalog='';releaseCatalog();});
    await ready(page);
    assert.match(await page.$eval(modelTrigger,n=>n.textContent),/new account$/);
    console.log('PASS changing the silent account requires a fresh catalog');

    await page.evaluate(()=>{delay=0;calls=[];catalogSuffix='';});await open(page,'Claude');
    assert.equal(await page.$eval('.linger-compose__effort > .linger-compose__label',n=>n.textContent),'Effort');
    assert.equal(await page.$eval('[data-param-id="fast"][data-value="off"]',n=>n.getAttribute('aria-pressed')),'true');
    await tap(page,'[data-param-id="fast"][data-value="on"]');await tap(page,'.linger-compose .linger-btn-pri');
    await page.waitForFunction(()=>calls.some(([cmd])=>cmd==='linger_create_acp_session'));
    assert.deepEqual(await page.evaluate(()=>calls.find(([cmd])=>cmd==='linger_create_acp_session')[1].modelParams),[{id:'fast',value:'on'}]);
    await page.evaluate(()=>calls=[]);await open(page,'Claude');
    assert.equal(await page.$eval('[data-param-id="fast"][data-value="on"]',n=>n.getAttribute('aria-pressed')),'true');
    await pick(page,'claude-cli-c');assert.equal(await page.$eval('.linger-compose__effort',n=>n.hidden),true,'Haiku-shaped model has no borrowed effort or speed');
    await tap(page,'[data-mode="agent-special"]');await pick(page,'claude-cli-b');await tap(page,'.linger-compose .linger-btn-pri');
    await page.waitForFunction(()=>calls.some(([cmd])=>cmd==='linger_create_acp_session'));
    args=await page.evaluate(()=>calls.find(([cmd])=>cmd==='linger_create_acp_session')[1]);
    assert.equal(args.mode,'agent-special');assert.equal(args.model,'claude-cli-b');assert.equal(args.effort,'high');assert.equal(args.engine,'claude');
    assert.deepEqual(args.modelParams,[],'Switching models removes unsupported Fast mode');
    await open(page,'Claude');assert.equal(await page.$eval('[data-mode="agent-special"]',n=>n.getAttribute('aria-pressed')),'true');
    await page.screenshot({path:path.join(output,'claude-desktop.png')});
    await tap(page,'.linger-compose .linger-modal__close');await page.evaluate(()=>emptyModes=true);await open(page,'Claude');
    assert.equal(await page.$eval('.linger-compose__chips:has([data-mode])',n=>n.hidden).catch(()=>true),true);
    console.log('PASS client-advertised agent modes, remembered choice and unsupported-mode hiding');
    await tap(page,'.linger-compose .linger-modal__close');await page.evaluate(()=>{fail=true;calls=[];catalogScopes.silent='silent-account-c';});await open(page,'Chatgpt');
    assert.equal(await page.$eval('.linger-compose__select[aria-label="模型"]',n=>n.textContent),'客户端默认模型');
    assert.equal(await page.$eval('.linger-compose__add',n=>n.hidden),false);
    await tap(page,'.linger-compose .linger-btn-pri');await page.waitForFunction(()=>calls.some(([cmd])=>cmd==='linger_create_chatgpt_desktop_session'));
    args=await page.evaluate(()=>calls.find(([cmd])=>cmd==='linger_create_chatgpt_desktop_session')[1]);
    assert.equal(Object.hasOwn(args,'model'),false,'failed catalog must not submit a stale remembered model');
    await page.evaluate(()=>{fail=false;calls=[];protocolDefault=true;catalogScopes.desktop='desktop-account-b';localStorage.removeItem('linger.desktop.grokCompose.v1:chatgpt');});await open(page,'Chatgpt');
    assert.equal(await page.$eval('.linger-compose__select[aria-label="模型"]',n=>n.textContent),'chatgpt b','Native default model need not be the first model');
    await page.setViewport({width:390,height:520});
    await page.screenshot({path:path.join(output,'chatgpt-compact.png')});
    assert.ok(await page.$eval('.linger-compose .linger-btn-pri',n=>{const r=n.getBoundingClientRect();return r.bottom<=innerHeight&&r.top>=0;}));
    await page.evaluate(()=>prefFail=true);await page.type('.linger-compose textarea','Keep when model fails');await tap(page,'.linger-compose .linger-btn-pri');
    await page.waitForFunction(()=>created.at(-1)?.pending?.text==='Keep when model fails');
    assert.equal(await page.evaluate(()=>calls.filter(([cmd])=>cmd==='submit_reply').length),0);
    assert.deepEqual(errors,[]);
    console.log('PASS catalog failure drops stale options; preference failure retains first message; compact footer remains reachable');
  } finally {await browser?.close();await new Promise(r=>server.close(r));}
})().catch(e=>{console.error(e.stack);process.exitCode=1;});
