// Real shipped UI: complete paragraphs, native commands, bridge dedup and output.
'use strict';
const fs = require('node:fs'), path = require('node:path'), vm = require('node:vm'), assert = require('node:assert/strict');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const helper = fs.readFileSync(path.join(__dirname, '../frontend/assets/linger-chatgpt-mirror.js'), 'utf8');
const context = vm.createContext({}); vm.runInContext(helper, context);
const api = context.lingerChatgptMirror;
const plain = value => JSON.parse(JSON.stringify(value));
assert.deepEqual(plain(api.commands(`text('cmd: fake'); // cmd: 'comment'
  const r=await tools.exec_command({cmd:"Get-Content skills_src/packages/agent/manifest.json -Raw",max_output_tokens:5000});
  await tools.exec_command({'cmd':'rg \\"needle\\" src',workdir:'C:/repo'});`)),
  ['Get-Content skills_src/packages/agent/manifest.json -Raw', 'rg "needle" src']);
assert.deepEqual(plain(api.commands('await tools.exec_command({cmd:`echo ${secret}`}); await tools.exec_command({cmd:"a"+variable});')), []);
assert.deepEqual(plain(api.commands('text("tools.exec_command({cmd: \'fake\'})");')), []);
const paragraphs = ['先看 HelloMe 现有架构和可复用能力，再给你一份能落到模块、页面、接口和工期的集成实施计划。',
  'HelloMe 已有任务编排、人工确认、作品交付和定制需求入口，还发现了一个短视频生产技能包，集成有复用基础。旧 UGC 视频页已经退出主路由，计划会沿现有工作台接入。末尾🦅'];
const stamp = new Date().toISOString();
const text = (id, detail) => ({bubbleId:'codex-item-'+id,kind:'text',label:'回复',detail,live:true,createdAt:stamp});
const cmd = (id, command, status='completed') => ({bubbleId:'codex-item-'+id,kind:'tool',label:'run_terminal_command_v2',
  status,detail:'legacy shortened script suffix',expandable:true,createdAt:stamp,facet:{type:'chatgpt',activity:'command',command}});
const wrapper = (id, command, status='completed') => ({bubbleId:'codex-call-'+id,kind:'tool',label:'exec',status,expandable:true,
  detail:'**/*"],"max_output_tokens":6500})); → Script completed',createdAt:stamp,
  facet:{type:'chatgpt',activity:'bridge',command:'text(await tools.exec_command({cmd:'+JSON.stringify(command)+'}));'}});
const firstCommand = 'Get-Content skills_src/packages/agent/manifest.json -Raw';
const pendingCommand = 'Get-ChildItem skills_src/packages -Directory';
const steps = [text('first',paragraphs[0]),wrapper('batch',firstCommand),cmd('one',firstCommand),cmd('two','rg --files frontend'),
  text('second',paragraphs[1]),wrapper('running',pendingCommand,'loading')];
const entries = plain(api.entries(steps));
assert.equal(entries.length,4);
assert.equal(entries[1].steps.length,2);
assert.equal(api.title(entries[1]),'运行了命令');
assert.equal(api.title(entries[3]),'正在运行 '+pendingCommand);
assert.ok(!JSON.stringify(entries).includes('Script completed'));
const updated = plain(api.entries([...steps,cmd('three',pendingCommand)]));
assert.equal(updated[3].steps.length,1,'Completed native activity replaces its loading wrapper');
assert.equal(updated[3].steps[0].bubbleId,'codex-item-three');
const parallel = wrapper('parallel','unused','loading');
parallel.facet.command='await Promise.all([tools.exec_command({cmd:"first"}), tools.exec_command({cmd:"second"})]);';
const midway = plain(api.entries([parallel,cmd('finished','first')]));
assert.deepEqual(midway[0].steps.map(s=>s.facet.command),['first','second']);
assert.equal(api.title(midway[0]),'正在运行 second');
const web = wrapper('web','unused','loading'); web.facet.command='text(await tools.web__run({search_query:[{q:"docs"}]}));';
assert.deepEqual(plain(api.entries([web])),[],'A web wrapper is not falsely labeled a running command');
const agent=cmd('agent','已启动子代理 · /root/review');agent.facet.activity='subagent';agent.label='子代理活动';
assert.equal(api.title(api.entries([agent])[0]),'已启动子代理 · /root/review');

const fixture = fs.readFileSync(path.join(__dirname, 'chatgpt-scroll-smoke.cjs'), 'utf8');
const {server} = new Function('require','__dirname',fixture.slice(0,fixture.indexOf('(async () =>'))+'\nreturn {server};')(require,__dirname);
(async () => {
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const browser = await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true});
  try {
    const page=await browser.newPage(),errors=[]; page.on('pageerror',e=>errors.push(e.message));
    await page.setViewport({width:1280,height:900});
    await page.goto('http://127.0.0.1:'+server.address().port,{waitUntil:'networkidle2'});
    await page.waitForSelector('.linger-ui-mirror-live');
    await page.evaluate(() => {
      const invoke=window.__TAURI_INTERNALS__.invoke;
      window.__TAURI_INTERNALS__.invoke=async(cmd,payload)=>{
        if(cmd==='mirror_archive'){
          if(payload.kind==='native'){
            const native=(window.__archiveRows||window.__mirror.steps).filter(s=>!s.bubbleId.startsWith('codex-call-')||s.status==='loading');
            const reset=!!window.__archiveReset;window.__archiveReset=false;
            return {cursor:window.__mirror.seq,reset,totalSteps:native.length,warning:window.__archiveWarning||'',steps:native.map((s,sequence)=>({...s,detail:Array.from(s.detail||'').slice(0,600).join(''),sequence,revision:'fixture-1'})),
              removed:window.__mirror.steps.filter(s=>s.bubbleId.startsWith('codex-call-')&&s.status!=='loading').map(s=>s.bubbleId)};
          }
          if(window.__bodyFault)throw Error('fixture output unavailable');
          const step=(window.__archiveRows||window.__mirror.steps).find(s=>s.bubbleId===payload.bubbleId);
          const full=step?.kind==='text'?step.detail:(step?.facet?.command||'')+'\n\n'+(window.__largeOutput||'native output line 1\nNATIVE_OUTPUT_END🦅');
          const offset=payload.offset||0,part=Array.from(full).slice(offset,offset+16000).join(''),next=offset+Array.from(part).length;
          return {text:part,nextOffset:next,totalChars:Array.from(full).length,revision:'fixture-1',done:next===Array.from(full).length};
        }
        return invoke(cmd,payload);
      };
    });
    for(let pass=0;pass<5;pass++) {
      await page.evaluate(steps=>{window.__mirror.steps=steps;window.__mirror.order=steps.map(s=>s.bubbleId);window.__mirror.totalSteps=steps.length;window.__emitMirror();},steps);
      await page.waitForFunction(paragraphs=>paragraphs.every(s=>document.querySelector('.linger-ui-mirror-live--chatgpt')?.textContent.includes(s)),{timeout:3000},paragraphs);
    }
    const root='.linger-ui-mirror-live--chatgpt';
    const layout=await page.$eval(root,node=>{
      const bubble=node.closest('.linger-ui-typing-bubble'),card=node.querySelector('.linger-ui-chatgpt-activity');
      return {inbubble:node.classList.contains('linger-ui-mirror-live--inbubble'),direction:getComputedStyle(bubble).flexDirection,
        aligned:getComputedStyle(bubble).alignItems,card:card.classList.contains('linger-ui-mirror__step'),
        radius:getComputedStyle(card).borderRadius,background:getComputedStyle(card).backgroundColor};
    });
    assert.equal(layout.inbubble,true);assert.equal(layout.direction,'column');assert.equal(layout.aligned,'stretch');
    assert.equal(layout.card,true);assert.equal(layout.radius,'10px');assert.notEqual(layout.background,'rgba(0, 0, 0, 0)');
    await page.$eval(root,node=>node.style.setProperty('--linger-ui-fs-12','19px'));
    assert.equal(await page.$eval(root+' .linger-ui-chatgpt-activity__head',node=>getComputedStyle(node).fontSize),'19px','Activity font follows the shared size token');
    await page.$eval(root,node=>node.style.removeProperty('--linger-ui-fs-12'));
    await page.evaluate(()=>{window.__archiveWarning='未识别的客户端事件：FutureVisibleItem';window.__emitMirror();});
    await page.waitForFunction(()=>document.querySelector('.linger-ui-mirror-live--chatgpt')?.textContent.includes('部分客户端事件尚未适配'));
    assert.equal(await page.$(root+' .linger-ui-mirror__retry'),null,'A format warning does not offer a futile transport retry');
    await page.evaluate(()=>{window.__archiveWarning='';window.__emitMirror();});
    await page.waitForFunction(()=>!document.querySelector('.linger-ui-mirror-live--chatgpt')?.textContent.includes('FutureVisibleItem'));
    fs.mkdirSync(path.join(__dirname,'../.linger-recon'),{recursive:true});
    await page.screenshot({path:path.join(__dirname,'../.linger-recon/chatgpt-mirror-style-fixed.png')});
    assert.equal(await page.$$eval(root+' .linger-ui-chatgpt-activity__head',rows=>rows.length),2);
    const visible=await page.$eval(root,node=>node.textContent);
    assert.ok(visible.includes('运行了命令')&&visible.includes('正在运行 '+pendingCommand));
    assert.ok(!visible.includes('Script completed')&&!visible.includes('max_output_tokens'));
    assert.equal(await page.$$eval(root+' .linger-ui-chatgpt-activity__body',rows=>rows.length),0,'Completed commands start folded');
    await page.$eval(root+' .linger-ui-chatgpt-activity__head',el=>el.click());
    await page.waitForFunction(()=>document.querySelector('.linger-ui-mirror-live--chatgpt')?.textContent.includes('NATIVE_OUTPUT_END🦅'));
    const expanded=await page.$$eval(root+' .linger-ui-chatgpt-activity__head',rows=>rows[0].getAttribute('aria-expanded'));
    assert.equal(expanded,'true');
    await page.evaluate(()=>{window.__bodyFault=true;window.__emitMirror();});
    await page.waitForFunction(()=>document.querySelector('.linger-ui-mirror-live--chatgpt')?.textContent.includes('fixture output unavailable'));
    await page.$eval(root+' .linger-ui-chatgpt-activity__head',el=>el.click());
    await page.evaluate(()=>{window.__bodyFault=false;});
    await page.$eval(root+' .linger-ui-chatgpt-activity__head',el=>el.click());
    await page.waitForFunction(()=>document.querySelector('.linger-ui-mirror-live--chatgpt')?.textContent.includes('NATIVE_OUTPUT_END🦅'));
    await page.evaluate(steps=>{window.__mirror.steps=steps;window.__mirror.order=steps.map(s=>s.bubbleId);window.__emitMirror();},[...steps,cmd('three',pendingCommand)]);
    await page.waitForFunction(()=>!document.querySelector('.linger-ui-mirror-live--chatgpt')?.textContent.includes('正在运行'));
    assert.equal(await page.$eval(root+' .linger-ui-chatgpt-activity__head',el=>el.getAttribute('aria-expanded')),'true','Updates preserve user expansion');
    await page.$eval(root+' .linger-ui-chatgpt-activity__head',el=>el.click());
    assert.equal(await page.$eval(root+' .linger-ui-chatgpt-activity__head',el=>el.getAttribute('aria-expanded')),'false');
    const longText='长正文🦅'.repeat(12000)+'HISTORY_0_END🦅',longOutput='完整输出🦅\n'.repeat(20000)+'OUTPUT_100K_END🦅';
    await page.evaluate(({longText,longOutput})=>{
      const stamp=new Date().toISOString();window.__largeOutput=longOutput;window.__archiveReset=true;
      window.__archiveRows=Array.from({length:601},(_,n)=>n%2?{
        bubbleId:'codex-item-history-'+n,kind:'tool',label:'run_terminal_command_v2',detail:'command '+n,status:'completed',expandable:true,createdAt:stamp,
        facet:{type:'chatgpt',activity:'command',command:'command '+n},
      }:{bubbleId:'codex-item-history-'+n,kind:'text',label:'回复',detail:n===0?longText:'paragraph '+n+' END',live:false,createdAt:stamp,
        facet:{type:'chatgpt',activity:'text',totalChars:n===0?Array.from(longText).length:30}});
      window.__mirror.steps=window.__archiveRows.slice(-200);window.__mirror.order=window.__mirror.steps.map(s=>s.bubbleId);
      window.__mirror.totalSteps=601;window.__emitMirror();
    },{longText,longOutput});
    await page.waitForFunction(()=>document.querySelectorAll('.linger-ui-mirror-live--chatgpt .linger-ui-mirror__reply').length===301
      &&document.querySelector('.linger-ui-mirror-live--chatgpt')?.textContent.includes('HISTORY_0_END🦅'),{timeout:15000});
    assert.ok((await page.$eval(root+' .linger-ui-mirror__reply',node=>node.textContent)).includes(longText),'The paragraph outside the last 200 rows renders through its final character');
    assert.equal(await page.$$eval(root+' .linger-ui-chatgpt-activity',rows=>rows.length),300);
    await page.$eval(root+' .linger-ui-chatgpt-activity__head',el=>el.click());
    await page.waitForFunction(()=>document.querySelector('.linger-ui-mirror-live--chatgpt')?.textContent.includes('OUTPUT_100K_END🦅'),{timeout:10000});
    assert.ok((await page.$eval(root+' .linger-ui-chatgpt-activity__body',node=>node.textContent)).includes(longOutput),'Expanded output exceeds the old 32K cap without truncation');
    fs.mkdirSync(path.join(__dirname,'../.linger-recon'),{recursive:true});
    await page.screenshot({path:path.join(__dirname,'../.linger-recon/chatgpt-execution-parity.png'),fullPage:true});
    assert.deepEqual(errors,[]);
    console.log('PASS: native summaries/dedup, five paragraph updates, error/retry, 601 rows from a 200-row window, 48K+ Unicode paragraph and 100K+ expanded output; no page errors.');
  } finally {await browser.close();server.close();server.closeAllConnections();}
})().catch(error=>{console.error(error.stack);server.close();server.closeAllConnections();process.exitCode=1;});
