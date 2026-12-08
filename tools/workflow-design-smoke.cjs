// Real shared workflow assets in isolated Edge pages; every backend action is a fixture.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path'),http=require('node:http'),os=require('node:os');
const puppeteer=require(path.join(os.tmpdir(),'linger-mobile-probe/node_modules/puppeteer-core'));
const project=path.resolve(__dirname,'..'),out=path.join(project,'.linger-recon/workflow-design-20261106');fs.mkdirSync(out,{recursive:true});
const base={schemaVersion:1,id:'plan-execute-review',revision:0,name:'计划、实现与独立审查',workspace:'C:/projects/linger',runtimeFiles:[],verificationCommands:[],limits:{maxReworks:2,stepTimeoutMs:1800000,runTimeoutMs:7200000},steps:[
  {id:'plan',name:'明确需求与计划',role:'plan',target:{engine:'chatgpt',transport:'desktop',model:null,mode:null,sessionId:null},instruction:'梳理需求，给出实现步骤和可验证的完成标准。',inputs:[],repairTarget:null,confirmAfter:false},
  {id:'execute',name:'实现并验证',role:'execute',target:{engine:'grok',model:null,mode:null,sessionId:null},instruction:'按计划完成实现，运行验证并记录结果。',inputs:['plan'],repairTarget:null,confirmAfter:false},
  {id:'review',name:'独立复核交付',role:'review',target:{engine:'claude',model:null,mode:null,sessionId:null},instruction:'检查变更与验证证据，指出需要修复的问题。',inputs:['plan','execute'],repairTarget:'execute',confirmAfter:false}
]};
const text=JSON.parse(JSON.stringify(base));text.id='antigravity-text-chain';text.name='Antigravity 文本接力';text.steps.forEach((step,index)=>{step.role=index===0?'plan':'text';step.target={engine:'antigravity',sessionId:null,model:null,mode:null};step.repairTarget=null;step.name=['梳理方案','生成代码文本','复核文本'][index];});
const config={templates:[{...base,id:'saved-template',revision:1,name:'功能开发与复核'}],catalog:{templates:[base,text],executionEnabled:true,projectBranchExecution:true}};
const clientCheck=process.argv.includes('--step-clients');
let sprite='',iconFunction='';
if(clientCheck){
  const mobile=path.join(project,'src-tauri/src/mobile/web');
  const html=fs.readFileSync(path.join(mobile,'index.html'),'utf8');
  sprite=html.match(/<svg[^>]+style="position:absolute;width:0;height:0;overflow:hidden"[^>]*>[\s\S]*?<\/svg>/)[0];
  const app=fs.readFileSync(path.join(mobile,'app.js'),'utf8');
  iconFunction=app.slice(app.indexOf('const LINGER_MOBILE_CLIENT_ICONS'),app.indexOf('function lingerMobileNormalizeEngine'));
  config.catalog.capabilities=['chatgpt','claude','grok','antigravity','kiro','cursor','grok-bot'].map(engine=>({engine,supportedRoles:['plan','text','execute','review'],reviewAccess:['grok','claude'].includes(engine)?'snapshot':'evidence',sessionModels:engine!=='grok-bot',requiresExistingSession:engine==='grok-bot',sessionModes:['grok','claude'].includes(engine),executionTransport:engine==='chatgpt'?'silent':null}));
  config.catalog.chatgptTransports=['desktop','silent'];
  config.catalog.unavailableClients=[];
}
const server=http.createServer((req,res)=>{
  const url=new URL(req.url,'http://local');
  if(url.pathname.startsWith('/assets/')){const file=path.join(project,'frontend',url.pathname.slice(1));res.setHeader('content-type',file.endsWith('.svg')?'image/svg+xml':file.endsWith('.woff2')?'font/woff2':file.endsWith('.css')?'text/css':'text/javascript');return res.end(fs.readFileSync(file));}
  const desktop=url.pathname==='/desktop';res.setHeader('content-type','text/html');
  res.end(`<!doctype html><html lang="zh-CN"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="stylesheet" href="/assets/linger-workflows.css"><style>body{margin:0;background:#101420;font-family:system-ui}#workflow-launch{margin:16px;padding:12px}button{font:inherit}</style>${desktop?"":sprite}<button id="workflow-launch" onclick="lingerWorkflows.open()">工作流</button><script>
  ${desktop?"":iconFunction}
  const fixture=${JSON.stringify(config)};window.calls=[];let templates=fixture.templates,runs=[];const copy=value=>JSON.parse(JSON.stringify(value));
  async function api(name,args={}){name=name.replace(/^workflow_/,'');calls.push({name,args:copy(args)});
    if(name==='list')return copy(templates);if(name==='runs')return copy(runs);if(name==='catalog')return copy(fixture.catalog);if(name==='overview')return copy({templates,runs,catalog:fixture.catalog});
    if(name==='sessions')return [{id:'986a2b59-2a5a-4aef-a036-cfd9d580cffa',engine:'cursor',title:'项目会话'},{id:'grokbot-agent-a',engine:'grok-bot',title:'开发 Agent'},{id:'grok-cli',engine:'grok',title:'CLI 会话'}];if(name==='models')return {models:[]};if(name==='preview')return {prompt:args.stepId+' 的交接内容'};
    if(name==='save'){if(window.failSave){window.failSave=false;throw Error('保存失败，请重试');}const saved={...copy(args.definition),revision:args.definition.revision+1};templates=[...templates.filter(item=>item.id!==saved.id),saved];return copy(saved);}
    if(name==='start'){const run={id:'run-design',revision:1,definition:copy(args.definition),status:'running',currentStep:0,requirement:args.requirement,attempts:[],artifacts:[],runWorkspace:null};runs=[run];return copy(run);}
    if(name==='control'){runs[0].status=args.action==='pause'?'paused':'running';runs[0].revision++;return copy(runs[0]);}
    throw Error('Unexpected fixture action '+name);
  }
  ${desktop?"window.__TAURI_INTERNALS__={invoke:api,transformCallback:()=>1};const original=api;window.__TAURI_INTERNALS__.invoke=(name,args)=>name==='plugin:event|listen'?Promise.resolve(1):original(name,args);":"window.lingerMobileApi=(route,args)=>api(args?.action||'overview',args||{});"}
  </script><script src="/assets/linger-workflows.js"></script></html>`);
});
const clickText=(page,selector,text)=>page.$$eval(selector,(buttons,text)=>{const button=buttons.find(button=>button.textContent===text);if(!button)throw Error('Missing button '+text);button.click();},text);
const fill=(page,label,value)=>page.evaluate((label,value)=>{const box=[...document.querySelectorAll('.wf-body .wf-field')].find(box=>box.querySelector('.wf-label')?.textContent===label);const input=box.querySelector('input,textarea');input.value=value;input.dispatchEvent(new Event('input',{bubbles:true}));},label,value);

async function verifyWorkflowThemes(browser, origin) {
  const mobile = path.join(project, 'src-tauri/src/mobile/web');
  const html = fs.readFileSync(path.join(mobile, 'index.html'), 'utf8');
  const appearance = html.match(/<script>(\s*function lingerMobileNormalizeThemePref[\s\S]*?)<\/script>/)[1];

  for (const client of ['desktop', 'phone']) {
    const phone = client === 'phone';
    const page = await browser.newPage();
    try {
      await page.setViewport(phone ? { width: 390, height: 844, isMobile: true, hasTouch: true } : { width: 1440, height: 960 });
      await page.goto(origin + '/' + client);
      if (phone) {
        await page.evaluate(() => {
          const meta = document.createElement('meta');
          meta.name = 'theme-color';
          document.head.append(meta);
        });
        await page.addStyleTag({ path: path.join(mobile, 'app.css') });
        await page.addScriptTag({ content: appearance });
      }
      await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
      await page.click('#workflow-launch');
      await page.waitForSelector('.wf-new-template');
      await page.click('.wf-new-template');

      const colors = async checks => {
        const actual = await page.evaluate(async checks => {
          const probe = document.createElement('span');
          document.body.append(probe);
          for (const [selector] of checks) {
            const element = document.querySelector(selector);
            getComputedStyle(element).backgroundColor;
            await Promise.allSettled(element.getAnimations().filter(animation =>
              animation.effect.getComputedTiming().endTime < Infinity).map(animation => animation.finished));
          }
          const result = checks.map(([selector, property, token]) => {
            probe.style[property] = `var(${token})`;
            return [getComputedStyle(document.querySelector(selector))[property], getComputedStyle(probe)[property]];
          });
          probe.remove();
          return result;
        }, checks);
        actual.forEach(([seen, expected], index) => assert.equal(seen, expected, `${client} ${checks[index].join(' ')}`));
      };
      const tokens = phone ? ['--bg', '--surface', '--surface-2', '--text', '--muted']
        : ['--linger-ui-bg', '--linger-ui-surface', '--linger-ui-surface-2', '--linger-ui-text', '--linger-ui-text-muted'];
      const surfaces = [
        ['.wf-panel', 'backgroundColor', tokens[0]],
        ['.wf-toolbar', 'backgroundColor', tokens[1]],
        ['.wf-overlay', 'color', tokens[3]],
      ];
      const themes = phone ? ['dark', 'light'].flatMap(mode =>
        ['classic', 'celadon', 'amber', 'mulberry'].map(palette => [mode, palette]))
        : await page.evaluate(async () => (await import('/assets/colorTheme-CIeXqpaX.js')).t.map(({ id }) => id));
      const apply = value => page.evaluate(async ({ phone, value }) => {
        if (phone) {
          lingerMobileAppearance.selectTheme(value[0]);
          lingerMobileAppearance.selectPalette(value[1]);
        } else {
          (await import('/assets/colorTheme-CIeXqpaX.js')).n(value);
        }
        // Even reduced motion leaves a brief CSS transition on workflow descendants.
        await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
      }, { phone, value });

      await apply(themes.at(-1));
      await colors([...surfaces, ['.wf-template-picker', 'backgroundColor', tokens[1]]]);
      await page.click('.wf-template-use');
      await page.waitForSelector('.wf-brief textarea');
      const task = '切换主题后保留任务草稿';
      await fill(page, '这次要完成的任务', task);

      for (const theme of themes) {
        await apply(theme);
        await colors([...surfaces, ['.wf-brief textarea', 'color', tokens[3]]]);
        if (phone) await colors([
          ['.wf-editor-actions .wf-primary', 'backgroundColor', '--accent-fill'],
          ['.wf-editor-actions .wf-primary', 'color', '--on-accent'],
        ]);
      }
      assert.equal(await page.$eval('.wf-brief textarea', input => input.value), task);

      await clickText(page, '.wf-btn', '开始运行');
      await page.waitForSelector('.wf-run-steps');
      for (const theme of themes) {
        await apply(theme);
        await colors([...surfaces.map(([selector, property, token]) => [selector, property,
          phone && selector === '.wf-toolbar' ? tokens[0] : token]),
          ['.wf-run-steps', 'backgroundColor', tokens[2]],
          ['.wf-run-steps > summary', 'color', tokens[3]],
          ['.wf-run-steps .wf-run-step-meta', 'color', tokens[4]],
        ]);
      }
    } finally {
      await page.close();
    }
  }
  console.log('PASS: workflow editor and run detail follow all desktop themes and phone palettes without losing the draft.');
}

async function verifyRoleClients(page,phone,screenshot){
  const engines=config.catalog.capabilities.map(client=>client.engine);
  await page.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'reduce'}]);
  for(const role of ['plan','execute','review','text']){
    const step='[data-step-id="'+(role==='text'?'plan':role)+'"]',trigger=step+' .wf-client-trigger';
    if(phone)await page.$eval(step,n=>n.closest('details').open=true);
    if(role==='text'){
      await page.click(step+' [data-wf-focus="choice:职责"]');
      await clickText(page,'.wf-option','文本处理');
    }
    await page.click(trigger);
    assert.deepEqual(await page.$$eval('.wf-client-option:not(:disabled)',rows=>rows.map(n=>n.dataset.engine)),engines,role+' lists every client');
    if(role!=='review'){await page.keyboard.press('Escape');continue;}
    await page.screenshot({path:screenshot});
    for(const {engine,reviewAccess} of config.catalog.capabilities){
      const option='.wf-client-option[data-engine="'+engine+'"]';
      const copy=await page.$eval(option+' small',n=>n.textContent);
      assert.equal(copy,reviewAccess==='snapshot'?'独立评审目录 · 只读计划模式':'评审本次代码差异和验证结果');
      await page.click(option);
      await page.waitForSelector('.wf-client-picker',{hidden:true});
      assert.equal(await page.evaluate(()=>lingerWorkflows.state.definition.steps[2].target.engine),engine);
      assert.equal(await page.evaluate(()=>lingerWorkflows.state.definition.steps[2].repairTarget),'execute');
      if(engine==='cursor'){
        await page.click(step+' [data-wf-focus="choice:会话"]');
        await page.waitForSelector('.wf-menu [role="option"] .wf-choice-detail');
        assert.deepEqual(await page.$$eval('.wf-menu .wf-choice-detail',rows=>rows.map(n=>n.textContent)),['自动使用 Ask 模式','需为 Ask 模式']);
        await page.keyboard.press('Escape');
      }
      if(engine==='grok-bot'){
        await page.click(step+' [data-wf-focus="choice:Agent 会话"]');
        await page.waitForSelector('.wf-menu [role="option"]:not(:disabled)');
        await clickText(page,'.wf-menu [role="option"]','开发 Agent');
        const execute='[data-step-id="execute"]';
        await page.click(execute+' .wf-client-trigger');
        await page.click('.wf-client-option[data-engine="grok-bot"]');
        await page.waitForSelector('.wf-client-picker',{hidden:true});
        await page.click(execute+' [data-wf-focus="choice:Agent 会话"]');
        await page.waitForSelector('.wf-menu .wf-choice-detail');
        assert.match(await page.$eval('.wf-menu button:disabled:last-child',n=>n.textContent),/开发 Agent.*已用于「Review」步骤/);
        await page.keyboard.press('Escape');
      }
      if(engine!==engines.at(-1))await page.click(trigger);
    }
  }
}
async function verifyCustomTemplate(page){
  const phone=await page.$eval('#linger-workflows',root=>root.dataset.wfClient==='phone');
  assert.ok(await page.$('.wf-template-blank'),'first-time users can create a template from scratch');
  await page.click('.wf-template-blank');
  await page.waitForSelector('[name="workflowName"]',{visible:true});
  assert.equal(await page.evaluate(()=>document.activeElement.name),'workflowName');
  assert.deepEqual(await page.evaluate(()=>lingerWorkflows.state.definition.steps),[]);
  await fill(page,'工作流名称','开发和独立 Review');
  for(const role of ['执行代码','Review']){
    await clickText(page,'.wf-btn','＋ 添加步骤');
    const steps=await page.$$('.wf-step');
    const trigger=await steps.at(-1).$('[data-wf-focus="choice:职责"]');
    await trigger.click();
    await clickText(page,'.wf-option',role);
  }
  await clickText(page,'.wf-btn','保存模板');
  await page.waitForFunction(()=>!lingerWorkflows.state.busy&&lingerWorkflows.state.definition.revision===1);
  if(phone)await page.click('[data-wf-back]');
  await page.click('.wf-nav-item');
  const saved=await page.evaluate(()=>lingerWorkflows.state.definition);
  assert.equal(saved.name,'开发和独立 Review');
  assert.equal(saved.workspace,null);
  assert.deepEqual(saved.steps.map(step=>step.role),['execute','review']);
  assert.deepEqual(saved.steps[1].inputs,[saved.steps[0].id]);
  await fill(page,'这次要完成的任务','按计划开发，然后审查');
  await clickText(page,'.wf-btn','开始运行');
  await page.waitForFunction(()=>!lingerWorkflows.state.busy&&document.activeElement.getAttribute('aria-invalid')==='true');
  assert.match(await page.$eval('.wf-notice',n=>n.textContent),/Git 仓库根目录/);
  assert.equal(await page.evaluate(()=>calls.some(call=>call.name==='start')),false);
}
let browser;
(async()=>{
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));const origin='http://127.0.0.1:'+server.address().port;
  browser=await puppeteer.launch({executablePath:process.env.CHROME_PATH||'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true,windowsHide:true,args:['--no-first-run','--disable-gpu']});
  if (process.argv.includes('--theme-only')) return verifyWorkflowThemes(browser, origin);
  if(clientCheck){
    const dest=path.join(project,'.linger-recon','workflow-step-clients');fs.mkdirSync(dest,{recursive:true});
    for(const [client,width,height,theme] of [['phone',390,844,'light'],['phone',320,640,'dark'],['phone',844,390,'light'],['desktop',1440,900,'light']]){
      const page=await browser.newPage();
      try{
        const phone=client==='phone',prefix=client+'-'+width+'-'+theme;
        await page.setViewport({width,height,isMobile:phone,hasTouch:phone});
        await page.goto(origin+'/'+client);await page.evaluate(theme=>document.documentElement.dataset.theme=theme,theme);
        await page.click('#workflow-launch');await page.waitForSelector('.wf-nav-item');
        if(phone)await page.click('.wf-nav-item');
        const step='[data-step-id="execute"]',trigger=step+' .wf-client-trigger';
        await page.waitForSelector(step);if(phone)await page.$eval(step,n=>n.closest('details').open=true);
        await page.evaluate(()=>document.fonts.ready);
        await page.$eval(step,n=>(n.closest('.wf-step-fold')||n).scrollIntoView({block:'start'}));
        await page.screenshot({path:path.join(dest,prefix+'-editor.png')});
        await page.click(trigger);await page.waitForSelector('.wf-client-option');
        await page.$eval('.wf-client-picker',n=>Promise.all(n.getAnimations().map(animation=>animation.finished)));
        assert.equal(await page.$$eval('.wf-client-option',n=>n.length),7);
        assert.equal(await page.$$('.wf-sheet-close').then(nodes=>nodes.length),phone?0:1);
        if(phone){
          assert.equal(await page.$$eval('.wf-client-option svg use',n=>n.length),7);
          assert.equal(await page.$eval('.wf-sheet-handle',n=>n.getAttribute('aria-label')),'关闭选择客户端');
        }
        assert.ok(await page.$eval('.wf-client-picker',n=>{
          const r=n.getBoundingClientRect();return r.left>=0&&r.top>=0&&r.bottom<=innerHeight+1&&r.right<=innerWidth+1&&n.scrollWidth<=n.clientWidth+1;
        }),'picker fits '+prefix);
        await page.screenshot({path:path.join(dest,prefix+'-picker.png')});
        assert.equal(await page.$('.wf-other-clients'),null);
        if(phone&&width>height){
          const list=await page.$eval('.wf-sheet-scroll',n=>{
            n.scrollTop=0;
            const r=n.getBoundingClientRect();
            return {x:r.x+r.width/2,y:r.bottom-20};
          });
          const touch=await page.touchscreen.touchStart(list.x,list.y);
          await touch.move(list.x,list.y-36);
          await touch.move(list.x,list.y-85);
          await touch.end();
          await page.waitForFunction(()=>document.querySelector('.wf-sheet-scroll').scrollTop>0);
          assert.equal(await page.$eval('.wf-client-picker',n=>new DOMMatrix(getComputedStyle(n).transform).m42),0);
        }
        for(const [engine,label,field,sessionId] of [
          ['cursor','Cursor','会话','986a2b59-2a5a-4aef-a036-cfd9d580cffa'],
          ['grok-bot','Grok Bot','Agent 会话','grokbot-agent-a']
        ]){
          await page.click('.wf-client-option[data-engine="'+engine+'"]');await page.waitForSelector('.wf-client-picker',{hidden:true});
          assert.equal(await page.$eval(trigger,n=>n.getAttribute('aria-label')),'客户端：'+label);
          const picker=step+' [data-wf-focus="choice:'+field+'"]';
          await page.click(picker);
          await page.waitForSelector('.wf-menu button:not(:disabled)');
          const choices=await page.$$eval('.wf-menu button:not(:disabled)',rows=>rows.map(n=>n.textContent));
          assert.deepEqual(choices,engine==='cursor'?['新建专用会话','项目会话']:['开发 Agent']);
          await clickText(page,'.wf-menu button',choices.at(-1));
          assert.equal(await page.evaluate(()=>lingerWorkflows.state.definition.steps[1].target.sessionId),sessionId);
          if(engine==='cursor')await page.click(trigger);
        }
        const actual=await page.$eval(step,n=>({width:n.clientWidth,scroll:n.scrollWidth}));
        assert.ok(actual.scroll<=actual.width+1,'step fits '+prefix);
        await page.focus(trigger);await page.keyboard.press('Enter');await page.waitForSelector('.wf-client-picker');
        await page.keyboard.press('Home');await page.keyboard.press('Enter');
        await page.waitForSelector('.wf-client-picker',{hidden:true});
        assert.equal(await page.evaluate(()=>lingerWorkflows.state.definition.steps[1].target.transport),'silent');
        assert.equal(await page.evaluate(()=>document.activeElement.dataset.wfFocus),'choice:客户端');
        if(phone&&width===390){
          const picker='.wf-client-picker';
          await page.click(trigger);
          await page.$eval(picker,n=>Promise.all(n.getAnimations().map(animation=>animation.finished)));
          const drag=async distance=>{
            const {x,y}=await page.$eval('.wf-sheet-handle',n=>{
              const r=n.getBoundingClientRect();
              return {x:r.x+r.width/2,y:r.y+r.height/2};
            });
            const touch=await page.touchscreen.touchStart(x,y);
            await touch.move(x,y+distance/2);
            await touch.move(x,y+distance);
            await page.waitForFunction(distance=>Math.abs(new DOMMatrix(getComputedStyle(document.querySelector('.wf-client-picker')).transform).m42-distance)<3,{},distance);
            assert.ok(await page.$eval('.wf-sheet-backdrop',n=>Number(getComputedStyle(n).opacity)<1));
            return touch;
          };
          let touch=await drag(36);
          await new Promise(resolve=>setTimeout(resolve,140));
          await touch.end();
          await page.waitForFunction(()=>new DOMMatrix(getComputedStyle(document.querySelector('.wf-client-picker')).transform).m42===0);
          assert.equal(await page.$eval('.wf-sheet-backdrop',n=>Number(getComputedStyle(n).opacity)),1);
          touch=await drag(120);await touch.end();
          await page.waitForSelector(picker,{hidden:true});
          assert.equal(await page.$('.wf-sheet-backdrop'),null);
          assert.equal(await page.evaluate(()=>document.activeElement.dataset.wfFocus),'choice:客户端');
          await page.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'reduce'}]);
          await page.click(trigger);await page.waitForSelector(picker);
          assert.deepEqual(await page.$eval(picker,n=>n.getAnimations()),[]);
          await page.focus('.wf-sheet-handle');await page.keyboard.press('Enter');
          await page.waitForSelector(picker,{hidden:true});
        }
        if(width===390||!phone)await verifyRoleClients(page,phone,path.join(dest,prefix+'-review.png'));
      }finally{await page.close();}
    }
    console.log('Verified seven clients across all roles on phone and desktop; sheet bounds, touch scroll, drag and snap-back, focus and reduced motion in 4 layouts. '+dest);return;
  }
  if(process.argv.includes('--typography-only')){
    const stage=process.argv.includes('--before')?'before':'after',report=[];
    for(const [width,height,client] of [[1440,960,'desktop'],[390,844,'phone']]){
      const page=await browser.newPage();await page.setViewport({width,height,isMobile:client==='phone'});await page.goto(origin+'/'+client);await page.click('#workflow-launch');await page.waitForSelector('.wf-new-template');await page.click('.wf-new-template');await page.waitForSelector('.wf-template-picker');
      const cdp=await page.createCDPSession();await cdp.send('DOM.enable');await cdp.send('CSS.enable');const {root}=await cdp.send('DOM.getDocument');
      for(const selector of ['.wf-template-heading h2','.wf-template-choice strong','.wf-template-choice:nth-child(2) strong','.wf-template-intro','.wf-template-use']){
        const {nodeId}=await cdp.send('DOM.querySelector',{nodeId:root.nodeId,selector});const {fonts}=await cdp.send('CSS.getPlatformFontsForNode',{nodeId});
        const style=await page.$eval(selector,node=>{const style=getComputedStyle(node);return {text:node.textContent,family:style.fontFamily,weight:style.fontWeight,size:style.fontSize,lineHeight:style.lineHeight,spacing:style.letterSpacing};});report.push({client,selector,...style,fonts});
      }
      await page.evaluate(()=>document.fonts.ready);await page.screenshot({path:path.join(out,'typography-'+stage+'-'+client+'.png')});await page.close();
    }
    fs.writeFileSync(path.join(out,'typography-'+stage+'.json'),JSON.stringify(report,null,2));console.log(JSON.stringify({stage,report,out}));return;
  }
  if(process.argv.includes('--empty-only')){
    const page=await browser.newPage();await page.setViewport({width:1440,height:960});await page.goto(origin+'/desktop');
    await page.evaluate(()=>templates=[]);await page.click('#workflow-launch');await page.waitForSelector('.wf-template-picker');
    assert.equal(await page.evaluate(()=>lingerWorkflows.state.definition),null,'empty workspace waits for a template choice');
    await verifyCustomTemplate(page);
    await page.click('.wf-new-template');
    await page.click('.wf-template-choice:nth-child(2)');await page.click('.wf-template-use');await page.waitForSelector('.wf-step');
    assert.ok(await page.evaluate(()=>lingerWorkflows.state.definition.steps.every(step=>step.target.engine==='antigravity')),'first creation uses the selected template');
    assert.equal(await page.evaluate(()=>calls.filter(call=>call.name==='save').length),1,'choosing a preset keeps it as a draft');
    await page.click('[data-wf-close]');await page.waitForFunction(()=>!lingerWorkflows.state.open);
    const phone=await browser.newPage();await phone.setViewport({width:390,height:844,isMobile:true});await phone.goto(origin+'/phone');
    await phone.evaluate(()=>templates=[]);await phone.click('#workflow-launch');await phone.waitForSelector('.wf-new-template');await phone.click('.wf-new-template');await phone.waitForSelector('.wf-template-picker');
    await verifyCustomTemplate(phone);
    await phone.click('[data-wf-back]');await phone.click('.wf-new-template');await phone.waitForSelector('.wf-template-picker');
    await phone.evaluate(()=>lingerWorkflows.resetAccount());assert.equal(await phone.$('.wf-template-picker'),null,'account reset removes the old template selection');
    assert.equal(await phone.$eval('.wf-panel',panel=>panel.inert),false,'account reset unlocks the workbench');
    await phone.click('#workflow-launch');await phone.waitForSelector('.wf-new-template');assert.equal(await phone.$('.wf-template-picker'),null,'reopening does not expose the previous account dialog');
    await phone.click('.wf-new-template');await phone.waitForSelector('.wf-template-picker');await phone.keyboard.press('Escape');
    console.log('PASS: desktop and phone create, save and reopen a custom code template without a project; starting still requires a project. Preset selection and account reset passed.');return;
  }
  const results=[],compactOnly=process.argv.includes('--compact-only'),motionOnly=process.argv.includes('--motion-only');
  const layouts=compactOnly?[[844,390,'phone'],[320,320,'phone']]:motionOnly?[[390,844,'phone']]:[[1440,960,'desktop'],[1024,820,'desktop'],[768,900,'desktop'],[390,844,'phone'],[320,640,'phone']];
  const onlyLayout=process.argv.find(arg=>arg.startsWith('--layout='))?.slice('--layout='.length);
  for(const theme of motionOnly?['dark']:['dark','light'])for(const [width,height,client] of layouts){
    if(onlyLayout&&onlyLayout!==theme+'-'+width)continue;
    const page=await browser.newPage(),errors=[];page.setDefaultTimeout(7000);page.on('pageerror',error=>errors.push(error.message));await page.setViewport({width,height,isMobile:client==='phone',hasTouch:client==='phone'});
    await page.goto(origin+'/'+client);await page.evaluate(theme=>document.documentElement.dataset.theme=theme,theme);await page.click('#workflow-launch');await page.waitForFunction(()=>!lingerWorkflows.state.loading&&!!lingerWorkflows.state.catalog);
    const prefix=theme+'-'+width;
    if(motionOnly){
      await page.click('[data-wf-tab="runs"]');
      const motion=await page.evaluate(async()=>{
        const nav=document.querySelector('.wf-phone-tabs');const animation=nav.getAnimations({subtree:true}).find(animation=>animation.transitionProperty==='transform');
        if(!animation)return {found:false};animation.playbackRate=.1;animation.currentTime=100;await new Promise(requestAnimationFrame);
        const middle=new DOMMatrix(getComputedStyle(nav,'::before').transform).m41;animation.finish();await new Promise(requestAnimationFrame);
        return {found:true,middle,end:new DOMMatrix(getComputedStyle(nav,'::before').transform).m41};
      });
      assert.ok(motion.found&&motion.middle>0&&motion.middle<motion.end,'tab indicator interpolates at 10% playback');
      fs.writeFileSync(path.join(out,'motion.json'),JSON.stringify(motion,null,2));
      await page.click('[data-wf-tab="templates"]');
    }
    await page.evaluate(()=>Promise.all(document.getAnimations().filter(animation=>animation.effect.getTiming().iterations!==Infinity).map(animation=>animation.finished.catch(()=>{}))));
    await page.evaluate(()=>document.fonts.ready);await page.screenshot({path:path.join(out,prefix+'-library.png')});
    await page.click('.wf-new-template');await page.waitForSelector('.wf-template-picker');
    const draft=await page.evaluate(()=>JSON.stringify(lingerWorkflows.state.definition));
    await page.click('.wf-template-choice:nth-child(2)');await page.waitForFunction(()=>document.querySelector('.wf-template-preview h3').textContent==='Antigravity 文本接力');
    assert.equal(await page.evaluate(()=>JSON.stringify(lingerWorkflows.state.definition)),draft,'browsing templates does not replace the current draft');
    assert.equal(await page.evaluate(()=>calls.some(call=>['start','save'].includes(call.name))),false);
    assert.equal(await page.$$('.wf-template-preview [data-role="text"]').then(rows=>rows.length),2,'preview follows selected template');
    // Rapid selection converges on the newest choice and leaves one preview.
    await page.evaluate(()=>{const choices=document.querySelectorAll('.wf-template-choice');choices[0].click();choices[1].click();choices[0].click();});
    await page.waitForFunction(()=>document.querySelector('.wf-template-preview h3').textContent==='计划、实现与独立审查');
    assert.equal(await page.$$('.wf-template-preview').then(rows=>rows.length),1);
    assert.ok(await page.$eval('.wf-template-use',button=>{const r=button.getBoundingClientRect();return r.top>=0&&r.bottom<=innerHeight;}),'template action stays reachable');
    assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),'picker does not overflow the page');
    await page.evaluate(()=>document.fonts.ready);await page.screenshot({path:path.join(out,prefix+'-picker.png')});
    await page.keyboard.press('Escape');assert.equal(await page.$('.wf-template-picker'),null);assert.equal(await page.evaluate(()=>document.activeElement.classList.contains('wf-new-template')),true,'cancel returns focus to creation action');
    await page.click('.wf-new-template');await page.click('.wf-template-use');await page.waitForSelector('.wf-step');
    assert.equal(await page.evaluate(()=>lingerWorkflows.state.definition.revision),0);
    await page.waitForFunction(()=>document.activeElement===document.querySelector('.wf-brief textarea'));
    assert.equal(await page.evaluate(()=>document.activeElement.tagName),'TEXTAREA','task receives initial focus');
    await fill(page,'这次要完成的任务','完善工作流配置体验，验证模板保存、交接和启动。');
    assert.equal(await page.evaluate(()=>calls.some(call=>call.name==='start')),false,'creating a draft never starts execution');
    if(client==='desktop'){
      await page.click('[data-wf-step-link="review"]');await page.waitForFunction(()=>document.activeElement.closest('.wf-step')?.dataset.stepId==='review');
      await fill(page,'步骤名称','需求与验收计划');
      assert.equal(await page.$eval('[data-flow-name="plan"]',node=>node.textContent),'需求与验收计划','renaming is reflected in handoff overview');
    }else{
      await page.click('.wf-step-summary');await page.waitForSelector('.wf-step-fold[open] .wf-step',{visible:true});
      await page.evaluate(()=>lingerWorkflows.refresh());assert.equal(await page.$$('.wf-step-fold[open]').then(rows=>rows.length),1,'refresh preserves expansion');
      await page.click('.wf-step-fold[open] > summary');
    }
    await page.evaluate(()=>document.querySelector('.wf-body').scrollTop=0);
    await page.evaluate(()=>document.fonts.ready);await page.screenshot({path:path.join(out,prefix+'-editor.png')});
    await clickText(page,'.wf-btn','保存模板');await page.waitForFunction(()=>!lingerWorkflows.state.busy&&lingerWorkflows.state.definition.revision===1);
    assert.equal(await page.evaluate(()=>calls.filter(call=>call.name==='save').length),1,'save persists once');
    assert.equal(await page.evaluate(()=>calls.filter(call=>call.name==='start').length),0,'save does not start');
    await page.evaluate(()=>window.failSave=true);await clickText(page,'.wf-btn','保存模板');await page.waitForFunction(()=>!lingerWorkflows.state.busy&&lingerWorkflows.state.error.includes('保存失败'));
    assert.equal(await page.evaluate(()=>lingerWorkflows.state.requirement),'完善工作流配置体验，验证模板保存、交接和启动。','failed save preserves task draft');
    await clickText(page,'.wf-btn','保存模板');await page.waitForFunction(()=>!lingerWorkflows.state.busy&&lingerWorkflows.state.definition.revision===2);
    await page.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'reduce'}]);
    if(client==='phone')await page.click('[data-wf-back]');
    await page.click('.wf-new-template');
    await page.waitForSelector('.wf-template-picker');await page.click('.wf-template-choice:nth-child(2)');assert.equal(await page.$eval('.wf-template-preview',node=>node.getAnimations().length),0,'reduced motion skips travel');await page.keyboard.press('Escape');
    if(client==='phone'){await page.$$eval('.wf-nav-item',items=>items.find(item=>item.textContent.startsWith('计划、实现与独立审查')).click());}
    await clickText(page,'.wf-btn','开始运行');await page.waitForSelector('.wf-timeline');assert.equal(await page.evaluate(()=>calls.filter(call=>call.name==='start').length),1,'only explicit start executes');
    await page.evaluate(()=>document.fonts.ready);await page.screenshot({path:path.join(out,prefix+'-run.png')});assert.deepEqual(errors,[]);results.push({theme,width,client,passed:true});await page.close();
  }
  fs.writeFileSync(path.join(out,compactOnly?'compact-results.json':motionOnly?'motion-results.json':'results.json'),JSON.stringify({modelCalls:0,results},null,2));console.log(JSON.stringify({passed:true,layouts:results.length,modelCalls:0,out}));
})().catch(error=>{console.error(error);process.exitCode=1;}).finally(async()=>{if(browser)await browser.close();server.close();});
