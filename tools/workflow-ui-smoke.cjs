// UI contract tests; model execution is separately covered by workflow-live-check.
'use strict';
const fs=require('fs'),path=require('path'),http=require('http'),assert=require('assert'),os=require('os');
const puppeteer=require(process.env.LINGER_PUPPETEER_MODULE||path.join(os.tmpdir(),'linger-mobile-probe','node_modules','puppeteer-core'));
const root=path.join(__dirname,'..');const mobileHistorySource=fs.readFileSync(path.join(root,'src-tauri/src/mobile/web/app.js'),'utf8').match(/window\.addEventListener\('popstate', \(e\) => \{[\s\S]*?\n  \}\);/)[0].replace('const lightboxOpen','window.__underlyingPops++;const lightboxOpen');const out=path.join(os.tmpdir(),'linger-workflow-ui');fs.mkdirSync(out,{recursive:true});
const template={schemaVersion:1,id:'fixture',revision:1,name:'计划与实现',workspace:'C:/project',runtimeFiles:[],verificationCommands:[],limits:{maxReworks:2,stepTimeoutMs:1800000,runTimeoutMs:7200000},steps:[
 {id:'plan',name:'ChatGPT 计划',role:'plan',target:{engine:'chatgpt',model:null,mode:null,sessionId:null},instruction:'写计划',inputs:[],repairTarget:null,confirmAfter:false},
 {id:'execute',name:'Grok 执行',role:'execute',target:{engine:'grok',model:null,mode:null,sessionId:null},instruction:'执行',inputs:['plan'],repairTarget:null,confirmAfter:false},
 {id:'review',name:'Claude Review',role:'review',target:{engine:'claude',model:null,mode:null,sessionId:null},instruction:'评审',inputs:['plan','execute'],repairTarget:'execute',confirmAfter:false}
]};
function run(d){return{id:'run-ui',revision:1,definition:d,status:'running',currentStep:0,requirement:'开发功能',attempts:[{stepIndex:0,status:'running',prompt:'exact handoff <img src=x onerror="window.__xss=1">'}],artifacts:[{stepId:'plan',body:'<script>window.__xss=1</script>'}],runWorkspace:null};}
const workflowCapabilities=['chatgpt','claude','grok','antigravity','kiro','kiro-ide','cursor','grok-bot'].map(engine=>({
 engine,workflowReady:true,supportedRoles:['plan','text','execute','review'],
 reviewAccess:['grok','claude'].includes(engine)?'snapshot':'evidence',
 sessionModels:!['grok-bot','kiro-ide'].includes(engine),requiresExistingSession:engine==='grok-bot',
 executionTransport:engine==='chatgpt'?'silent':null,sessionModes:['grok','claude'].includes(engine)
}));
const hostCatalog={startReceipts:true,executionEnabled:true,projectBranchExecution:true,optionalTimeouts:true,chatgptTransports:['desktop','silent'],
 sessionClients:[{id:'kiro',engines:['kiro','kiro-ide'],defaultEngine:'kiro'}],
 capabilities:workflowCapabilities,unavailableClients:[]};
const phoneModelCatalog={models:[
  {id:'phone-model',label:'手机选择模型',efforts:[{id:'low',label:'低',default:true},{id:'high',label:'高'}],
    params:[{id:'serviceTier',name:'速度',values:[{value:'standard',label:'标准',default:true},{value:'priority',label:'快速'}]}]},
  {id:'basic-model',label:'仅模型选项'},
  {id:'disabled-model',label:'不可用模型',disabled:true},
]};
const cursorModelCatalog={models:[{name:'cursor-fixture',label:'Cursor 选项模型',params:[
  {id:'effort',name:'推理强度',values:[{value:'low',label:'低'},{value:'high',label:'高'}]},
  {id:'fast',name:'速度',values:[{value:'false',label:'标准'},{value:'true',label:'快速'}]},
],variants:[
  {isMax:false,isDefaultNonMax:true,values:[{id:'effort',value:'low'},{id:'fast',value:'false'}]},
  {isMax:true,values:[{id:'effort',value:'high'},{id:'fast',value:'true'}]},
]}]};
let phoneRun=run(template);let phoneTemplates=[template];const phoneCalls=[],phoneAuth=[];let phoneReads=0;
let phoneProjectPaths=[],failProjectRead=false;
let phoneStartConflict=null;
const server=http.createServer((req,res)=>{const url=new URL(req.url,'http://local');
 if(/^\/assets\/fonts\/pingfang\/(pingfang\.css|pingfang-sc-(regular|medium|semibold)(-ui)?\.woff2)$/.test(url.pathname)||/^\/assets\/client-icons\/[\w-]+\.svg$/.test(url.pathname)){
   const mime={'.css':'text/css','.woff2':'font/woff2','.svg':'image/svg+xml'};
   const asset=path.join(root,'frontend',url.pathname);
   // The standalone repository omits the desktop font and brand artwork.
   if(!fs.existsSync(asset)){res.statusCode=404;res.end();return;}
   res.setHeader('content-type',mime[path.extname(url.pathname)]);
   res.end(fs.readFileSync(asset));return;
 }
 if(/^\/assets\/[\w-]+\.(?:js|css)$/.test(url.pathname)){
   res.setHeader('content-type',url.pathname.endsWith('.js')?'text/javascript':'text/css');
   res.end(fs.readFileSync(path.join(root,'frontend',url.pathname)));return;
 }
 if(url.pathname==='/markdown-it.umd.min.js'){
   res.setHeader('content-type','text/javascript');
   res.end(fs.readFileSync(path.join(root,'src-tauri/src/mobile/web/markdown-it.umd.min.js')));return;
 }
 if(url.pathname==='/api/workflows'){phoneAuth.push({method:req.method,k:url.searchParams.get('k'),s:url.searchParams.get('s')});if(url.searchParams.get('k')!=='fixture-token'&&!(url.searchParams.get('s')==='fixture-account'&&!url.searchParams.has('k'))){res.writeHead(401);res.end('{}');return;}res.setHeader('content-type','application/json');if(req.method==='GET'&&url.searchParams.get('view')==='project-groups'){
   if(failProjectRead){failProjectRead=false;res.writeHead(503);res.end(JSON.stringify({error:'offline'}));return;}
   const groups=phoneProjectPaths.map(path=>({path,name:path.split('/').at(-1),key:path.toLowerCase()}));
   res.end(JSON.stringify({groups,selectedKey:(url.searchParams.get('workspace')||'').toLowerCase()}));return;
}if(req.method==='GET'){phoneReads++;res.end(JSON.stringify({templates:phoneTemplates,runs:[phoneRun],catalog:{templates:[template],...hostCatalog}}));return;}let body='';req.on('data',c=>body+=c);req.on('end',()=>{const b=JSON.parse(body);phoneCalls.push(b);if(b.action==='branches'){res.end(JSON.stringify({current:'main',branches:['main','feature/review']}));return;}if(b.action==='save'){const old=phoneTemplates.find(d=>d.id===b.definition.id);if((old?.revision||0)!==b.definition.revision){res.writeHead(409);res.end(JSON.stringify({error:'workflow_revision_conflict'}));return;}const d={...b.definition,revision:b.definition.revision+1};phoneTemplates=[...phoneTemplates.filter(t=>t.id!==d.id),d];res.end(JSON.stringify(d));return;}if(b.action==='delete'){phoneTemplates=phoneTemplates.filter(d=>d.id!==b.id);res.end('null');return;}if(b.action==='sessions'){res.end(JSON.stringify([{id:'grok-existing',title:'已有执行会话'}]));return;}if(b.action==='models'){res.end(JSON.stringify(phoneModelCatalog));return;}if(b.action==='preview'){res.end(JSON.stringify({prompt:'phone handoff preview'}));return;}if(b.action==='start'){if(phoneStartConflict){res.writeHead(409);res.end(JSON.stringify({error:phoneStartConflict}));return;}phoneRun=run(b.definition);phoneRun.requirement=b.requirement;res.end(JSON.stringify(phoneRun));return;}if(b.action==='export'){res.end(JSON.stringify({run:phoneRun,events:[{seq:1,kind:'fixture-event'}]}));return;}if(b.revision!==phoneRun.revision){res.writeHead(409);res.end(JSON.stringify({error:'workflow_revision_conflict'}));return;}if(b.action==='confirm_writers_stopped'){phoneRun.writerCheck='confirmed';}else if(b.action==='assign_repair_target'){phoneRun.currentStep=phoneRun.definition.steps.findIndex(step=>step.id===b.text);phoneRun.status='running';phoneRun.reason=null;}else phoneRun.status=b.action==='pause'?'paused':b.action==='resume'||b.action==='retry_quota'?'running':b.action==='answer'?'running':b.action==='takeover'&&phoneRun.reason==='rework_limit_reached'?'stopped':'stopping';phoneRun.revision++;res.end(JSON.stringify(phoneRun));});return;}
 const desktop=url.pathname==='/desktop';res.setHeader('content-type','text/html');res.end(`<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="stylesheet" href="/assets/linger-workflows.css"></head><body>${desktop?'<header class="linger-ui-titlebar"><button id="workflow-launch" class="linger-titlebar-settings wf-launch" type="button" aria-haspopup="dialog" aria-controls="linger-workflows" onclick="window.lingerWorkflows.open()">工作流</button></header>':'<section id="list-screen"><div class="search-row"></div></section>'}${desktop?`<script>window.__templates=[${JSON.stringify(template)}];window.__runs=[];window.__calls=[];window.__TAURI_INTERNALS__={transformCallback:fn=>{window.__workflowEvent=fn;return 1;},invoke:async(cmd,args={})=>{__calls.push([cmd,args]);if(cmd==='plugin:event|listen')return 1;if(cmd==='workflow_catalog')return {templates:[${JSON.stringify(template)}],...${JSON.stringify(hostCatalog)}};if(cmd==='workflow_branches')return {current:'main',branches:['main','feature/review']};if(cmd==='workflow_sessions')return [{id:'chatgpt-existing',title:'已有计划会话'},{id:'grok-existing',title:'已有执行会话'}];if(cmd==='get_state')throw Error('full application state must not load with the workflow editor');if(cmd==='workflow_list')return __templates;if(cmd==='workflow_runs')return __runs;if(cmd==='workflow_models')return args.engine==='cursor'?${JSON.stringify(cursorModelCatalog)}:{models:[{id:'real-model',label:'客户端模型'}]};if(cmd==='workflow_save'){let d=JSON.parse(JSON.stringify(args.definition));d.revision++;__templates=[d];return d;}if(cmd==='workflow_start'){let d=JSON.parse(JSON.stringify(args.definition));let r=${JSON.stringify(run(template)).replace(/</g,'\\u003c')};r.definition=d;__runs=[r];return r;}if(cmd==='workflow_control'){let r=__runs[0];if(args.revision!==r.revision)throw Error('workflow_revision_conflict');r.status=args.action==='pause'?'paused':args.action==='resume'||args.action==='retry_quota'?'running':'stopping';r.revision++;return r;}throw Error('unexpected '+cmd);}};</script>`:''}${desktop?'<script defer src="/assets/linger-dev-teams.js"></script>':''}<script defer src="/assets/linger-workflows.js"></script></body></html>`);
});
function repairFixture(multiple){
  const d=structuredClone(template);
  d.branch='feature/review';
  d.steps.at(-1).repairTarget=null;
  if(multiple)d.steps.splice(2,0,{...d.steps[1],id:'missing',name:'已失效的步骤'},{...d.steps[1],id:'patch',name:'修复实现'});
  const r=run(d);
  const findings=['P1','P1','P2'].map((severity,i)=>({severity,file:'src/app.rs',line:i+1,
    description:'问题 '+(i+1),impact:'影响本次交付',suggestion:'- 修复并验证 `validate`'}));
  const output={version:1,dispatchId:'review-attempt',status:'completed',
    summary:'**授权失效后仍然允许提交**，另有两处界面状态需要修复。',review:{verdict:'changes_requested',findings}};
  return {...r,status:'needs_input',reason:'review_has_no_repair_target',lastReview:'review-result',
    currentStep:d.steps.length-1,createdAt:Date.now(),outputs:{execute:'execute-result',...(multiple?{patch:'patch-result'}:{}),review:'review-result'},
    artifacts:[{id:'review-result',dispatchId:'review-attempt',stepId:'review',body:'```linger-workflow-result\n'+JSON.stringify(output)+'\n```'}],
    attempts:[{dispatchId:'review-attempt',stepIndex:d.steps.length-1,status:'succeeded'}]};
}

// Recorded findings from the third account-switching Review. Run IDs and workspace paths are fixtures.
const accountReviewFindings = [
  {
    severity: "P2",
    file: "frontend/assets/AppShell-BD2qs8dX.js",
    line: 3291,
    description: "workflowDesktopStep 已按派发和回合确认当前回复尚未入库，并返回去掉结果围栏的正文。外层随后又用整个会话的助手正文指纹去重。若前一步已存入相同正文，后一步的独立回复仍会被丢弃。",
    impact: "连续两个步骤给出相同结论时，桌面在后一步历史写入前看不到本次回复。仅存在于镜像的文本也可能完全消失。",
    suggestion: "对已确认归属的工作流回复使用当前回合的去重结果，并保留精确消息 ID 检查。增加两个不同派发返回相同正文的用例，验证第二条在入库前可见、入库后只显示一次。"
  },
  {
    severity: "P2",
    file: "src-tauri/src/mobile/web/app.js",
    line: 1838,
    description: "只有旧缓存正文以完整关闭围栏结尾时，代码才使用 workflowResultDispatchId。旧版列表尾消息有长度上限，较长的评审 JSON 可以在关闭围栏之前被截断。此时即使宿主发来同一消息已核实的精简正文，长度判断仍会保留更长的旧缓存。",
    impact: "手机重连后，用户在完整历史到达前仍会看到半截结果 JSON。新增的单条助手缓存用例使用的是完整围栏，未覆盖实际的尾消息截断。",
    suggestion: "当宿主已标记该消息的结果归属，且缓存含有与该派发匹配的结果开头时，允许用核实后的正文替换截断缓存。用短正文加超长 findings 构造旧尾消息，延迟完整历史，并同时验证普通流式长正文仍可保留。"
  },
  {
    severity: "P2",
    file: "frontend/assets/linger-client-accounts.js",
    line: 380,
    description: "桌面发起登录后，若宿主已启动官方登录但响应丢失，恢复分支只回读账号列表。待完成的登录尚未改变列表，observedLogin 仍为 false，后续后台刷新也会跳过 loginStatus。",
    impact: "登录仍在进行时，「登录并添加账号」会重新可点。若本次登录失败，页面无法从后台轮询取得失败原因。",
    suggestion: "登录响应丢失后查询 loginStatus，以宿主返回的 pending、完成或失败状态恢复按钮和轮询。复用已有的丢响应测试夹具，覆盖登录已启动后分别成功和失败的情况。"
  },
  {
    severity: "P2",
    file: "frontend/assets/linger-chatgpt-mirror.js",
    line: 66,
    description: "对于缺少可匹配原生消息 ID 和回合 ID 的用户镜像，workflowOwnerIndex 在检查时间前直接返回 -1。即使同一时间只有一条带相同 dispatch 标识的宿主提问，也无法识别其回显。AppShell 又对这类提示跳过了常规正文去重。",
    impact: "桌面会同时显示精简后的用户需求和带有 Task、Input data 的原始投递提示。当前烟测为提问标记显式提供了原生回合或用户 ID。",
    suggestion: "为缺少原生标识的已存投递保留可确认的匹配路径，例如唯一派发与提问时间同时吻合。补测无 facet 的真实回显，并保留不同回合手工粘贴旧提示的现有断言。"
  }
];

function exhaustedFixture() {
  const definition = structuredClone(template);
  definition.name = 'ChatGPT';
  definition.branch = 'linger/repair-account-switching';
  definition.steps = definition.steps.slice(1);
  const [code, review] = definition.steps;
  code.name = '代码编写'; review.name = 'Review';
  code.inputs = []; review.inputs = [code.id];
  code.target.engine = review.target.engine = 'chatgpt';
  const snapshot = '439636f78d08e7497cc4b289af5fdc4b37b2a97e';
  const commit = '5b8d15accb15a3301edd38494ede085a1521325f';
  const attempts = [], artifacts = [];
  for (const ordinal of [1, 2, 3]) {
    for (const [stepIndex, step] of definition.steps.entries()) {
      const dispatchId = step.id + '-dispatch-' + ordinal;
      const id = step.id + '-result-' + ordinal;
      const current = ordinal === 3;
      const summary = !stepIndex ? '本轮修改已提交。' : current
        ? '## 复审结果\n\n已复审全部 29 个文件。上轮 6 项均有修订，仍需修复桌面跨回合回复去重、手机截断尾消息恢复、桌面登录回执丢失及缺少原生标识的提问回显。当前快照未附独立执行记录。'
        : '这份历史评审已经处理。';
      const result = {version:1, dispatchId, status:'completed', summary};
      if (stepIndex) result.review = {verdict:'changes_requested', findings:current ? accountReviewFindings.map((finding,index)=>index===0
        ? {...finding, description:finding.description+'\n\n- **观察结果**'} : finding) : [
        {severity:'P1', impact:'已解决的历史问题', file:'old.js', line:99, description:'旧的诊断', suggestion:'旧的建议'}
      ]};
      attempts.push({stepIndex, ordinal, dispatchId, artifactId:id, status:'succeeded', outbox:'accepted', prompt:step.name+' 的任务原文',
        sessionId:step.id+'-session-'+ordinal});
      artifacts.push({id, stepId:step.id, dispatchId, codeSnapshotId:current ? snapshot : 'previous-snapshot',
        body:summary+'\n\n```linger-workflow-result\n'+JSON.stringify(result)+'\n```'});
    }
  }
  const commands = ['rust-targeted','installed-engine-fixture','browser-client-accounts','browser-quota',
    'browser-phone-transcript','desktop-echo','patch-check','git-production-match'].map(name => (
      {name, argv:['fixture',name], exitCode:0, status:'passed', stdout:'fixture output', stderr:''}
    ));
  return {...run(definition), status:'needs_input', reason:'rework_limit_reached', currentStep:1, createdAt:Date.now(),
    codeSnapshotId:snapshot, runWorkspace:'C:/projects/account-switching/repair', reworks:{review:2},
    lastReview:artifacts.at(-1).id, outputs:{execute:'execute-result-3',review:'review-result-3'}, attempts, artifacts,
    sessions:{execute:'configured-execute-session',review:'review-session-3'},
    verification:{snapshotId:snapshot, status:'not_run', commands:[], executorReport:{
      version:1, source:'executor', dispatchId:'execute-dispatch-3', snapshotId:snapshot, executorCommitId:commit,
      treeId:'081283bba2391f7ab2c47445dd870a0e5d988781', status:'passed', commands,
      manualAcceptance:{status:'not_run',scope:'安装版桌面与配对真机'}
    }}};
}

async function checkExecutionTimeline(browser,origin){
  const fixture={...exhaustedFixture(),id:'execution-timeline',status:'stopped',writerCheck:'confirmed'};
  const events=[];
  const add=(kind,offset,details)=>events.push({runId:fixture.id,seq:events.length+1,kind,
    at:fixture.createdAt+offset*1000,...(details?{details}:{})});
  const [code1,review1,code2,review2,code3,review3]=fixture.attempts;
  const start=(attempt,offset,details)=>{
    attempt.startedAt=fixture.createdAt+offset*1000;
    add('dispatch_claimed',offset,details);
    add('delivery_recorded',offset,details&&{...details,outbox:'accepted',attemptStatus:'running'});
  };
  add('run_started',0);
  start(code1,1);add('client_result',2);
  start(review1,3);add('client_result',4);
  add('repair_target_assigned',5);
  start(code2,6);add('client_result',7);
  start(review2,8);add('client_result',9);
  code3.notBefore=fixture.createdAt+9000;
  const dispatch=(a)=>({dispatchId:a.dispatchId,status:'running',attemptStatus:'dispatching'});
  const result=(a)=>({dispatchId:a.dispatchId,artifactId:a.artifactId,attemptStatus:'succeeded',outbox:'accepted'});
  const pendingRepair={dispatchId:code3.dispatchId,attemptStatus:'queued',outbox:'pending'};
  add('repair_source_changed',9.1,{...pendingRepair,status:'needs_input',reason:'repair_source_changed'});
  add('repair_resumed',9.2,{...pendingRepair,status:'running',previousStatus:'needs_input'});
  add('repair_source_reconciled',9.3,{...pendingRepair,status:'running'});
  add('dispatch_claimed',10,dispatch(code3));
  add('delivery_recorded',10,{...dispatch(code3),outbox:'pending',attemptStatus:'queued'});
  start(code3,12,dispatch(code3));
  add('recovery_required',14,{...dispatch(code3),status:'needs_reconcile',reason:'restart_requires_delivery_reconciliation'});
  add('client_result',16,{...result(code3),status:'running',previousStatus:'needs_reconcile',queuedDispatchId:review3.dispatchId});
  start(review3,17,dispatch(review3));
  add('client_result',20,{...result(review3),status:'needs_input',reason:'rework_limit_reached',rework:{used:2,limit:2}});
  add('stop_requested',21,{status:'stopped',previousStatus:'needs_input',reason:'rework_limit_reached'});
  fixture.revision=events.length;
  for(const [mode,legacyHost] of [['desktop',false],['phone',false],['phone',true]]){
    const phone=mode==='phone',page=await browser.newPage();
    try{
      await page.setViewport(phone?{width:320,height:720,isMobile:true,hasTouch:true}:{width:1280,height:900});
      await page.goto(origin+'/'+mode+(phone?'?k=fixture-token':''));
      await page.evaluate(({fixture,events,catalog,legacyHost})=>{
        window.__runs=[fixture];
        window.__timelineEvents=events;
        window.__timelineReads=[];
        let failOnce=true;
        const read=(action,{runId,afterSeq})=>{
          if(runId!==fixture.id)throw Error('wrong run');
          __timelineReads.push([action,afterSeq]);
          if(failOnce){failOnce=false;throw Error('fixture offline');}
          return __timelineEvents.filter(e=>e.seq>afterSeq).slice(0,6);
        };
        if(window.__TAURI_INTERNALS__){
          const invoke=__TAURI_INTERNALS__.invoke;
          __TAURI_INTERNALS__.invoke=async(command,args)=>command==='workflow_events'?read(command,args):invoke(command,args);
        }else{
          window.lingerMobileApi=async(_url,payload)=>{
            if(payload?.action==='events'){
              if(legacyHost)throw Error('revision_missing');
              return read(payload.action,payload);
            }
            if(payload?.action==='get')return {events:read(payload.action,payload)};
            return {runs:__runs,templates:catalog.templates,catalog};
          };
        }
      },{fixture,events,legacyHost,catalog:{templates:[template],...hostCatalog}});
      await page.click('#workflow-launch');
      if(phone){
        await page.waitForSelector('[data-wf-tab="runs"]',{visible:true});
        await page.click('[data-wf-tab="runs"]');
      }
      const runEntry='[data-wf-focus="run-history:'+fixture.id+'"]';
      await page.waitForSelector(runEntry,{visible:true});
      await page.click(runEntry);
      const panel='.wf-execution-timeline',heading=panel+' > summary';
      await page.waitForSelector(heading,{visible:true});
      assert.match(await page.$eval('.wf-run-step-ordinal',n=>n.textContent),/执行 3 次 · 评审返工 2 次/);
      assert.deepEqual(await page.evaluate(()=>__timelineReads),[],'event history loads only on disclosure');
      await page.focus(heading);
      await page.keyboard.press('Enter');
      await page.waitForSelector('[data-wf-focus="execution-retry"]',{visible:true});
      await page.click('[data-wf-focus="execution-retry"]');
      await page.waitForFunction(n=>document.querySelectorAll('.wf-execution-event').length===n,{},events.length);
      assert.deepEqual(await page.evaluate(()=>__timelineReads.map(([,after])=>after)),[0,0,6,12,18,24]);
      assert.equal(await page.evaluate(()=>__timelineReads.at(-1)[0]),phone?legacyHost?'get':'events':'workflow_events');
      const rows=await page.$$eval('.wf-execution-event',ns=>ns.map(n=>n.innerText));
      assert.match(rows[7],/手动安排返工[\s\S]*已安排第 1 \/ 2 轮返工 · 代码编写 · 第 2 次/);
      const auto=rows.find(line=>line.includes('已安排第 2 / 2 轮返工'));
      assert.match(auto,/评审要求修改[\s\S]*代码编写 · 第 3 次/);
      assert(rows.some(line=>line.includes('已自动恢复待执行的返工')));
      assert(rows.some(line=>line.includes('已按当前工作区准备返工')));
      assert(rows.some(line=>line.includes('客户端忙，等待重试')));
      assert(rows.some(line=>line.includes('恢复后 · 已收到结果')));
      assert.match(rows.at(-2),/评审要求修改[\s\S]*返工额度已用完（2 \/ 2）/);
      assert.match(rows.at(-1),/运行已停止/);
      assert.ok(await page.$eval(panel,n=>n.scrollWidth<=n.clientWidth+1));
      await page.$eval(heading,n=>n.scrollIntoView({block:'start'}));
      if(!legacyHost)await page.screenshot({path:path.join(out,'execution-timeline-'+mode+'.png')});
      await page.evaluate(()=>document.documentElement.dataset.theme='light');
      if(!legacyHost)await page.screenshot({path:path.join(out,'execution-timeline-'+mode+'-light.png')});

      const input='[data-wf-focus="input-execution-8"]';
      await page.click(input);
      assert.equal(await page.$eval('.wf-reader pre',n=>n.textContent),code2.prompt);
      await page.keyboard.press('Escape');
      await page.waitForSelector('.wf-reader',{hidden:true});
      await page.waitForFunction(s=>document.activeElement.matches(s),{},input);
      const lastResult='[data-wf-focus="execution-output-'+events.at(-2).seq+'"]';
      await page.click(lastResult);
      assert.equal(await page.$eval('.wf-reader pre',n=>n.textContent),fixture.artifacts.at(-1).body);
      await page.keyboard.press('Escape');
      await page.waitForSelector('.wf-reader',{hidden:true});

      await page.evaluate(async()=>{
        const [run]=__runs;
        const revision=run.revision+1;
        __runs=[{...run,revision}];
        const at=__timelineEvents.at(-1).at+1000;
        __timelineEvents.push({runId:run.id,seq:revision,kind:'writers_settled',at,details:{status:'stopped'}});
        await lingerWorkflows.refresh(true,{background:true});
      });
      await page.waitForFunction(()=>document.querySelector('.wf-execution-event:last-child')?.innerText.includes('后台任务已结束'));
      assert.equal(await page.evaluate(()=>__timelineReads.at(-1)[1]),fixture.revision);
      assert.ok(await page.$eval(panel,n=>n.open));
      await page.waitForFunction(s=>document.activeElement.matches(s),{},lastResult);
    }finally{await page.close();}
  }
}

async function loadMarkdownPreview(page,origin,phone){
  if(phone){
    const mobile=path.join(root,'src-tauri/src/mobile/web');
    const html=fs.readFileSync(path.join(mobile,'index.html'),'utf8');
    const sprite=html.split('<!-- client-icons:start -->')[1].split('<!-- client-icons:end -->')[0];
    const app=fs.readFileSync(path.join(mobile,'app.js'),'utf8');
    await page.evaluate(svg=>document.body.insertAdjacentHTML('afterbegin',svg),sprite);
    await page.addScriptTag({content:app.slice(app.indexOf('const LINGER_MOBILE_CLIENT_ICONS'),app.indexOf('function lingerMobileNormalizeEngine'))});
  }
  // Public standalone has the portable phone parser, not the private desktop vendor bundle.
  await page.addScriptTag({url:origin+'/markdown-it.umd.min.js'});
  await page.addStyleTag({url:origin+'/assets/linger-artifacts.css'});
  await page.addScriptTag({url:origin+'/assets/linger-artifacts.js'});
}

async function checkRunHistory(browser,origin){
  const longTask='修复发票预览中的换行\n保留 <invoice-total> 标签，并核对订单编号。\n'+'INV2026'.repeat(60);
  const tasks=['核对订单导出的金额',longTask,undefined];
  const createdAt=Date.now()-60000;
  const runs=tasks.map((requirement,index)=>({...run(template),id:'history-'+index,requirement,createdAt}));
  const reason='client_disconnected_requires_reconciliation',question='请确认发票的日期范围。';
  runs[2]={...runs[2],status:'needs_reconcile',reason};
  const attempts=[[0,1,'succeeded'],[0,2,'succeeded'],[1,1,'succeeded'],[1,2,'needs_input']].map(([stepIndex,ordinal,status])=>({
    stepIndex,ordinal,status,dispatchId:stepIndex+'-'+ordinal,artifactId:'result-'+stepIndex+'-'+ordinal,prompt:'输入 '+stepIndex+'-'+ordinal
  }));
  const artifacts=attempts.map(a=>({id:a.artifactId,dispatchId:a.dispatchId,stepId:template.steps[a.stepIndex].id,sha256:a.artifactId,body:'轮次 '+a.ordinal}));
  for(const mode of ['desktop','phone']){
    const phone=mode==='phone',page=await browser.newPage();
    try{
      await page.setViewport(phone?{width:320,height:720,isMobile:true,hasTouch:true}:{width:1280,height:900});
      await page.goto(origin+'/'+mode+(phone?'?k=fixture-token':''));
      await page.evaluate(({runs,catalog})=>{
        window.__runs=runs;
        if(!window.__TAURI_INTERNALS__)window.lingerMobileApi=async()=>({runs:window.__runs,templates:catalog.templates,catalog});
      },{runs,catalog:{templates:[template],...hostCatalog}});
      await page.click('#workflow-launch');
      if(phone){
        await page.waitForSelector('[data-wf-tab="runs"]');
        await page.click('[data-wf-tab="runs"]');
      }
      const list=phone?'.wf-phone-list':'.wf-nav section:last-child';
      const items=list+' .wf-nav-item';
      await page.waitForSelector(items,{visible:true});
      const rows=await page.$$eval(items,buttons=>buttons.map(button=>{
        const task=button.querySelector('.wf-nav-task');
        return {text:task.textContent,lines:task.clientHeight/parseFloat(getComputedStyle(task).lineHeight),
          meta:[...button.querySelectorAll('.wf-nav-meta')].map(meta=>meta.innerText),
          fits:button.scrollWidth<=button.clientWidth};
      }));
      assert.deepEqual(rows.map(row=>row.text),[tasks[0],'修复发票预览中的换行',template.name]);
      assert.deepEqual(rows.map(row=>row.lines),[1,1,1]);
      const timestamp=await page.evaluate(value=>new Date(value).toLocaleString(),createdAt);
      for(const [index,row] of rows.entries()){
        assert.deepEqual(row.meta,[template.name+' · '+(index===2?'待核对':'运行中'),'发起时间 '+timestamp]);
        assert.ok(row.fits,'history entry fits the available width');
      }
      assert.match(await page.$eval(items+' .wf-history-context',n=>n.innerText),/第 1\/3 步 · ChatGPT 计划/);
      if(phone){
        assert.deepEqual(await page.$$eval('.wf-body h2,.wf-body h3',ns=>ns.map(n=>n.innerText)),['运行记录']);
      }else{
        await page.$eval('.wf-brief textarea',n=>{
          window.__draftInput=n;n.focus();n.value='未发送的编辑草稿';n.dispatchEvent(new Event('input',{bubbles:true}));n.setSelectionRange(3,3);
        });
      }
      await page.evaluate(({attempts,artifacts,question})=>{
        window.__runs=__runs.map((r,i)=>i===1?{...r,revision:2,status:'needs_input',reason:question,currentStep:1,
          attempts,artifacts,outputs:{plan:'result-0-2'}}:r);
        if(window.__workflowEvent)__workflowEvent();
      },{attempts,artifacts,question});
      const pending=list+' [data-wf-focus="run-history:history-1"]';
      await page.waitForFunction((s,q)=>document.querySelector(s)?.innerText.includes(q),{timeout:7000},pending,question);
      assert.match(await page.$eval(pending,n=>n.innerText),/等你处理/);
      await page.evaluate(async()=>{
        const desktop=window.__TAURI_INTERNALS__,target=desktop||window,method=desktop?'invoke':'lingerMobileApi';
        const original=target[method];
        target[method]=async()=>{throw Error('offline fixture');};
        try{await lingerWorkflows.refresh(true,{background:true});}
        finally{target[method]=original;}
      });
      assert.ok(await page.$(list+' .wf-history-stale'),'cached history is marked when sync is lost');
      await page.evaluate(()=>lingerWorkflows.refresh(true,{background:true}));
      assert.equal(await page.$(list+' .wf-history-stale'),null);
      if(!phone)assert.ok(await page.evaluate(()=>document.activeElement===__draftInput&&__draftInput.selectionStart===3&&__draftInput.value==='未发送的编辑草稿'));
      await (await page.$(list)).screenshot({path:path.join(out,'run-history-'+mode+'.png')});
      const entry=await page.$(pending);
      if(phone)await entry.tap();
      else{await entry.focus();await page.keyboard.press('Enter');}
      const preview='.wf-task-preview',readTask='[data-wf-focus="read-run-task"]';
      await page.waitForSelector(readTask,{visible:true});
      assert.ok(await page.$eval(preview,n=>n.scrollHeight>n.clientHeight&&n.clientHeight===2*parseFloat(getComputedStyle(n).lineHeight)));
      assert.ok(await page.$eval('[data-wf-answer]',n=>n.getBoundingClientRect().top<document.querySelector('.wf-body').getBoundingClientRect().bottom));
      await page.screenshot({path:path.join(out,'run-task-detail-'+mode+'.png')});
      await page.click(readTask);
      assert.equal(await page.$eval('.wf-reader .wf-task-full',n=>n.innerText),longTask);
      assert.equal(await page.$('.wf-task-full invoice-total'),null);
      await page.keyboard.press('Escape');
      await page.waitForSelector('.wf-reader',{hidden:true});
      if(!await page.$eval('.wf-run-steps',n=>n.open))await page.click('.wf-run-steps > summary');
      const plan='[data-wf-disclosure="run-step:plan"]',execute='[data-wf-disclosure="run-step:execute"]';
      assert.deepEqual(await page.$$eval('.wf-run-step-heading strong',ns=>ns.map(n=>n.textContent)),template.steps.map(s=>s.name));
      assert.equal(await page.$('.wf-run-timeline > li:last-child details'),null,'an unstarted step has no empty toggle');
      assert.equal(await page.$('.wf-run-page > .wf-results'),null);
      assert.equal(await page.$eval(plan+' > summary .wf-run-step-ordinal',n=>n.textContent),'第 2 次尝试');
      const current=plan+' [data-wf-artifact="artifact-result-0-2"]';
      assert.equal(await page.$(current+' .wf-markdown'),null,'collapsed results are lazy');
      await page.click(plan+' > summary');
      await page.waitForSelector(current+' .wf-markdown',{visible:true});
      assert.equal(await page.$eval(current+' .wf-artifact-label',n=>n.textContent),'当前结果');
      assert.equal(await page.$eval(current+' .wf-markdown',n=>n.innerText),'轮次 2','one click shows the output');
      await page.click(current+' [aria-haspopup="dialog"]');
      assert.equal(await page.$eval('.wf-reader pre',n=>n.textContent),'输入 0-2');
      await page.keyboard.press('Escape');
      await page.waitForSelector('.wf-reader',{hidden:true});
      await page.$eval(execute+' > summary',n=>window.__pendingStepSummary=n);
      await page.evaluate(()=>lingerWorkflows.refresh(true,{background:true}));
      assert.ok(await page.evaluate(()=>__pendingStepSummary.isConnected),'an unchanged poll keeps pending-run controls in place');
      await page.click(execute+' > summary');
      const feedback=execute+' [data-wf-artifact="artifact-result-1-2"]';
      await page.waitForSelector(feedback+' .wf-markdown',{visible:true});
      assert.equal(await page.$eval(feedback+' .wf-artifact-label',n=>n.innerText),'本次反馈');
      for(const step of [plan,execute]){
        assert.equal(await page.$eval(step+' .wf-artifact-history',n=>n.open),false);
        assert.equal(await page.$eval(step+' .wf-artifact-history .wf-history-count',n=>n.innerText),'1 条');
      }
      const archive=plan+' .wf-artifact-history';
      await page.click(archive+' > summary');
      const old=archive+' .wf-history-entry';
      assert.equal(await page.$eval(old+' > summary',n=>n.innerText),'第 1 次尝试');
      await page.click(old+' > summary');
      await page.click(old+' [aria-haspopup="dialog"]');
      assert.equal(await page.$eval('.wf-reader pre',n=>n.textContent),'输入 0-1');
      await page.keyboard.press('Escape');
      await page.waitForSelector('.wf-reader',{hidden:true});
      await page.evaluate(()=>lingerWorkflows.refresh());
      assert.ok(await page.$eval(old,n=>n.open&&n.parentElement.open&&n.closest('.wf-run-step-detail').open),'refresh preserves expanded step and history');
      assert.equal(await page.$eval(execute+' .wf-artifact-history',n=>n.open),false,'each step keeps its own history state');
      await page.evaluate(()=>{
        const r=__runs[1];r.outputs={};r.status='running';r.currentStep=0;r.revision++;
        r.attempts.push({stepIndex:0,ordinal:3,status:'running',dispatchId:'0-3',prompt:'输入 0-3'});
        return lingerWorkflows.refresh(true,{background:true});
      });
      assert.equal(await page.$(plan+' .wf-artifact-label'),null,'rewind removes the previous current output');
      assert.match(await page.$eval(plan,n=>n.innerText),/等待本次输出/);
      assert.deepEqual(await page.$$eval(archive+' .wf-history-entry > summary',ns=>ns.map(n=>n.innerText)),['第 2 次尝试','第 1 次尝试']);
      await page.click(plan+' .wf-run-step-panel > [aria-haspopup="dialog"]');
      assert.equal(await page.$eval('.wf-reader pre',n=>n.textContent),'输入 0-3','new attempt keeps its own input before any output');
      await page.keyboard.press('Escape');
      await page.waitForSelector('.wf-reader',{hidden:true});
      await page.evaluate(()=>{
        const r=__runs[1],a=r.attempts.at(-1);
        r.status='failed';r.revision++;a.status='failed';a.artifactId='failed-3';
        r.artifacts.push({id:a.artifactId,stepId:'plan',dispatchId:a.dispatchId,body:'第三次失败的反馈'});
        return lingerWorkflows.refresh(true,{background:true});
      });
      await page.waitForSelector(plan+' [data-wf-artifact="artifact-failed-3"] .wf-markdown',{visible:true});
      assert.equal(await page.$eval(plan+' .wf-artifact-label',n=>n.innerText),'本次反馈');
      assert.match(await page.$eval(plan,n=>n.innerText),/第三次失败的反馈/);
      assert.equal(await page.$eval(archive+' .wf-history-count',n=>n.innerText),'2 条');
      if(phone)await page.click('[data-wf-back]');
      await page.click(list+' [data-wf-focus="run-history:history-2"]');
      const notice='.wf-run-page > .wf-reason';
      await page.waitForSelector(notice);
      assert.match(await page.$eval(notice,n=>n.innerText),/客户端已断开。.*是否已收到当前任务.*核对原客户端/);
      assert.ok(!(await page.$eval(notice,n=>n.innerText)).includes(reason));
      await page.click(notice+' details > summary');
      assert.equal(await page.$eval(notice+' pre',n=>n.innerText),reason);
      assert.equal(await page.$eval(readTask,n=>getComputedStyle(n).display),'none','a short or missing task fits directly in the detail header');
      assert.ok(await page.$eval('.wf-body',n=>n.scrollWidth<=n.clientWidth));
      await page.evaluate(()=>{
        window.__runs=__runs.map((r,i)=>i===2?{...r,requirement:'范围\n金额\n日期',revision:r.revision+1}:r);
        return lingerWorkflows.refresh(true,{background:true});
      });
      await page.waitForSelector(readTask,{visible:true});
      await page.click(readTask);
      assert.equal(await page.$eval('.wf-task-full',n=>n.innerText),'范围\n金额\n日期','short multiline tasks retain their original layout');
    }finally{await page.close();}
  }
}

async function checkRunArtifacts(browser,origin){
  const previous=phoneRun;
  const resultBlock=(dispatchId,summary)=>'```linger-workflow-result\n'+JSON.stringify({version:1,dispatchId,status:'completed',summary})+'\n```';
  const markdown=[
    '# 实现结果', '已完成 **界面验证**。', '- 已检查',
    '| 检查 | 状态 |\n| --- | --- |\n| 预览 | 通过 |',
    '```js\nconst value = 1;\n```',
    '<script>window.__artifactHtmlRan = true</script>',
    resultBlock('execute-attempt','实现完成')
  ].join('\n\n');
  const attempts=template.steps.map((_,stepIndex)=>({stepIndex,status:'succeeded',prompt:'本次交接'}));
  const fixture={...run(template),status:'succeeded',currentStep:template.steps.length,attempts,artifacts:[
    {stepId:'plan',dispatchId:'plan-attempt',body:'历史产物纯文本'},
    {id:'markdown',dispatchId:'execute-attempt',stepId:'execute',sha256:'markdown-fixture',body:markdown},
    {id:'summary',dispatchId:'review-attempt',stepId:'review',body:resultBlock('review-attempt','**评审通过**')}
  ]};
  try{
    for(const mode of ['desktop','phone']){
      const page=await browser.newPage();
      try{
        const phone=mode==='phone';
        await page.setViewport(phone?{width:320,height:720,isMobile:true,hasTouch:true}:{width:1280,height:900});
        const errors=[];page.on('pageerror',e=>errors.push(e.message));
        phoneRun=fixture;
        await page.goto(origin+'/'+mode+(phone?'?k=fixture-token':''));
        if(phone)await page.evaluate(()=>{document.documentElement.dataset.theme='light';});
        else await page.evaluate(run=>{__runs=[run];},fixture);
        await loadMarkdownPreview(page,origin,phone);
        await page.click('#workflow-launch');
        if(phone){
          await page.waitForSelector('[data-wf-tab="runs"]');
          await page.click('[data-wf-tab="runs"]');
        }
        const history=phone?'.wf-phone-list .wf-nav-item':'.wf-nav section:last-child .wf-nav-item';
        await page.waitForSelector(history);await page.click(history);
        const execute='[data-wf-disclosure="run-step:execute"]';
        const artifact=execute+' [data-wf-artifact="artifact-markdown"]', article=artifact+' .linger-artifact-article';
        await page.focus(execute+' > summary');await page.keyboard.press('Enter');
        await page.waitForSelector(article+' h1',{visible:true});
        assert.equal(await page.$eval(article+' h1',n=>n.textContent),'实现结果');
        assert.equal(await page.$eval(article+' strong',n=>n.textContent),'界面验证');
        assert.equal(await page.$eval(article+' li',n=>n.textContent),'已检查');
        assert.equal(await page.$eval(article+' li',n=>getComputedStyle(n).display),'list-item','Markdown lists keep their own layout inside the timeline');
        assert.deepEqual(await page.$$eval(article+' td',cells=>cells.map(n=>n.textContent)),['预览','通过']);
        assert.equal(await page.$eval(article+' pre > code.language-js',n=>n.textContent),'const value = 1;\n');
        assert.equal(await page.$(article+' script, '+article+' .language-linger-workflow-result'),null);
        assert.equal(await page.evaluate(()=>window.__artifactHtmlRan),undefined);
        assert.equal(await page.$eval(artifact+' .linger-artifact-metadata',n=>n.open),false);
        assert.ok(await page.$eval('.wf-body',n=>n.scrollWidth<=n.clientWidth+1));
        await page.$eval(artifact,n=>n.scrollIntoView({block:'center'}));
        await page.screenshot({path:path.join(out,'run-artifact-'+mode+'.png')});
        await page.click(artifact+' .linger-artifact-metadata summary');
        assert.match(await page.$eval(artifact+' .linger-artifact-metadata pre',n=>n.innerText),/execute-attempt/);
        await page.focus(execute+' > summary');
        await page.evaluate(()=>lingerWorkflows.refresh());
        assert.equal(await page.$eval(execute+' > summary',n=>n===document.activeElement&&n.parentElement.open),true);
        assert.equal(await page.$eval(artifact+' .linger-artifact-metadata',n=>n.open),true);
        const copy=artifact+' [data-wf-focus="copy-artifact-markdown"]';
        await page.evaluate(()=>Object.defineProperty(navigator,'clipboard',{configurable:true,value:{writeText:async text=>{window.__copiedResult=text;}}}));
        const widthBefore=await page.$eval(copy,n=>n.offsetWidth);
        await page.click(copy);
        await page.waitForSelector(copy+'[data-copied="true"]');
        assert.equal(await page.evaluate(()=>window.__copiedResult),markdown);
        assert.equal(await page.$eval(copy,n=>n.getAttribute('aria-label')),'已复制结果');
        assert.equal(await page.$eval(copy,n=>n.offsetWidth),widthBefore,'copy feedback does not move adjacent tools');
        await page.evaluate(()=>Object.defineProperty(navigator,'clipboard',{configurable:true,value:undefined}));
        await page.click(copy);
        await page.waitForSelector('.wf-copy-text');
        assert.equal(await page.$eval('.wf-copy-text',n=>n.value),markdown,'copy retains the exact source and result block');
        await page.keyboard.press('Escape');
        assert.equal(await page.$('.wf-copy-text'),null);
        await page.click('[data-wf-disclosure="run-step:review"] > summary');
        await page.waitForSelector('[data-wf-artifact="artifact-summary"] .linger-artifact-article strong');
        assert.equal(await page.$eval('[data-wf-artifact="artifact-summary"] .linger-artifact-article strong',n=>n.textContent),'评审通过');
        const legacy='[data-wf-artifact="artifact-plan-attempt"]';
        await page.click('[data-wf-disclosure="run-step:plan"] > summary');
        await page.waitForSelector(legacy+' .linger-artifact-article p');
        assert.equal(await page.$eval(legacy+' p',n=>n.textContent),'历史产物纯文本');
        assert.equal(await page.$eval(legacy+' .wf-artifact-label',n=>n.textContent),'已记录结果','legacy results stay readable without claiming they are current');
        assert.deepEqual(errors,[]);
      }finally{await page.close();}
    }
  }finally{phoneRun=previous;}
}

async function checkRunProgress(browser,origin){
  const previous=phoneRun,context=await browser.createBrowserContext();
  try{
    const page=await context.newPage();
    await page.setViewport({width:390,height:844,isMobile:true,hasTouch:true});
    const definition=structuredClone(template);
    definition.name='ChatGPT';
    definition.steps=definition.steps.slice(1);
    const [code,review]=definition.steps;
    code.name='代码编写';review.name='Review';
    code.target.engine=review.target.engine='chatgpt';
    code.inputs=[];review.inputs=[code.id];
    const attempt=(stepIndex,status,ordinal=1)=>({stepIndex,status,ordinal,prompt:'本次交接',dispatchId:stepIndex+'-'+ordinal});
    const repair=[attempt(0,'succeeded'),attempt(1,'succeeded'),attempt(0,'running',2)];
    phoneRun={...run(definition),attempts:repair,outputs:{},createdAt:Date.now(),
      artifacts:[{stepId:code.id,body:'实现结果'},{stepId:review.id,body:'评审意见'}]};
    const refresh=async changes=>{
      phoneRun={...phoneRun,...changes,revision:phoneRun.revision+1};
      await page.evaluate(()=>lingerWorkflows.refresh(true,{background:true}));
    };
    const stateText=()=>page.$eval('.wf-run-state',n=>n.textContent);
    const loopCount=()=>page.$eval('.wf-run-page',n=>n.getAnimations({subtree:true}).filter(a=>a.effect.getTiming().iterations===Infinity).length);
    const checkWidth=()=>page.$eval('.wf-body',n=>n.scrollWidth<=n.clientWidth+1);
    await page.goto(origin+'/phone?k=fixture-token');
    await page.click('#workflow-launch');
    await page.waitForSelector('[data-wf-tab="runs"]');
    await page.click('[data-wf-tab="runs"]');
    const refreshButton='[data-wf-refresh]';
    const visibleRefreshLabels=()=>page.$$eval('.wf-refresh-copy > span',labels=>
      labels.filter(label=>getComputedStyle(label).opacity!=='0').map(label=>label.textContent));
    const inlineAppearance=()=>page.$eval(refreshButton,n=>{
      const {backgroundColor,borderTopWidth}=getComputedStyle(n);
      return backgroundColor==='rgba(0, 0, 0, 0)'&&borderTopWidth==='0px'&&n.offsetHeight>=44;
    });
    const toolbarGeometry=()=>page.$$eval('.wf-toolbar, .wf-toolbar h1, [data-wf-refresh], [data-wf-close], .wf-body',
      nodes=>nodes.map(n=>[n.offsetLeft,n.offsetTop,n.offsetWidth,n.offsetHeight]));
    const listGeometry=await toolbarGeometry();
    assert.deepEqual(await visibleRefreshLabels(),['刷新']);
    assert.ok(await inlineAppearance(),'refresh uses an inline toolbar action with a touch-sized target');
    await page.evaluate(()=>{
      const {templates,runs,catalog}=lingerWorkflows.state;
      window.lingerMobileApi=()=>new Promise(resolve=>{
        window.__finishListRefresh=()=>resolve({templates,runs,catalog});
      });
    });
    await page.tap(refreshButton);
    await page.waitForFunction(()=>typeof window.__finishListRefresh==='function');
    assert.equal(await page.$eval(refreshButton,n=>n.dataset.state),'loading');
    assert.ok(await inlineAppearance(),'loading feedback shares the inline style');
    assert.deepEqual(await toolbarGeometry(),listGeometry,'list refresh keeps the control and navigation in place');
    assert.equal(await page.$$('.wf-phone-list .wf-nav-item').then(rows=>rows.length),1,'cached runs stay visible during refresh');
    await page.waitForFunction(()=>getComputedStyle(document.querySelector('.wf-refresh-copy .wf-refresh-loading')).opacity==='1');
    assert.deepEqual(await visibleRefreshLabels(),['刷新中'],'loading must not overlay the idle label');
    await page.screenshot({path:path.join(out,'workflow-refresh-loading.png')});
    await page.evaluate(()=>{__finishListRefresh();delete window.lingerMobileApi;});
    await page.waitForSelector(refreshButton+'[data-state="success"]');
    assert.deepEqual(await visibleRefreshLabels(),['已刷新']);
    assert.deepEqual(await toolbarGeometry(),listGeometry,'success uses the same toolbar geometry');
    assert.equal(await page.$eval('.wf-refresh-announcement',n=>n.textContent),'工作流已刷新');
    await page.click('.wf-phone-list .wf-nav-item');await page.waitForSelector('.wf-run-stage-name');
    assert.equal(await stateText(),'运行中');
    assert.equal(await page.$eval('.wf-run-stage-name',n=>n.textContent),code.name);
    assert.ok(await page.$eval('.wf-run-stage-name',n=>parseFloat(getComputedStyle(n).fontSize)>=25),'the current stage is the main heading on phone');
    assert.match(await page.$eval('.wf-run-position',n=>n.innerText),/第 2 次尝试/);
    assert.equal(await page.$eval('.wf-run-hint strong',n=>n.textContent),review.name);
    assert.equal(await page.$eval('.wf-run-timeline li:last-child',n=>n.dataset.status),'rerun');
    assert.equal(await loopCount(),2,'only the status glyph and the current segment loop');
    await page.evaluate(()=>{window.__liveGlyph=document.querySelector('.wf-run-glyph');window.__orbit=__liveGlyph.getAnimations()[0];});
    await page.evaluate(()=>lingerWorkflows.refresh(true,{background:true}));
    assert.ok(await page.evaluate(()=>__liveGlyph.isConnected&&__orbit===__liveGlyph.getAnimations()[0]),'a poll of the same revision does not restart motion');
    await page.screenshot({path:path.join(out,'run-progress-phone.png')});
    await page.click('[data-wf-focus="run-toggle"]');
    await page.waitForFunction(()=>document.querySelector('.wf-status').textContent==='已暂停');
    assert.equal(await loopCount(),0);
    assert.match(await page.$eval('.wf-run-hint',n=>n.textContent),/当前步骤仍在执行/);
    await page.screenshot({path:path.join(out,'run-progress-paused.png')});
    await page.click('[data-wf-focus="run-toggle"]');
    await page.waitForFunction(()=>document.querySelector('.wf-status').textContent==='运行中');
    const atReview=[...repair.slice(0,-1),attempt(0,'succeeded',2),attempt(1,'running',2)];
    await refresh({currentStep:1,attempts:atReview,outputs:{execute:'accepted'}});
    assert.equal(await page.$eval('.wf-run-page',n=>n.dataset.stepChange),'forward');
    assert.equal(await page.$eval('.wf-run-stage-name',n=>n.textContent),review.name);
    assert.equal(await page.$eval('.wf-run-step-total',n=>n.textContent),'已完成 1 / 2');
    assert.equal(await page.$eval('.wf-run-timeline [aria-current="step"] strong',n=>n.textContent),review.name);
    const controlsBefore=phoneCalls.length;
    await page.click('.wf-run-steps > summary');await page.click('.wf-run-locate');
    assert.ok(await page.$eval('.wf-run-steps',n=>n.open&&document.activeElement===n.querySelector('[aria-current="step"]')));
    await page.keyboard.press('Space');
    await page.keyboard.press('Tab');await page.keyboard.press('Enter');
    await page.waitForSelector('.wf-reader');await page.keyboard.press('Escape');await page.waitForSelector('.wf-reader',{hidden:true});
    assert.equal(phoneCalls.length,controlsBefore,'locating and inspecting the step sends no workflow command');
    await refresh({currentStep:0,attempts:repair,outputs:{}});
    assert.equal(await page.$eval('.wf-run-page',n=>n.dataset.stepChange),'back');
    await page.evaluate(async()=>{
      window.lingerMobileApi=()=>Promise.reject(Error('offline fixture'));
      await lingerWorkflows.refresh(true,{background:true});
      delete window.lingerMobileApi;
    });
    assert.equal(await stateText(),'同步中断');assert.equal(await loopCount(),0);
    await page.evaluate(()=>lingerWorkflows.refresh(true,{background:true}));
    assert.equal(await stateText(),'运行中');assert.equal(await loopCount(),2);
    await page.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'reduce'}]);
    assert.equal(await loopCount(),0,'reduced motion leaves all status information static');
    await page.setViewport({width:320,height:640,isMobile:true,hasTouch:true});
    await page.evaluate(()=>document.documentElement.dataset.theme='light');
    assert.ok(await checkWidth());
    await page.screenshot({path:path.join(out,'run-progress-light.png')});
    await page.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'no-preference'}]);
    for(const [runStatus,attemptStatus,label] of [
      ['running','queued','等待投递'],['running','dispatching','投递中'],['needs_input','needs_input','等你处理'],
      ['needs_reconcile','running','待核对'],['stopping','cancel_requested','停止中'],
      ['stopped','cancelled','已停止'],['failed','failed','失败'],
    ]){
      await refresh({status:runStatus,attempts:[attempt(0,attemptStatus)]});
      assert.equal(await stateText(),label);assert.equal(await loopCount(),0,label);assert.ok(await checkWidth());
    }
    await refresh({currentStep:2,status:'paused',attempts:[attempt(0,'succeeded'),attempt(1,'succeeded')],outputs:{execute:'code',review:'review'}});
    assert.equal(await page.$eval('.wf-run-stage-name',n=>n.textContent),'全部步骤已完成');
    assert.match(await page.$eval('.wf-run-hint',n=>n.textContent),/继续后结束/);
    await refresh({status:'succeeded'});
    assert.equal(await stateText(),'已完成');assert.equal(await loopCount(),0);
    assert.equal(await page.$('.wf-run-timeline [aria-current]'),null);
    assert.equal(await page.$eval('.wf-run-step-total',n=>n.textContent),'已完成 2 / 2');
  }finally{phoneRun=previous;await context.close();}
}

async function checkWriterConfirmation(browser,origin){
  const previous=phoneRun;
  const context=await browser.createBrowserContext();
  const selector='[data-wf-focus="confirm-writers-stopped"]';
  try{
    for(const phone of [true,false]){
      const page=await context.newPage();
      try{
        const fixture={...run(template),status:'stopped',writerCheck:'checking',attempts:[{stepIndex:0,status:'cancelled'}]};
        if(phone)phoneRun=fixture;
        await page.setViewport({width:phone?320:1280,height:phone?640:900,isMobile:phone,hasTouch:phone});
        await page.goto(origin+(phone?'/phone?k=fixture-token':'/desktop'));
        if(!phone)await page.evaluate(fixture=>{
          __runs=[fixture];
          const invoke=__TAURI_INTERNALS__.invoke;
          __TAURI_INTERNALS__.invoke=async(cmd,args)=>{
            if(cmd!=='workflow_control'||args.action!=='confirm_writers_stopped')return invoke(cmd,args);
            __calls.push([cmd,args]);
            if(args.revision!==__runs[0].revision)throw Error('workflow_revision_conflict');
            return (__runs[0]={...__runs[0],writerCheck:'confirmed',revision:args.revision+1});
          };
        },fixture);
        await page.click('#workflow-launch');
        if(phone){
          await page.waitForSelector('[data-wf-tab="runs"]');
          await page.click('[data-wf-tab="runs"]');
        }
        const entry=phone?'.wf-phone-list .wf-nav-item':'.wf-nav section:last-child .wf-nav-item';
        await page.waitForSelector(entry);
        await page.click(entry);
        const bodyText=()=>page.$eval('.wf-run-page',n=>n.textContent);
        const showCheck=async writerCheck=>{
          if(phone){
            phoneRun={...phoneRun,writerCheck};
            await page.evaluate(()=>lingerWorkflows.refresh(true,{background:true}));
          }else{
            await page.evaluate(writerCheck=>{
              __runs[0]={...__runs[0],writerCheck};
              return __workflowEvent();
            },writerCheck);
          }
        };
        assert.equal(await page.$(selector),null,'automatic checking does not prompt');
        assert.match(await bodyText(),/正在检查后台任务是否已停止/);
        await showCheck('confirmed');
        assert.equal(await page.$(selector),null,'automatically confirmed runs never prompt');
        assert.doesNotMatch(await bodyText(),/正在检查后台任务/);
        await showCheck(); // Older hosts omit the check state.
        await page.waitForSelector(selector,{visible:true});
        await showCheck('needs_confirmation');
        assert.equal(await page.$eval(selector,n=>n.textContent),'确认后台任务已停止');
        assert.ok(await page.$eval('.wf-body',n=>n.scrollWidth<=n.clientWidth+1));
        await page.screenshot({path:path.join(out,phone?'writer-confirmation-phone.png':'writer-confirmation-desktop.png')});

        const controls=async()=>phone?phoneCalls.filter(c=>c.action==='confirm_writers_stopped').length:
          page.evaluate(()=>__calls.filter(([cmd])=>cmd==='workflow_control').length);
        const before=await controls();
        async function answerDialog(accept){
          const answer=new Promise((resolve,reject)=>page.once('dialog',async dialog=>{
            try{
              const message=dialog.message();
              if(accept)await dialog.accept();else await dialog.dismiss();
              resolve(message);
            }catch(error){reject(error);}
          }));
          await page.click(selector);
          return answer;
        }
        const message=await answerDialog(false);
        assert.match(message,/在电脑上检查.*AI 会话.*终端命令和后台程序/);
        assert.match(message,/避免其他自动任务同时修改文件/);
        assert.equal(await controls(),before,'cancel keeps the background task unconfirmed');

        await page.focus(selector);
        await showCheck('confirmed');
        await page.waitForSelector(selector,{hidden:true});
        assert.equal(await page.$eval('[data-wf-refresh]',n=>document.activeElement===n),true);
        assert.equal(await controls(),before,'automatic confirmation needs no control request');

        await showCheck('needs_confirmation');
        await answerDialog(true);
        await page.waitForFunction(sel=>!lingerWorkflows.state.busy&&!document.querySelector(sel),{},selector);
        assert.equal(await controls(),before+1);
        assert.equal(await page.$eval('.wf-run-page',n=>n.dataset.status),'stopped');
      }finally{await page.close();}
    }
  }finally{phoneRun=previous;await context.close();}
}

async function checkVerificationEvidence(browser,origin){
  const previous=phoneRun, context=await browser.createBrowserContext();
  try{
    const diff='diff --git a/fixture.txt b/fixture.txt\n-old content\n+new <img src=x>\n';
    const report={
      version:1,source:'executor',snapshotId:'snapshot-a',dispatchId:'execute-attempt',status:'passed',
      commands:[{name:'smoke',argv:['node','smoke test.cjs'],exitCode:0,durationMs:26,status:'passed',
        stdout:'executor-only-log\n```\n<img src=x>',stderr:'tool warning',stderrTruncated:true}],
      manualAcceptance:{status:'pending',scope:'**配对真机**'}
    };
    const host={snapshotId:'snapshot-a',status:'not_run',commands:[]};
    for(const phone of [false,true]){
      const page=await context.newPage();
      try{
        const errors=[];page.on('pageerror',error=>errors.push(error.message));
        let fixture={...repairFixture(false),reason:'missing_information',codeSnapshotId:host.snapshotId,
          codeDiff:diff,verification:{...host,executorReport:report}};
        if(phone)phoneRun=fixture;
        await page.setViewport(phone?{width:320,height:720,isMobile:true,hasTouch:true}:{width:1120,height:800});
        await page.goto(origin+(phone?'/phone?k=fixture-token':'/desktop'));
        if(phone)await page.evaluate(()=>{document.documentElement.dataset.theme='light';});
        else await page.evaluate(run=>{__runs=[run];},fixture);
        await loadMarkdownPreview(page,origin,phone);
        await page.click('#workflow-launch');
        if(phone){
          await page.waitForSelector('[data-wf-tab="runs"]');await page.click('[data-wf-tab="runs"]');
        }
        const entry=phone?'.wf-phone-list .wf-nav-item':'.wf-nav section:last-child .wf-nav-item';
        await page.waitForSelector(entry);await page.click(entry);
        const reportView='.wf-verification-report';
        const sections=reportView+' .wf-verification-source';
        const summary=()=>page.$eval('.wf-run-page',n=>n.innerText);
        const openDetails=async()=>{
          await page.$$eval('.wf-run-page button',buttons=>buttons.find(n=>n.textContent==='查看代码差异与验证').click());
          await page.waitForSelector(reportView,{visible:true});
        };
        const closeDetails=async()=>{
          await page.keyboard.press('Escape');await page.waitForSelector(reportView,{hidden:true});
          assert.equal(await page.evaluate(()=>document.activeElement.textContent),'查看代码差异与验证');
        };
        const sourceStatuses=()=>page.$$eval(sections+' > header',headers=>headers.map(n=>[
          n.querySelector('h4').textContent,n.querySelector('.wf-verification-status').textContent
        ]));
        const previewText=()=>page.$eval(reportView,n=>n.innerText);
        const refresh=async (verification,codeDiff=diff)=>{
          fixture={...fixture,revision:fixture.revision+1,verification,codeDiff};
          if(phone)phoneRun=fixture;
          else await page.evaluate(run=>{__runs=[run];},fixture);
          await page.evaluate(()=>lingerWorkflows.refresh());
        };
        assert.match(await summary(),/宿主验证未运行/);
        assert.match(await summary(),/执行方记录 · 与当前快照匹配 · 1 条命令 · 已通过/);
        await openDetails();
        assert.deepEqual(await sourceStatuses(),[['宿主验证','未运行'],['执行方记录','已通过']]);
        assert.equal(await page.$eval(reportView+' .wf-verification-snapshot code',n=>n.textContent),host.snapshotId);
        assert.equal(await page.$(reportView+' pre'),null,'diff, logs and raw evidence are collapsed initially');
        await page.waitForSelector(reportView+' .linger-artifact-article strong',{visible:true});
        assert.equal(await page.$eval(reportView+' .linger-artifact-article strong',n=>n.textContent),'配对真机');
        assert.match(await previewText(),/手工验收 · 待验收/);
        await page.screenshot({path:path.join(out,'verification-report-'+(phone?'phone':'desktop')+'.png')});
        const patch=reportView+' > section:first-of-type';
        await page.click(patch+' summary');await page.waitForSelector(patch+' code.language-diff');
        assert.equal(await page.$eval(patch+' code',n=>n.textContent),diff);
        const executor=sections+':last-of-type';
        await page.click(executor+' details > summary');
        await page.waitForSelector(executor+' .wf-verification-command-body');
        assert.deepEqual(await page.$$eval(executor+' pre code',nodes=>nodes.map(n=>n.textContent)),
          ['node "smoke test.cjs"',report.commands[0].stdout,'tool warning']);
        assert.match(await previewText(),/退出码 0 · 耗时 26 ms/);
        assert.match(await previewText(),/标准错误（已截断）/);
        assert.equal(await page.$(reportView+' img'),null,'log and diff text are inert');
        assert.ok(await page.$eval('.wf-reader',n=>n.scrollWidth<=n.clientWidth+1));
        await page.click(reportView+' > details > summary');
        await page.waitForSelector(reportView+' code.language-json');
        assert.deepEqual(JSON.parse(await page.$eval(reportView+' code.language-json',n=>n.textContent)),fixture.verification);
        await closeDetails();

        const failedHost={...host,status:'failed',commands:[{argv:['test'],status:'failed',exitCode:null,interrupted:true,error:'workflow_timeout'}]};
        await refresh({...failedHost,executorReport:{...report,snapshotId:'older-snapshot'}});
        assert.match(await summary(),/宿主验证未通过/);
        assert.match(await summary(),/执行方记录 · 与当前快照不匹配 · 1 条命令/);
        await openDetails();
        assert.deepEqual(await sourceStatuses(),[['宿主验证','未通过'],['执行方记录','快照不匹配']]);
        assert.match(await previewText(),/记录快照 older-snapshot/);
        assert(!(await previewText()).includes('已通过'),'stale command results are folded under their own snapshot');
        await page.click(sections+':nth-of-type(2) details > summary');
        await page.waitForSelector(sections+':nth-of-type(2) .wf-verification-command-body',{visible:true});
        assert.match(await previewText(),/未取得退出码 · 已中断/);
        assert.match(await previewText(),/workflow_timeout/);
        await page.click(executor+' > details > summary');
        await page.waitForSelector(executor+' details details',{visible:true});
        assert.match(await previewText(),/smoke · 已通过/);
        await closeDetails();

        await refresh({...failedHost,snapshotId:'failed-next-snapshot'},'diff --git a/foreign b/foreign\n+not from accepted snapshot');
        await openDetails();
        assert.equal(await page.$eval(reportView+' .wf-verification-snapshot code',n=>n.textContent),host.snapshotId);
        assert.deepEqual(await sourceStatuses(),[['宿主验证','快照不匹配']]);
        assert.match(await previewText(),/差异未确认属于当前评审快照/);
        assert.equal(await page.$(patch+' summary'),null,'a known foreign diff is not expandable under this snapshot');
        assert.ok(!(await previewText()).includes('not from accepted snapshot'));
        await closeDetails();

        await refresh({...host,executorReportError:'executor_report_tree_mismatch'});
        await openDetails();
        assert.deepEqual(await sourceStatuses(),[['宿主验证','未运行'],['执行方记录','未关联']]);
        assert.match(await previewText(),/文件内容与评审快照不一致（executor_report_tree_mismatch）/);
        await closeDetails();
        await refresh({...host,executorReportError:'invalid_report <img src=x>'});
        assert.match(await summary(),/执行方记录未关联/);
        await openDetails();
        assert.match(await previewText(),/invalid_report <img src=x>/);
        assert.equal(await page.$('.wf-reader img'),null);
        await closeDetails();
        await refresh({status:'passed',log:'历史验证记录'},'');
        assert.match(await summary(),/宿主验证已通过/);
        assert(!(await summary()).includes('执行方记录'));
        await openDetails();
        assert.match(await previewText(),/无差异/);
        assert.deepEqual(await sourceStatuses(),[['宿主验证','已通过']]);
        await closeDetails();
        assert.ok(await page.$eval('.wf-body',n=>n.scrollWidth<=n.clientWidth+1));
        assert.deepEqual(errors,[]);
      }finally{await page.close();}
    }
  }finally{phoneRun=previous;await context.close();}
}

async function checkReworkExhausted(browser, origin) {
  const previous = phoneRun;
  const fixture = exhaustedFixture();
  const stepOverride = structuredClone(fixture);
  stepOverride.definition.limits.maxReworks = 5;
  stepOverride.definition.steps[stepOverride.currentStep].maxReworks = 2;
  const panel = '.wf-rework-exhausted';
  const row = '.wf-review-finding';
  const retry = '.wf-review-retry';
  const submit = '[data-wf-focus="submit-review-evidence"]';
  const issueTitles = accountReviewFindings.map(issue => issue.impact.split('。')[0]);
  const context = await browser.createBrowserContext();
  try {
    for (const [mode,width,height] of [['phone',320,720],['phone',390,844],['desktop',1280,900]]) {
      const phone = mode === 'phone', page = await context.newPage();
      const errors = [];
      page.on('pageerror', e => errors.push(e.message));
      try {
        await page.setViewport({width,height,isMobile:phone,hasTouch:phone});
        await page.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'reduce'}]);
        if (phone) phoneRun = structuredClone(fixture);
        await page.goto(origin+(phone ? '/phone?k=fixture-token' : '/desktop'));
        await loadMarkdownPreview(page,origin,phone);
        await page.evaluate(() => { document.documentElement.dataset.theme='dark'; });
        if (!phone) await page.evaluate(r => {
          __runs = [r];
          const saved = __TAURI_INTERNALS__.invoke;
          __TAURI_INTERNALS__.invoke = async (cmd,args) => {
            if (cmd !== 'workflow_control' || args.action !== 'takeover') return saved(cmd,args);
            __calls.push([cmd,args]);
            const run = __runs[0];
            if (args.revision !== run.revision) throw Error('workflow_revision_conflict');
            // An exhausted Review has no turn in flight. Engine stop() settles immediately and preserves its reason.
            return (__runs[0] = {...run,status:'stopped',revision:run.revision+1});
          };
        }, stepOverride);
        await page.click('#workflow-launch');
        if (phone) {
          await page.waitForSelector('[data-wf-tab="runs"]');
          await page.click('[data-wf-tab="runs"]');
        }
        const entry = phone ? '.wf-phone-list .wf-nav-item' : '.wf-nav section:last-child .wf-nav-item';
        await page.waitForSelector(entry); await page.click(entry);
        await page.waitForSelector(panel, {visible:true,timeout:5000});
        const replaceRun = async next => {
          // Carry forward the host revision after a simulated control action.
          if(phone)phoneRun={...next,revision:Math.max(phoneRun.revision,next.revision)};
          else await page.evaluate(r=>{__runs=[{...r,revision:Math.max(__runs[0].revision,r.revision)}];},next);
          await page.evaluate(()=>lingerWorkflows.refresh());
        };

        const summary = await page.$eval('.wf-review-summary', n=>n.innerText);
        assert.match(summary,/第 3 次评审要求修改/);
        assert.match(summary,/返工额度已用完（2\/2 轮）/);
        assert.match(summary,/4 项待处理/);
        assert(!summary.includes('已解决的历史问题'));
        assert.equal(await page.$eval('.wf-review-issue-link',n=>n.textContent),'查看待处理问题');
        assert.equal(await page.$eval('.wf-review-findings h3',n=>n.textContent),'第 3 次评审 · 待处理问题');
        assert.equal(await page.$eval('.wf-review-original > summary',n=>n.textContent),'第 3 次评审摘要');
        assert.equal(await page.$eval('.wf-review-original',n=>n.open),false);
        const titles = await page.$$eval(row+' > summary', ns=>ns.map(n=>n.innerText));
        assert.equal(titles.length,4);
        titles.forEach((title,index)=>{
          assert.match(title,/P2/);
          assert(title.includes(issueTitles[index]), 'current user impact is in the collapsed row: '+issueTitles[index]);
        });
        assert.equal(await page.$eval(retry,n=>n.open),false);
        assert.equal(await page.$eval(retry+' textarea',n=>{n.focus();return n===document.activeElement;}),false,
          'the collapsed form must not accept input');
        const geometry = await page.evaluate(() => {
          const body=document.querySelector('.wf-body'), issue=document.querySelector('.wf-review-finding > summary');
          return {overflow:body.scrollWidth-body.clientWidth, doc:document.documentElement.scrollWidth-innerWidth,
            issueTop:issue.getBoundingClientRect().top, lastIssueBottom:document.querySelector('.wf-review-finding:last-child').getBoundingClientRect().bottom,
            height:innerHeight, scroll:body.scrollTop};
        });
        assert(geometry.overflow<=1 && geometry.doc<=1,'horizontal overflow: '+JSON.stringify(geometry));
        assert(geometry.issueTop>=0 && geometry.issueTop<geometry.height-24,'first finding starts on first screen: '+JSON.stringify(geometry));
        assert(geometry.lastIssueBottom<=geometry.height,'all four recorded findings fit on the first screen: '+JSON.stringify(geometry));
        const screenshot = view => page.screenshot({path:path.join(out,'rework-exhausted-'+mode+'-'+width+'-'+view+'.png')});
        await screenshot('overview');
        await page.click('.wf-review-original > summary');
        await page.waitForSelector('.wf-review-original h2',{visible:true});
        assert.equal(await page.$eval('.wf-review-original h2',n=>n.textContent),'复审结果');
        await page.click('.wf-review-original > summary');

        await page.click('.wf-review-issue-link');
        await page.waitForFunction(() => {
          const el=document.querySelector('.wf-review-findings');
          const r=el.getBoundingClientRect();
          return el.contains(document.activeElement) && r.top>=-2 && r.top<innerHeight/2 && !document.querySelector('.wf-reader');
        },{timeout:3000});
        await page.focus(row+' > summary'); await page.keyboard.press('Enter');
        assert.equal(await page.$eval(row,n=>n.open),true);
        await page.waitForSelector(row+' li > strong',{visible:true});
        assert.equal(await page.$eval(row+' li > strong',n=>n.textContent),'观察结果');
        const detail = await page.$eval(row,n=>n.innerText);
        const first = accountReviewFindings[0];
        for (const token of [first.description,first.suggestion,first.file,String(first.line)]) assert(detail.includes(token),token);
        if (width===390) await screenshot('finding');
        await page.keyboard.press('Enter');
        const evidence = await page.$$eval('.wf-review-verification .wf-review-check',ns=>Object.fromEntries(ns.map(n=>[
          n.querySelector('strong').textContent, [n.querySelector('span').dataset.status,n.querySelector('span').textContent]
        ])));
        assert.deepEqual(evidence['宿主验证'],['not_run','未运行']);
        assert.equal(evidence['执行方记录'][0],'passed'); assert.match(evidence['执行方记录'][1],/8\s*\/\s*8\s*通过/);
        assert.equal(evidence['手工验收'][0],'not_run'); assert.match(evidence['手工验收'][1],/待验收/);
        assert.match(await page.$eval('.wf-review-takeover',n=>n.innerText),/停止自动运行并接管/);
        const detailButton='查看代码差异与验证';
        assert.equal(await page.$$eval('.wf-run-page button',(buttons,label)=>buttons.filter(n=>n.textContent===label).length,detailButton),1);
        await page.$$eval('.wf-review-verification button',(buttons,label)=>buttons.find(n=>n.textContent===label).click(),detailButton);
        await page.waitForSelector('.wf-verification-report',{visible:true});
        const verificationDetail=await page.$eval('.wf-verification-report',n=>n.innerText);
        assert.match(verificationDetail,/宿主验证\s+未运行/);
        assert(verificationDetail.includes('installed-engine-fixture'));
        await page.keyboard.press('Escape');

        if(width!==320){
          const current=phone?fixture:stepOverride, historical=structuredClone(current);
          historical.attempts.at(-1).dispatchId='review-without-artifact';
          const raw=historical.artifacts.at(-1).body;
          await replaceRun(historical);
          const open='.wf-review-issue-link';
          assert.equal(await page.$eval(open,n=>n.textContent),'查看历史评审原文');
          await page.click(open);
          await page.waitForSelector('.wf-reader .linger-artifact-article h2',{visible:true});
          assert.equal(await page.$eval('.wf-reader h2',n=>n.textContent),'复审结果');
          assert.equal(await page.$eval('.wf-reader .linger-artifact-metadata',n=>n.open),false);
          await page.evaluate(()=>Object.defineProperty(navigator,'clipboard',{configurable:true,value:undefined}));
          await page.$$eval('.wf-reader button',buttons=>buttons.find(n=>n.textContent==='复制原文').click());
          await page.waitForSelector('.wf-copy-text');
          assert.equal(await page.$eval('.wf-copy-text',n=>n.value),raw);
          await page.keyboard.press('Escape');
          assert.equal(await page.$('.wf-copy-text'),null);
          await screenshot('historical-markdown');
          await page.keyboard.press('Escape');
          await page.waitForSelector('.wf-reader',{hidden:true});
          await replaceRun(structuredClone(current));
        }

        if(width===320) {
          const before=phoneCalls.length;
          await page.tap('.wf-review-takeover');
          await page.waitForSelector('.wf-review-handoff',{visible:true});
          assert.deepEqual(phoneCalls.slice(before).map(c=>c.action),['takeover']);
          const handoff=await page.$eval('.wf-review-handoff',n=>n.textContent);
          assert(handoff.includes(fixture.runWorkspace) && handoff.includes(fixture.verification.executorReport.executorCommitId));
          assert(await page.$('.wf-review-handoff [data-wf-focus="confirm-writers-stopped"]'));
          await page.waitForFunction(()=>document.activeElement?.classList.contains('wf-review-handoff'));
          await screenshot('handoff');
        }

        if (width===390) {
          const marker = '补充证据：已核对冻结快照的登录状态回读测试。';
          await page.focus(retry+' > summary'); await page.keyboard.press('Enter');
          assert.equal(await page.$eval(retry,n=>n.open),true);
          const formCopy=await page.$eval(retry,n=>n.innerText);
          assert.match(formCopy,/同一[份个]?[^。\n]*快照|当前快照/);
          assert.match(formCopy,/返工额度已用完/);
          assert.match(formCopy,/只重新执行评审步骤/);
          assert.equal(await page.$eval(submit,n=>n.disabled),true);
          await page.type(retry+' textarea',' ');
          assert.equal(await page.$eval(submit,n=>n.disabled),true);
          await page.keyboard.press('Backspace');
          await page.type(retry+' textarea',marker);
          assert.equal(await page.$eval(submit,n=>n.disabled),false);
          await screenshot('retry');
          const count=phoneCalls.length, seen=[];
          let release;
          const delayed=new Promise(resolve=>release=resolve);
          await page.setRequestInterception(true);
          page.on('request',async req=>{
            if(req.method()==='POST' && new URL(req.url()).pathname==='/api/workflows') {
              const payload=JSON.parse(req.postData()||'{}');
              if(payload.action==='answer') { seen.push(payload); await delayed; }
            }
            if(!req.isInterceptResolutionHandled()) await req.continue().catch(()=>{});
          });
          try {
            await page.$eval(submit,n=>n.scrollIntoView({block:'center'}));
            const rect=await page.$eval(submit,n=>{const r=n.getBoundingClientRect();return {x:r.x+r.width/2,y:r.y+r.height/2}});
            await page.mouse.click(rect.x,rect.y);
            await page.waitForFunction(()=>lingerWorkflows.state.busy);
            await page.mouse.click(rect.x,rect.y);
          } finally { release(); }
          await page.waitForFunction(()=>!lingerWorkflows.state.busy && lingerWorkflows.state.run.status==='running');
          const posted=phoneCalls.slice(count).filter(c=>c.action==='answer');
          assert.equal(seen.length,1);
          assert.equal(posted.length,1);
          assert.equal(posted[0].text,marker);
          assert.equal(posted[0].revision,fixture.revision);
          assert.equal(phoneRun.currentStep,fixture.currentStep);
          assert.deepEqual(phoneRun.reworks,fixture.reworks);
          assert.equal(phoneRun.codeSnapshotId,fixture.codeSnapshotId);
        }

        if (!phone) {
          await page.click('.wf-review-takeover');
          await page.waitForSelector('.wf-review-handoff',{visible:true});
          const handoff=await page.$eval('.wf-review-handoff',n=>n.innerText);
          assert(handoff.includes(fixture.runWorkspace),handoff);
          assert(handoff.includes(fixture.definition.branch),handoff);
          const basis='.wf-review-handoff [data-wf-disclosure="handoff-review-basis"]';
          assert.equal(await page.$eval(basis,n=>n.open),false);
          await page.click(basis+' > summary');
          assert.match(await page.$eval(basis,n=>n.innerText),new RegExp(fixture.verification.executorReport.executorCommitId));
          const controls=await page.evaluate(()=>__calls.filter(([cmd])=>cmd==='workflow_control').map(([,args])=>args));
          assert.deepEqual(controls.map(c=>c.action),['takeover']);
          assert.equal(controls[0].revision,fixture.revision);
          const failed=structuredClone(fixture);
          const results=failed.verification.executorReport;
          results.status='failed';
          for(const check of results.commands.slice(0,2)) { check.status='failed'; check.exitCode=7; }
          await replaceRun(failed);
          assert.match(await page.$eval('.wf-review-check [data-status="failed"]',n=>n.innerText),/6\/8 通过.*2 条失败/);
          const expired={...structuredClone(fixture),createdAt:Date.now()-fixture.definition.limits.runTimeoutMs-1000};
          await replaceRun(expired);
          assert.equal(await page.$(retry),null,'expired runs cannot retry');
          assert(await page.$('.wf-review-takeover'));
          for (const variant of ['stale-dispatch','stale-snapshot','malformed','unstructured']) {
            const bad=structuredClone(fixture), artifact=bad.artifacts.at(-1);
            if (variant==='stale-dispatch') artifact.body=artifact.body.replace('"dispatchId":"review-dispatch-3"','"dispatchId":"review-dispatch-2"');
            if (variant==='stale-snapshot') artifact.codeSnapshotId='previous-snapshot';
            if (variant==='malformed') artifact.body='```linger-workflow-result\n{"invalid":\n```';
            if (variant==='unstructured') artifact.body='## 旧版评审\n\n旧版本只保存了评审正文。';
            await replaceRun(bad);
            assert.equal(await page.$('.wf-review-findings'),null,variant+' must not render stale findings');
            assert.doesNotMatch(await page.$eval('.wf-review-summary',n=>n.textContent),/项待处理|已解决的历史问题/);
            await page.click('.wf-review-issue-link');
            const article='.wf-reader .linger-artifact-article';
            if(variant==='malformed'){
              await page.waitForSelector(article+' code',{visible:true});
              assert.equal(await page.$eval(article+' code',n=>n.textContent),'{"invalid":\n');
            }else{
              await page.waitForSelector(article+' h2',{visible:true});
              assert.equal(await page.$eval(article+' h2',n=>n.textContent),variant==='unstructured'?'旧版评审':'复审结果');
            }
            await page.keyboard.press('Escape');
          }
          const ordinary={...structuredClone(fixture),reason:'missing_information'};
          await replaceRun(ordinary);
          assert.equal(await page.$(panel),null);
          assert.equal(await page.$eval('[data-wf-answer]',n=>n.checkVisibility()),true);
          assert(!(await page.$('.wf-review-handoff')));

          const oldDraft='**上一轮暂存的验证记录**\n\n- 设备登录验证';
          await page.type('[data-wf-answer]',oldDraft);
          await replaceRun({...structuredClone(fixture),revision:ordinary.revision+1});
          assert.equal(await page.$eval(retry,n=>n.open),false);
          await page.click('.wf-answer-drafts details > summary');
          await page.waitForSelector('.wf-answer-drafts .linger-artifact-article strong',{visible:true});
          assert.equal(await page.$eval('.wf-answer-drafts .linger-artifact-article li',n=>n.textContent),'设备登录验证');
          const recover='.wf-answer-drafts details[open] button:last-of-type';
          assert.equal(await page.$eval(recover,n=>n.textContent),'追加到当前输入');
          await page.click(recover);
          assert(await page.$eval(retry,n=>n.open && n.querySelector('textarea')===document.activeElement));
          assert.equal(await page.$eval(retry+' textarea',n=>n.value),oldDraft);
          assert.deepEqual(await page.evaluate(()=>__calls.filter(([cmd])=>cmd==='workflow_control').map(([,args])=>args.action)),['takeover']);
        }
        await replaceRun({...structuredClone(fixture),status:'stopped',writerCheck:'confirmed'});
        if(width!==320){
          await page.evaluate(()=>{
            window.__handoffLookups=[];
            window.__handoffOpened=[];
            window.__handoffLinkState='active';
            window.lingerOpenListSession=id=>__handoffOpened.push(id);
            const states=ids=>{
              __handoffLookups.push(ids);
              return Object.fromEntries(ids.map(id=>[id,{id:'resolved-'+id,status:__handoffLinkState}]));
            };
            if(window.__TAURI_INTERNALS__){
              const invoke=__TAURI_INTERNALS__.invoke;
              __TAURI_INTERNALS__.invoke=async(cmd,args)=>cmd==='session_link_states'?states(args.ids):invoke(cmd,args);
            }else{
              window.lingerMobileApi=async(route,data)=>route==='/api/sessions/links'
                ?states(data.ids):(await fetch(route+'?k=fixture-token')).json();
            }
            Object.defineProperty(navigator,'clipboard',{configurable:true,value:{writeText:async text=>window.__copiedRepairTask=text}});
          });
          const handoffCopy='[data-wf-focus="copy-repair-task"]';
          const handoffOpen='[data-wf-focus="open-handoff-session"]';
          assert.equal(await page.$eval(handoffCopy,n=>n.textContent),'复制完整修复任务');
          await page.click(handoffCopy);
          const task=await page.evaluate(()=>__copiedRepairTask);
          for(const value of [fixture.runWorkspace,fixture.definition.branch,fixture.codeSnapshotId,fixture.requirement])assert(task.includes(value));
          for(const finding of accountReviewFindings)assert.ok(task.includes(finding.description));
          assert.doesNotMatch(task,/已解决的历史问题/);
          assert.match(await page.$eval('.wf-review-handoff [role="status"]',n=>n.textContent),/修复任务已复制/);
          await page.click(handoffOpen);
          await page.waitForFunction(()=>__handoffOpened.length===1);
          assert.deepEqual(await page.evaluate(()=>__handoffLookups),[['execute-session-3']]);
          assert.deepEqual(await page.evaluate(()=>__handoffOpened),['resolved-execute-session-3']);
          await page.evaluate(()=>{
            window.__preparedRepairs=[];
            window.__repairOutcome='existing_draft';
            window.lingerOpenWorkflowRepairDraft=(id,draft)=>{__preparedRepairs.push([id,draft]);return __repairOutcome;};
          });
          await replaceRun({...structuredClone(fixture),status:'stopped',writerCheck:'checking'});
          assert.equal(await page.$eval(handoffOpen,n=>n.disabled),true);
          await replaceRun({...structuredClone(fixture),status:'stopped',writerCheck:'confirmed'});
          assert.equal(await page.$eval(handoffOpen,n=>n.textContent),'继续修复');
          await page.click(handoffOpen);
          await page.waitForSelector('.wf-reader[aria-label="原执行会话已有草稿"]',{visible:true});
          await page.keyboard.press('Escape');
          await page.waitForSelector('.wf-reader',{hidden:true});
          await page.evaluate(()=>window.__repairOutcome='opened');
          await page.click(handoffOpen);
          await page.waitForFunction(()=>__preparedRepairs.length===2);
          const prepared=await page.evaluate(()=>__preparedRepairs);
          const [sessionId,draft]=prepared[0];
          assert.equal(sessionId,'resolved-execute-session-3');
          assert.match(draft.text,/第 3 次评审/);
          assert.ok(draft.text.length<100&&!draft.text.includes('\n'));
          assert.equal(draft.review.title,'第 3 次评审 · '+accountReviewFindings.length+' 项问题');
          assert.deepEqual(draft.review.findings,accountReviewFindings.map((finding,index)=>index===0
            ? {...finding,description:finding.description+'\n\n- **观察结果**'} : finding));
          assert.equal(draft.text+'\n\n'+draft.review.body,task);
          assert.deepEqual(prepared[1],prepared[0]);
          assert.deepEqual(await page.evaluate(()=>__handoffOpened),['resolved-execute-session-3']);
          if(phone)await page.evaluate(()=>delete window.lingerMobileApi);
          await screenshot('handoff-ready');
        }
        const progress='.wf-run-steps',review='[data-wf-disclosure="run-step:review"]';
        if(!await page.$eval(progress,n=>n.open))await page.click(progress+' > summary');
        assert.deepEqual(await page.$$eval('.wf-run-step-heading strong',ns=>ns.map(n=>n.innerText)),['代码编写','Review']);
        assert.deepEqual(await page.$$eval('.wf-run-step-ordinal',ns=>ns.map(n=>n.innerText)),['执行 3 次 · 评审返工 2 次','第 3 次尝试']);
        await page.click(review+' > summary');
        await page.waitForSelector(review+' .linger-artifact-article h2',{visible:true});
        assert.equal(await page.$eval(review+' .wf-artifact-label',n=>n.innerText),'当前结果');
        assert.equal(await page.$eval(review+' .wf-artifact-history',n=>n.open),false);
        assert.equal(await page.$eval(review+' .wf-artifact-history .wf-history-count',n=>n.innerText),'2 条');
        assert.ok(await page.$eval('.wf-body',n=>n.scrollWidth<=n.clientWidth+1));
        await page.evaluate(()=>document.fonts.ready);
        const size=await page.$eval(review,n=>{
          const title=n.querySelector('summary').getBoundingClientRect(),output=n.querySelector('.wf-run-step-panel').getBoundingClientRect();
          return {beside:output.left>=title.right-1,below:output.top>=title.bottom-1};
        });
        assert.ok(phone?size.below:size.beside,'result reading layout follows the available width');
        await (await page.$(progress)).screenshot({path:path.join(out,'step-results-'+mode+'-'+width+'.png')});
        await page.click(review+' .wf-artifact-history > summary');
        assert.deepEqual(await page.$$eval(review+' .wf-history-entry > summary',ns=>ns.map(n=>n.innerText)),['第 2 次尝试','第 1 次尝试']);
        const finished={...structuredClone(fixture),id:'finished-review',status:'succeeded',currentStep:2,reason:null};
        await replaceRun(finished);
        await page.evaluate(id=>lingerWorkflows.openRun(id),finished.id);
        await page.waitForSelector(review+' .linger-artifact-article h2',{visible:true});
        assert.deepEqual(await page.$$eval('.wf-run-step-detail[open]',ns=>ns.map(n=>n.dataset.wfDisclosure)),['run-step:review']);
        assert.equal(await page.$eval(review+' .wf-artifact-history',n=>n.open),false);
        await page.click(review+' > summary');
        await page.evaluate(()=>lingerWorkflows.refresh());
        assert.equal(await page.$eval(review,n=>n.open),false,'refresh respects manual collapse of the final result');
        assert.deepEqual(errors,[]);
      } finally { await page.close(); }
    }
  } finally { phoneRun=previous; await context.close(); }
}


async function checkManualReview(browser,origin){
  const fixture={...exhaustedFixture(),status:'stopped',writerCheck:'confirmed'};
  fixture.sessions.execute='execute-session-3';
  const submit='[data-wf-focus="submit-manual-review"]';
  const repair='[data-wf-focus="repair-and-review"]';
  const context=await browser.createBrowserContext();
  try{
    for(const phone of [false,true]){
      const page=await context.newPage();
      const errors=[];
      page.on('pageerror',error=>errors.push(error.message));
      try{
        await page.setViewport(phone?{width:320,height:720,isMobile:true,hasTouch:true}:{width:1280,height:900});
        await page.goto(origin+(phone?'/phone?k=fixture-token':'/desktop'));
        await loadMarkdownPreview(page,origin,phone);
        await page.evaluate(({fixture,catalog})=>{
          window.__manualReviewRun={...fixture,writerCheck:'checking'};
          window.__manualReviewCalls=[];
          const submit=(args)=>{
            const run=__manualReviewRun;
            if(args.revision!==run.revision||run.writerCheck!=='confirmed')throw Error('unexpected review submission');
            __manualReviewCalls.push(args);
            if(args.action==='repair_and_review'){
              const {reviewId,sessionId,instruction}=JSON.parse(args.text);
              if(reviewId!==run.lastReview||sessionId!==run.sessions.execute)throw Error('wrong repair target');
              return (__manualReviewRun={...run,currentStep:0,status:'running',revision:run.revision+1,reason:null,writerCheck:null,
                manualReview:{submittedAt:Date.now(),snapshotPending:false,repair:{reviewStep:1,sourceRevision:args.revision,sourceReview:reviewId,instruction}}});
            }
            if(args.action!=='submit_manual_review')throw Error('unexpected action');
            const attempt={stepIndex:run.currentStep,ordinal:4,dispatchId:'manual-review-4',sessionId:'review-session-3',status:'queued',outbox:'pending'};
            const outputs={...run.outputs};delete outputs.review;
            return (__manualReviewRun={...run,revision:run.revision+1,writerCheck:null,status:'running',reason:'manual_review_preparing',outputs,
              manualReview:{submittedAt:Date.now(),snapshotPending:true},attempts:[...run.attempts,attempt]});
          };
          if(window.__TAURI_INTERNALS__){
            const invoke=__TAURI_INTERNALS__.invoke;
            __TAURI_INTERNALS__.invoke=async(cmd,args)=>{
              if(cmd==='workflow_catalog')return catalog;
              if(cmd==='workflow_runs')return [__manualReviewRun];
              if(cmd==='workflow_control')return submit(args);
              return invoke(cmd,args);
            };
          }else window.lingerMobileApi=async(route,data)=>{
            if(route!=='/api/workflows')return {};
            if(data)return submit(data);
            return {templates:[],runs:[__manualReviewRun],catalog};
          };
        },{fixture,catalog:{...hostCatalog,manualReviewSubmission:true,chatRepairReview:true}});
        await page.evaluate(id=>lingerWorkflows.openRun(id),fixture.id);
        await page.waitForSelector(submit,{visible:true});
        assert.equal(await page.$eval(submit,n=>n.disabled),true);
        assert.equal(await page.$eval(repair,n=>n.disabled),true);
        await page.evaluate(async()=>{
          __manualReviewRun={...__manualReviewRun,writerCheck:'confirmed',revision:__manualReviewRun.revision+1};
          await lingerWorkflows.refresh();
        });
        assert.equal(await page.$eval(submit,async n=>{
          await lingerWorkflows.refresh(true,{background:true});
          return n.isConnected;
        }),true,'background reads keep the handoff controls in place');
        await page.$eval(submit,n=>{n.click();n.click();});
        await page.waitForFunction(()=>document.querySelector('.wf-run-state')?.textContent==='准备复审证据');
        assert.deepEqual(await page.evaluate(()=>__manualReviewCalls),[{action:'submit_manual_review',runId:fixture.id,revision:fixture.revision+1,text:null}]);
        assert.equal(await page.$(submit),null);
        const reviewStep='[data-wf-disclosure="run-step:review"]';
        await page.$eval(reviewStep,n=>{n.open=true;});
        assert.equal(await page.$eval(reviewStep+' .wf-artifact-label',n=>n.textContent),'上次评审结果 · 第 3 次尝试');

        await page.evaluate(async finding=>{
          const run=__manualReviewRun,attempt={...run.attempts.at(-1),status:'succeeded',outbox:'accepted',artifactId:'manual-review-result'};
          const snapshot='new-review-snapshot';
          const result={version:1,dispatchId:attempt.dispatchId,status:'completed',summary:'原问题已验证修复一项。其余问题见明细。',
            review:{verdict:'changes_requested',findings:[finding]}};
          const artifact={id:attempt.artifactId,stepId:'review',dispatchId:attempt.dispatchId,codeSnapshotId:snapshot,
            body:'```linger-workflow-result\n'+JSON.stringify(result)+'\n```'};
          __manualReviewRun={...run,revision:run.revision+1,status:'stopped',reason:'manual_review_changes_requested',writerCheck:'confirmed',
            manualReview:{...run.manualReview,snapshotPending:false},codeSnapshotId:snapshot,lastReview:artifact.id,
            attempts:[...run.attempts.slice(0,-1),attempt],artifacts:[...run.artifacts,artifact],outputs:{...run.outputs,review:artifact.id}};
          await lingerWorkflows.refresh();
        },accountReviewFindings[1]);
        assert.equal(await page.$eval('.wf-run-state',n=>n.textContent),'复审要求修改');
        assert.equal(await page.$eval('.wf-review-findings h3',n=>n.textContent),'本次复审待处理问题 · 1 项');
        await page.$eval('.wf-review-verification summary',n=>{n.parentElement.open=true;});
        await page.waitForFunction(()=>document.querySelector('.wf-review-verification .wf-markdown')?.textContent.includes('原问题已验证修复一项'));
        assert.equal(await page.$eval(submit,n=>n.disabled),false);
        assert.equal(await page.$('[data-wf-focus="start-review-repair"]'),null);
        assert.equal(await page.$eval('.wf-body',n=>n.scrollWidth<=n.clientWidth+1),true);
        await page.screenshot({path:path.join(out,'manual-review-'+(phone?'phone':'desktop')+'.png')});
        const reviewed=await page.evaluate(()=>__manualReviewRun);
        await page.click(repair);
        await page.waitForFunction(()=>lingerWorkflows.state.run.currentStep===0&&!lingerWorkflows.state.busy);
        const request=await page.evaluate(()=>__manualReviewCalls.at(-1));
        assert.equal(request.action,'repair_and_review');
        assert.equal(JSON.parse(request.text).sessionId,'execute-session-3');
        assert.match(JSON.parse(request.text).instruction,/第 4 次评审/);
        await page.evaluate(async run=>{
          const previous=run.artifacts.at(-1);
          const result=JSON.parse(previous.body.split('\n')[1]);
          result.review={verdict:'passed',findings:[]};
          __manualReviewRun={...run,revision:run.revision+1,reason:'manual_review_passed',artifacts:[...run.artifacts.slice(0,-1),
            {...previous,body:'```linger-workflow-result\n'+JSON.stringify(result)+'\n```'}]};
          await lingerWorkflows.refresh();
        },reviewed);
        assert.equal(await page.$eval('.wf-run-state',n=>n.textContent),'复审通过');
        assert.equal(await page.$(submit),null);
        assert.equal(await page.$(repair),null);
        assert.deepEqual(errors,[]);
      }finally{await page.close();}
    }
  }finally{await context.close();}
}

async function checkReviewRepair(browser,origin){
  const previous=phoneRun, context=await browser.createBrowserContext();
  try{
    for(const phone of [false,true]){
      const page=await context.newPage();
      await page.setViewport(phone?{width:320,height:720,isMobile:true}:{width:1100,height:760});
      const fixture=repairFixture(!phone);
      if(phone)phoneRun=fixture;
      await page.goto(origin+(phone?'/phone?k=fixture-token':'/desktop'));
      await loadMarkdownPreview(page,origin,phone);
      if(phone)await page.evaluate(()=>document.documentElement.dataset.theme='light');
      if(!phone)await page.evaluate(r=>{
        __runs=[r];
        const invoke=__TAURI_INTERNALS__.invoke;
        __TAURI_INTERNALS__.invoke=async(cmd,args)=>{
          if(cmd!=='workflow_control'||args.action!=='assign_repair_target')return invoke(cmd,args);
          __calls.push([cmd,args]);
          if(window.__repairBranchChanged)throw Error('workflow_checkout_changed:feature/review');
          const current=__runs[0];current.currentStep=current.definition.steps.findIndex(step=>step.id===args.text);
          current.status='running';current.reason=null;current.revision++;
          return current;
        };
      },fixture);
      await page.click('#workflow-launch');
      if(phone){await page.waitForSelector('[data-wf-tab="runs"]');await page.click('[data-wf-tab="runs"]');}
      const entry=phone?'.wf-phone-list .wf-nav-item':'.wf-nav section:last-child .wf-nav-item';
      await page.waitForSelector(entry);await page.click(entry);
      const panel='section[aria-label="评审返工"]';
      await page.waitForSelector(panel);
      await page.waitForSelector(panel+' .linger-artifact-article strong',{visible:true});
      const copy=await page.$eval(panel,n=>n.textContent);
      assert.match(copy,/授权失效后仍然允许提交/);assert.match(copy,/P1 × 2 · P2 × 1/);
      assert.match(copy,/返工继续使用本次开发分支，在现有改动上修复并重新评审/);assert(!copy.includes('review_has_no_repair_target'));
      assert.equal(await page.$('[data-wf-answer]'),null);
      const submit='[data-wf-focus="start-review-repair"]';
      if(!phone){
        assert.equal(await page.$eval(submit,b=>b.disabled),true);
        await page.click('[data-wf-focus="choice:返工步骤"]');
        assert.deepEqual(await page.$$eval('.wf-menu [role="option"]',rows=>rows.map(n=>n.textContent)),['Grok 执行','修复实现']);
        await page.keyboard.press('ArrowDown');await page.keyboard.press('Enter');
        await page.waitForFunction(()=>!document.querySelector('[data-wf-focus="start-review-repair"]').disabled);
        // Background refresh preserves the explicitly chosen target.
        await page.evaluate(()=>lingerWorkflows.refresh());
        assert.match(await page.$eval('[data-wf-focus="choice:返工步骤"]',n=>n.textContent),/修复实现/);
      }
      await page.$$eval(panel+' button',bs=>bs.find(n=>n.textContent==='查看 3 项待处理问题').click());
      const findings='.wf-reader .wf-review-reader-findings';
      await page.waitForSelector(findings+' li code',{visible:true});
      assert.match(await page.$eval('.wf-reader',n=>n.textContent),/本次评审待处理问题/);
      assert.equal(await page.$eval(findings+' li code',n=>n.textContent),'validate');
      assert.equal(await page.$eval(findings+' li > strong',n=>n.textContent),'P1');
      assert.match(await page.$eval(findings+' dd',n=>n.textContent),/src\/app.rs · 第 1 行/);
      assert.equal(await page.$('.wf-reader > pre'),null);
      await page.screenshot({path:path.join(out,phone?'phone-review-markdown.png':'desktop-review-markdown.png')});
      await page.keyboard.press('Escape');await page.waitForFunction(()=>!document.querySelector('.wf-reader'));
      assert.ok(await page.$eval(submit,n=>{const r=n.getBoundingClientRect();return !n.disabled&&r.left>=0&&r.right<=innerWidth;}));
      assert.ok(await page.$eval('.wf-body',n=>n.scrollWidth<=n.clientWidth+1));
      await page.screenshot({path:path.join(out,phone?'phone-review-repair.png':'desktop-review-repair.png')});
      if(!phone){
        await page.evaluate(()=>window.__repairBranchChanged=true);
        await page.click(submit);
        await page.waitForFunction(()=>!lingerWorkflows.state.busy&&lingerWorkflows.state.error.includes('切回本次开发分支 feature/review'));
        const paused=await page.evaluate(()=>lingerWorkflows.state.run);
        assert.equal(paused.status,'needs_input');
        assert.equal(paused.definition.branch,'feature/review');
        assert.equal(paused.revision,1);
        await page.evaluate(()=>{window.__repairBranchChanged=false;__calls.length=0;});
      }
      const before=phoneCalls.length;
      await page.click(submit);await page.waitForFunction(()=>lingerWorkflows.state.run?.status==='running'&&!lingerWorkflows.state.busy);
      assert.equal(await page.evaluate(()=>lingerWorkflows.state.run.definition.branch),'feature/review');
      const calls=phone?phoneCalls.slice(before):await page.evaluate(()=>__calls.filter(([cmd])=>cmd==='workflow_control').map(([,args])=>args));
      assert.deepEqual(calls.filter(args=>args.action==='assign_repair_target'),[{runId:fixture.id,revision:1,action:'assign_repair_target',text:phone?'execute':'patch'}]);
      assert.equal(calls.some(args=>['answer','resume','retry'].includes(args.action)),false);
      if(phone){
        // Replacements simulate later server snapshots, not stale responses.
        const nextReview=()=>({...repairFixture(false),revision:phoneRun.revision+1});
        phoneRun=nextReview();phoneRun.definition.limits.maxReworks=0;
        await page.evaluate(()=>lingerWorkflows.refresh());
        assert.match(await page.$eval(panel,n=>n.textContent),/修复轮数已用完/);
        assert.equal(await page.$(submit),null);
        phoneRun=nextReview();phoneRun.definition.steps.at(-1).maxReworks=0;
        await page.evaluate(()=>lingerWorkflows.refresh());
        assert.match(await page.$eval(panel,n=>n.textContent),/修复轮数已用完/);
        assert.equal(await page.$(submit),null,'explicit Review limit overrides a positive legacy template limit');
        phoneRun=nextReview();phoneRun.outputs={review:'review-result'};
        await page.evaluate(()=>lingerWorkflows.refresh());
        assert.match(await page.$eval(panel,n=>n.textContent),/没有可接收返工/);
        assert.equal(await page.$('[data-wf-answer]'),null);
      }
      await page.close();
    }
  }finally{phoneRun=previous;await context.close();}
}

async function checkReviewRoundSettings(browser,origin){
  const previousTemplates=phoneTemplates,context=await browser.createBrowserContext();
  const fixture=structuredClone(template);
  fixture.limits.maxReworks=4;
  fixture.steps.push({...structuredClone(fixture.steps.at(-1)),id:'acceptance',name:'上线验收',repairTarget:null,maxReworks:0});
  const label='评审与修复最多几轮';
  const selectors=['review','acceptance'].map(id=>`[data-step-id="${id}"]`);
  try{
    for(const phone of [false,true]){
      const page=await context.newPage();
      await page.setViewport(phone?{width:320,height:720,isMobile:true}:{width:1100,height:760});
      if(phone)phoneTemplates=[structuredClone(fixture)];
      await page.goto(origin+(phone?'/phone?k=fixture-token':'/desktop'));
      if(!phone)await page.evaluate(d=>__templates=[d],fixture);
      await page.click('#workflow-launch');
      if(phone){
        await page.waitForSelector('.wf-phone-list .wf-nav-item');
        await page.click('.wf-phone-list .wf-nav-item');
      }
      const fields=selectors.map(selector=>selector+' .wf-handoff .wf-field');
      const values=()=>page.evaluate((fields,label)=>fields.map(selector=>{
        const field=[...document.querySelectorAll(selector)].find(n=>n.querySelector('.wf-label')?.textContent===label);
        return field?.querySelector('input')?.value;
      }),fields,label);
      await page.waitForSelector(selectors[1]);
      assert.deepEqual(await values(),['4','0'],'legacy limit and explicit zero must render independently');
      assert.equal(await page.$$eval('.wf-settings input[type="number"]',nodes=>nodes.every(n=>n.closest('.wf-time-limits'))),true,
        'template settings only contains timing limits');
      for(const selector of selectors){
        assert.ok(await page.$(selector+' [data-wf-focus="choice:需修改时返回"]'));
        if(phone)await page.$eval(selector,node=>node.closest('.wf-step-fold').open=true);
      }
      await page.$$eval(fields[0],(nodes,label)=>{
        const input=nodes.find(n=>n.querySelector('.wf-label')?.textContent===label).querySelector('input');
        input.value='1';
        input.dispatchEvent(new Event('input',{bubbles:true}));
      },label);
      assert.deepEqual(await values(),['1','0'],'editing one Review keeps the other Review unchanged');
      assert.ok(await page.$eval('.wf-body',node=>node.scrollWidth<=node.clientWidth+1),'review settings fit the viewport');
      await page.$$eval('button',nodes=>nodes.find(n=>n.textContent==='保存模板').click());
      await page.waitForFunction(()=>lingerWorkflows.state.definition?.revision===2&&!lingerWorkflows.state.busy);
      const saved=phone?phoneCalls.filter(c=>c.action==='save').at(-1).definition:
        await page.evaluate(()=>__calls.filter(([cmd])=>cmd==='workflow_save').at(-1)[1].definition);
      assert.deepEqual(saved.steps.filter(s=>s.role==='review').map(s=>[s.maxReworks,s.repairTarget]),[[1,'execute'],[0,null]]);
      assert.deepEqual(await values(),['1','0'],'the saved definition preserves both review limits');
      await page.$eval(selectors[0]+' .wf-handoff',node=>node.scrollIntoView({block:'center',behavior:'instant'}));
      await page.screenshot({path:path.join(out,phone?'phone-review-rounds.png':'desktop-review-rounds.png')});
      await page.close();
    }
  }finally{phoneTemplates=previousTemplates;await context.close();}
}

async function checkTimingSettings(browser,origin){
  const timing=await browser.newPage();
  try{
    await timing.goto(origin+'/desktop');await timing.click('#workflow-launch');
    await timing.waitForSelector('.wf-time-limits');
    const limitValues=()=>timing.evaluate(()=>[...document.querySelectorAll('.wf-time-limits input')].map(n=>n.value));
    assert.deepEqual(await limitValues(),['',''],'old built-in 30/120 pair upgrades to unlimited');
    assert.match(await timing.$eval('.wf-time-limits summary',n=>n.textContent),/不限时/);
    const set=async(values)=>timing.$$eval('.wf-time-limits input',(nodes,values)=>nodes.forEach((n,i)=>{n.value=values[i];n.dispatchEvent(new Event('input',{bubbles:true}));}),values);
    const saveLimits=()=>timing.$$eval('button',nodes=>nodes.find(n=>n.textContent==='保存模板').click());
    await set(['30','120']);await saveLimits();await timing.waitForFunction(()=>lingerWorkflows.state.definition.revision===2);
    assert.equal(await timing.evaluate(()=>lingerWorkflows.state.definition.limits.customTimeouts),true,'an explicitly chosen 30/120 stays set');
    assert.deepEqual(await limitValues(),['30','120']);
    await set(['','2880']);await saveLimits();await timing.waitForFunction(()=>lingerWorkflows.state.definition.revision===3);
    assert.equal(await timing.evaluate(()=>lingerWorkflows.state.definition.limits.runTimeoutMs),172800000);
    await set(['','']);await saveLimits();await timing.waitForFunction(()=>lingerWorkflows.state.definition.revision===4);
    const cleared=await timing.evaluate(()=>lingerWorkflows.state.definition.limits);
    assert.deepEqual([cleared.stepTimeoutMs,cleared.runTimeoutMs,cleared.customTimeouts],[undefined,undefined,undefined],
      'clearing both limits persists an unlimited run');
    assert.equal(await timing.evaluate(()=>lingerWorkflows.state.definition.steps.find(s=>s.role==='review').maxReworks),2,
      'changing timing preserves the Review round limit');
    await timing.evaluate(()=>{const invoke=__TAURI_INTERNALS__.invoke;__TAURI_INTERNALS__.invoke=async(name,args)=>{const value=await invoke(name,args);if(name==='workflow_catalog')delete value.optionalTimeouts;return value;};});
    await saveLimits();await timing.waitForFunction(()=>lingerWorkflows.state.error.includes('固定时限'));
    assert.equal(await timing.evaluate(()=>__calls.filter(c=>c[0]==='workflow_save').length),3);
  }finally{await timing.close();}
}

async function checkButtonFeedback(browser,origin){
  const desktop=await browser.newPage();
  let phone;
  const clickText=(page,scope,label)=>page.$$eval(scope+' button',(buttons,label)=>buttons.find(n=>n.textContent===label).click(),label);
  const toolbarIdle=page=>page.$eval('[data-wf-refresh]',n=>n.dataset.state==='idle'&&!n.querySelector('.wf-refresh-spinner'));
  try{
    await desktop.setViewport({width:1280,height:900});
    await desktop.goto(origin+'/desktop');
    await desktop.addStyleTag({url:origin+'/assets/linger-interactions.css'});
    await desktop.addScriptTag({url:origin+'/assets/linger-interactions.js'});
    await desktop.click('#workflow-launch');
    await desktop.waitForSelector('.wf-start');
    await desktop.evaluate(()=>{
      const invoke=__TAURI_INTERNALS__.invoke;
      window.__workflowWrites=[];
      __TAURI_INTERNALS__.invoke=(name,args)=>{
        if(name!=='workflow_save'&&name!=='workflow_start')return invoke(name,args);
        return new Promise((resolve,reject)=>{
          __workflowWrites.push({name,commit:()=>resolve(invoke(name,args)),reject});
        });
      };
    });
    await desktop.$$eval('.wf-heading button',buttons=>buttons.find(n=>n.textContent==='保存模板').focus());
    await desktop.keyboard.press('Enter');
    await desktop.waitForSelector('.wf-heading button.linger-action-busy[aria-busy="true"]:disabled');
    await desktop.keyboard.press('Tab');
    assert.ok(await desktop.evaluate(()=>document.querySelector('.wf-panel').contains(document.activeElement)),
      'Tab stays inside the busy workflow rather than reaching the underlying app');
    assert.ok(await toolbarIdle(desktop));
    assert.equal(await desktop.$eval('.wf-heading button.linger-action-busy',n=>getComputedStyle(n,'::before').animationName),'linger-action-spin');
    await desktop.evaluate(()=>__workflowWrites.at(-1).reject(Error('fixture_save_failed')));
    await desktop.waitForSelector('.wf-notice[role="alert"]:not([hidden])');
    assert.equal(await desktop.$eval('.wf-notice',n=>n.textContent),'fixture_save_failed');
    assert.equal(await desktop.evaluate(()=>document.activeElement.textContent),'保存模板');
    await clickText(desktop,'.wf-heading','保存模板');
    await desktop.waitForFunction(()=>__workflowWrites.length===2);
    await desktop.evaluate(()=>__workflowWrites.at(-1).commit());
    await desktop.waitForSelector('.wf-heading button[data-linger-feedback="success"]');
    assert.equal(await desktop.$('.wf-toolbar .linger-feedback-signal'),null);

    await desktop.$eval('.wf-brief textarea',n=>{
      n.value='验证启动反馈';
      n.dispatchEvent(new Event('input',{bubbles:true}));
    });
    await desktop.click('.wf-start');
    await desktop.waitForSelector('.wf-start.linger-action-busy');
    assert.ok(await toolbarIdle(desktop));
    await desktop.waitForFunction(()=>__workflowWrites.length===3);
    await desktop.evaluate(()=>__workflowWrites.at(-1).commit());
    await desktop.waitForSelector('.wf-run-page');
    assert.equal(await desktop.$('.wf-run-page button.linger-action-busy'),null,'start hands off to run progress');

    phone=await browser.newPage();
    await phone.setViewport({width:320,height:720,isMobile:true,hasTouch:true});
    await phone.goto(origin+'/phone#s=fixture-account');
    await phone.addStyleTag({url:origin+'/assets/linger-interactions.css'});
    await phone.addScriptTag({url:origin+'/assets/linger-interactions.js'});
    await phone.evaluate(catalog=>{
      window.__workflowRequests=[];
      window.lingerMobileApi=(_url,body,options)=>{
        if(!body)return Promise.resolve({catalog,templates:catalog.templates,runs:[]});
        return new Promise((resolve,reject)=>__workflowRequests.push({body,options,resolve,reject}));
      };
    },{templates:[template],...hostCatalog});
    await phone.click('#workflow-launch');
    await phone.waitForSelector('.wf-phone-list .wf-nav-item');
    await phone.click('.wf-phone-list .wf-nav-item');
    await phone.click('[data-wf-disclosure="step-plan"] > summary');
    const model='[data-step-id="plan"] button[data-wf-focus="model"]';
    await phone.focus(model);
    await phone.keyboard.press('Enter');
    await phone.waitForSelector('.wf-model-picker .wf-loading-indicator',{visible:true});
    assert.equal(await phone.$eval(model,n=>n.getAttribute('aria-busy')),'true');
    assert.equal(await phone.evaluate(()=>__workflowRequests[0].options.showNetworkProgress),false);
    await clickText(phone,'.wf-model-picker','取消');
    assert.equal(await phone.$eval(model,n=>n.getAttribute('aria-busy')),'false');
    await phone.evaluate(()=>__workflowRequests[0].resolve({models:[]}));
    assert.equal(await phone.$('.wf-model-picker'),null);

    await phone.click('[aria-label="模板操作"]');
    const remove='.wf-action-sheet button.wf-danger';
    await phone.waitForFunction(()=>{
      const sheet=document.querySelector('.wf-action-sheet');
      return sheet&&!sheet.getAnimations().some(animation=>animation.playState==='running');
    });
    phone.once('dialog',dialog=>dialog.accept());
    await phone.click(remove);
    await phone.waitForSelector(remove+'.linger-action-busy');
    await phone.keyboard.down('Shift');
    await phone.keyboard.press('Tab');
    await phone.keyboard.up('Shift');
    assert.ok(await phone.evaluate(()=>document.querySelector('.wf-action-sheet').contains(document.activeElement)),
      'Shift+Tab stays inside the busy action sheet at 320 px');
    const initial=await phone.evaluate(()=>__workflowRequests.length);
    await phone.keyboard.press('Escape');
    assert.ok(await phone.$(remove+'.linger-action-busy'),'the sheet stays open during deletion');
    assert.ok(await toolbarIdle(phone));
    await phone.screenshot({path:path.join(out,'workflow-delete-pending-phone.png')});
    await phone.evaluate(()=>__workflowRequests.at(-1).reject(Error('fixture_delete_failed')));
    await phone.waitForSelector('.wf-action-sheet [role="alert"]',{visible:true});
    assert.equal(await phone.$eval('.wf-action-sheet [role="alert"]',n=>n.textContent),'fixture_delete_failed');
    assert.equal(await phone.$eval(remove,n=>n.disabled),false);
    await phone.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'reduce'}]);
    phone.once('dialog',dialog=>dialog.accept());
    await phone.click(remove);
    await phone.waitForFunction(expected=>__workflowRequests.length===expected,{},initial+1);
    assert.equal(await phone.$eval(remove,n=>getComputedStyle(n,'::before').animationName),'none');
    assert.equal(await phone.evaluate(()=>__workflowRequests.at(-1).body.action),'delete');
    await phone.evaluate(()=>{
      lingerWorkflows.state.catalog.templates=[];
      __workflowRequests.at(-1).resolve(null);
    });
    await phone.waitForSelector('.wf-action-sheet',{hidden:true});
    assert.equal(await phone.$('.wf-phone-list .wf-nav-item'),null);
  }finally{await phone?.close();await desktop.close();}
}

async function checkChoiceKeyboardLayout(browser,origin){
  const desktop=await browser.newPage();let phone;
  desktop.setDefaultTimeout(10000);
  const sessionButton='[data-step-id="plan"] [data-wf-focus="choice:会话"]';
  try{
    await desktop.setViewport({width:760,height:640});
    await desktop.goto(origin+'/desktop');await desktop.$eval('#workflow-launch',button=>button.click());await desktop.waitForSelector(sessionButton);
    await desktop.evaluate(()=>{
      const original=__TAURI_INTERNALS__.invoke;
      __TAURI_INTERNALS__.invoke=(command,args)=>command==='workflow_sessions'
        ?new Promise(resolve=>window.__completeWorkflowChoices=resolve):original(command,args);
    });
    await desktop.focus(sessionButton);await desktop.keyboard.press('Enter');
    await desktop.waitForSelector('.wf-menu [role="status"]');
    await desktop.keyboard.press('Tab');
    assert.equal(await desktop.$('.wf-menu'),null,'Tab dismisses a loading list and moves on');
    assert.notEqual(await desktop.evaluate(()=>document.activeElement.dataset.wfFocus),'choice:会话');
    await desktop.evaluate(()=>__completeWorkflowChoices([]));
    await desktop.focus(sessionButton);await desktop.keyboard.press('Enter');
    await desktop.waitForSelector('.wf-menu [role="status"]');
    await desktop.evaluate(()=>__completeWorkflowChoices([
      {id:'chatgpt-long',title:'会话'+('a'.repeat(320)),platform:'chatgpt',workspace:'C:/project',messages:[]}
    ]));
    await desktop.waitForFunction(()=>document.querySelectorAll('.wf-menu [role="option"]').length===2);
    assert.ok(await desktop.$eval('.wf-menu',n=>n.scrollWidth<=n.clientWidth+1),'long options wrap on a narrow desktop');
    await desktop.screenshot({path:path.join(out,'workflow-keyboard-desktop-760.png')});
    await desktop.keyboard.press('ArrowDown');
    assert.match(await desktop.evaluate(()=>document.activeElement.textContent),/^会话a+/);
    await desktop.keyboard.press('Tab');
    assert.equal(await desktop.$('.wf-menu'),null,'Tab exits a populated list from its last option');
    assert.notEqual(await desktop.evaluate(()=>document.activeElement.dataset.wfFocus),'choice:会话');
    assert.ok(await desktop.evaluate(()=>document.querySelector('.wf-panel').contains(document.activeElement)),'Tab stays in the main workflow dialog');

    phone=await browser.newPage();phone.setDefaultTimeout(10000);
    await phone.setViewport({width:320,height:568,isMobile:true,hasTouch:true});
    await phone.goto(origin+'/phone?k=fixture-token');await phone.click('#workflow-launch');
    await phone.waitForSelector('.wf-phone-list .wf-nav-item');await phone.click('.wf-phone-list .wf-nav-item');
    await phone.$eval(sessionButton,button=>{
      const fold=button.closest('.wf-step-fold');
      if(fold&&!fold.open)fold.querySelector('summary').click();
    });
    await phone.focus(sessionButton);await phone.keyboard.press('Enter');
    await phone.waitForSelector('.wf-menu [role="option"]');
    await phone.screenshot({path:path.join(out,'workflow-keyboard-phone-320.png')});
    await phone.keyboard.down('Shift');await phone.keyboard.press('Tab');await phone.keyboard.up('Shift');
    assert.equal(await phone.$('.wf-menu'),null,'Shift+Tab exits the phone list backwards');
    assert.equal(await phone.$eval(sessionButton,n=>n.getAttribute('aria-expanded')),'false');
    assert.ok(await phone.evaluate(()=>document.querySelector('.wf-panel').contains(document.activeElement)));
  }finally{await desktop.close();await phone?.close();}
}

async function checkScopedSessionPickerReceipt(browser,origin){
  const page=await browser.newPage();let phone;
  page.setDefaultTimeout(10000);
  try{
    await page.setViewport({width:1120,height:800});
    await page.goto(origin+'/desktop');
    await page.$eval('#workflow-launch',button=>button.click());
    const trigger=step=>'[data-step-id="'+step+'"] [data-wf-focus="choice:会话"]';
    await page.waitForSelector(trigger('execute'));
    await page.evaluate(()=>{
      const invoke=__TAURI_INTERNALS__.invoke;
      window.__sessionChoiceReads={};
      __TAURI_INTERNALS__.invoke=(command,args)=>command==='workflow_sessions'
        ?new Promise(resolve=>__sessionChoiceReads[args.engine]=resolve):invoke(command,args);
    });
    await page.$eval(trigger('execute'),button=>button.click());
    await page.waitForFunction(()=>typeof __sessionChoiceReads.grok==='function');
    await page.$eval(trigger('plan'),button=>button.click());
    await page.waitForFunction(()=>typeof __sessionChoiceReads.chatgpt==='function');
    await page.evaluate(()=>__sessionChoiceReads.chatgpt([
      {id:'chatgpt-newly-bound',title:'新绑定的静默会话',engine:'chatgpt',chatgptTransport:'silent'},
    ]));
    await page.waitForFunction(()=>[...document.querySelectorAll('.wf-menu [role="option"]')].some(n=>n.textContent.includes('新绑定的静默会话')));
    // The earlier full snapshot was captured before the silent session existed,
    // but takes longer to arrive.
    await page.evaluate(async()=>{
      __sessionChoiceReads.grok([{id:'grok-existing',title:'已有执行会话',engine:'grok'}]);
      await new Promise(requestAnimationFrame);
    });
    await page.$$eval('.wf-menu [role="option"]',options=>options.find(n=>n.textContent.includes('新绑定的静默会话')).click());
    const target=await page.evaluate(()=>lingerWorkflows.state.definition.steps[0].target);
    assert.equal(target.sessionId,'chatgpt-newly-bound');
    assert.equal(target.transport,'silent','selecting a shown session uses that option’s authoritative transport despite a late older snapshot');
    phone=await browser.newPage();phone.setDefaultTimeout(10000);
    await phone.setViewport({width:390,height:720,isMobile:true,hasTouch:true});
    await phone.goto(origin+'/phone?k=fixture-token');await phone.$eval('#workflow-launch',button=>button.click());
    await phone.waitForSelector('.wf-phone-list .wf-nav-item');await phone.$eval('.wf-phone-list .wf-nav-item',button=>button.click());
    await phone.waitForSelector(trigger('execute'));
    await phone.evaluate(()=>{
      const fetcher=window.fetch;
      window.__sessionChoiceReads={};
      window.fetch=(url,options)=>{
        const packet=options?.body&&JSON.parse(options.body);
        if(packet?.action!=='sessions')return fetcher(url,options);
        return new Promise(resolve=>__sessionChoiceReads[packet.engine]=rows=>resolve(new Response(JSON.stringify(rows))));
      };
    });
    for(const [step,engine] of [['execute','grok'],['plan','chatgpt']]){
      await phone.$eval(trigger(step),button=>{
        const fold=button.closest('.wf-step-fold');
        if(fold&&!fold.open)fold.querySelector('summary').click();
      });
      await phone.$eval(trigger(step),button=>button.click());
      await phone.waitForFunction(key=>typeof __sessionChoiceReads[key]==='function',{},engine);
    }
    await phone.evaluate(()=>__sessionChoiceReads.chatgpt([{id:'chatgpt-phone-silent',title:'手机静默会话',engine:'chatgpt',chatgptTransport:'silent'}]));
    await phone.waitForFunction(()=>document.querySelector('.wf-menu')?.textContent.includes('手机静默会话'));
    await phone.evaluate(async()=>{
      __sessionChoiceReads.grok([]);
      await new Promise(requestAnimationFrame);
    });
    await phone.$$eval('.wf-menu [role="option"]',options=>options.find(n=>n.textContent.includes('手机静默会话')).click());
    const phoneTarget=await phone.evaluate(()=>lingerWorkflows.state.definition.steps[0].target);
    assert.equal(phoneTarget.sessionId,'chatgpt-phone-silent');
    assert.equal(phoneTarget.transport,'silent');
  }finally{await phone?.close();await page.close();}
}

async function checkStartReceiptRetry(browser,origin){
  for(const desktop of [true,false]){
    const page=await browser.newPage();
    try{
      await page.setViewport(desktop?{width:1120,height:800}:{width:390,height:740,isMobile:true,hasTouch:true});
      await page.goto(origin+(desktop?'/desktop':'/phone?k=fixture-token'));
      await page.evaluate(async config=>{
        const receipts=new Map();
        window.__startIds=[];window.__createdRuns=0;window.__startReceiptsSupported=true;
        const invoke=desktop=>async (name,args={})=>{
          if(name==='workflow_catalog')return {...config.catalog,startReceipts:__startReceiptsSupported};
          if(name==='workflow_list')return [config.definition];
          if(name==='workflow_runs')return [...receipts.values()];
          if(name==='workflow_start'){
            __startIds.push(args.requestId);
            if(__startIds.length===2){const error=Error('fixture retry was throttled');error.status=429;throw error;}
            if(!receipts.has(args.requestId)){
              __createdRuns++;
              receipts.set(args.requestId,{...config.run,id:'fixture-recovered-run-'+__createdRuns,definition:args.definition,
                requirement:args.requirement});
            }
            if(__startIds.length===1)throw new TypeError('fixture lost the start response');
            return structuredClone(receipts.get(args.requestId));
          }
          if(name==='workflow_get_run')return [...receipts.values()].find(r=>r.id===args.runId);
          return [];
        };
        const fixture=invoke(config.desktop);
        if(config.desktop)__TAURI_INTERNALS__.invoke=fixture;
        else {
          const clock=window.setTimeout;
          window.setTimeout=(fn,delay,...args)=>clock(fn,delay===45000?30:delay,...args);
          window.lingerMobileApi=async (_url,args,options)=>{
          if(args?.action==='start'&&__startIds.length===2){
            __startIds.push(args.requestId);
            return new Promise((_,reject)=>options.signal.addEventListener('abort',()=>reject(new DOMException('Aborted','AbortError')),{once:true}));
          }
          if(args?.action==='start')return fixture('workflow_start',args);
          if(args?.action==='get')return {run:await fixture('workflow_get_run',args)};
          if(args)return [];
          return {catalog:await fixture('workflow_catalog'),templates:await fixture('workflow_list'),
            runs:await fixture('workflow_runs')};
          };
        }
        await lingerWorkflows.open({skipTemplatePicker:true});
      },{desktop,catalog:hostCatalog,definition:template,run:run(template)});
      await page.$eval('.wf-nav-item',button=>button.click());
      await page.waitForSelector('.wf-start');
      await page.evaluate(()=>{
        const field=document.querySelector('[aria-label="这次要完成的任务"]')||
          [...document.querySelectorAll('label')].find(label=>label.textContent.includes('这次要完成的任务'))?.querySelector('textarea');
        if(field){field.value='核对同一次启动';field.dispatchEvent(new Event('input',{bubbles:true}));}
        else lingerWorkflows.state.requirement='核对同一次启动';
      });
      await page.$eval('.wf-start',button=>button.click());
      await page.waitForFunction(()=>__startIds.length===1&&!lingerWorkflows.state.busy);
      await page.evaluate(()=>__startReceiptsSupported=false);
      await page.$eval('.wf-start',button=>button.click());
      await page.waitForFunction(()=>!lingerWorkflows.state.busy&&document.querySelector('.wf-notice').textContent.includes('不支持安全重试'));
      assert.equal(await page.evaluate(()=>__startIds.length),1,'legacy host must not start a second run');
      await page.evaluate(()=>__startReceiptsSupported=true);
      await page.$eval('.wf-start',button=>button.click());
      await page.waitForFunction(()=>__startIds.length===2&&!lingerWorkflows.state.busy
        &&document.querySelector('.wf-notice').textContent.includes('throttled'));
      if(!desktop){
        await page.$eval('.wf-start',button=>button.click());
        await page.waitForFunction(()=>__startIds.length===3&&!lingerWorkflows.state.busy
          &&document.querySelector('.wf-notice').textContent.includes('启动回执超时'));
      }
      await page.$eval('.wf-start',button=>button.click());
      await page.waitForFunction(()=>lingerWorkflows.state.run?.id==='fixture-recovered-run-1'&&!lingerWorkflows.state.busy);
      const state=await page.evaluate(()=>({requests:__startIds,count:__createdRuns}));
      assert.equal(state.count,1);
      assert.match(state.requests[0],/^workflow-[a-f0-9-]+$/);
      assert.deepEqual(state.requests,Array(desktop?3:4).fill(state.requests[0]));
    }finally{await page.close();}
  }
}

async function checkStartReceiptAcrossReload(browser,origin){
  for(const desktop of [true,false]){
    const page=await browser.newPage();
    const attempts=[],receipts=new Map();
    const draft='关闭页面前的私有任务内容';
    try{
      await page.exposeFunction('fixtureWorkflowStart', input=>{
        attempts.push(input.requestId);
        if(!receipts.has(input.requestId)){
          receipts.set(input.requestId,{...run(template),id:'fixture-reload-'+receipts.size,definition:input.definition,requirement:input.requirement});
        }
        if(attempts.length===1)throw Error('fixture dropped the first receipt');
        return receipts.get(input.requestId);
      });
      const setup=async()=>{
        await page.evaluate(async config=>{
          const route=async (cmd,args)=>{
            if(cmd==='workflow_start')return fixtureWorkflowStart(args);
            if(cmd==='workflow_catalog')return config.catalog;
            if(cmd==='workflow_list')return [config.definition];
            if(cmd==='workflow_runs')return [];
            return [];
          };
          if(config.desktop)__TAURI_INTERNALS__.invoke=route;
          else {
            const api=async (_url,args)=>{
              if(args?.action==='start')return route('workflow_start',args);
              if(args)return [];
              return {catalog:config.catalog,templates:[config.definition],runs:[]};
            };
            api.workflowReceiptScope=()=> 'fixture-authenticated-workspace';
            window.lingerMobileApi=api;
          }
          await lingerWorkflows.open({skipTemplatePicker:true});
        },{desktop,catalog:hostCatalog,definition:template});
        await page.$eval('.wf-nav-item',button=>button.click());
        await page.waitForSelector('.wf-start');
        await page.evaluate(text=>{lingerWorkflows.state.requirement=text;},draft);
      };
      await page.goto(origin+(desktop?'/desktop':'/phone?k=fixture-token'));
      await setup();
      await page.$eval('.wf-start',button=>button.click());
      await page.waitForFunction(()=>!lingerWorkflows.state.busy&&document.querySelector('.wf-notice').textContent.includes('dropped'));
      const rows=await page.evaluate(()=>Object.entries(sessionStorage).filter(([key])=>key.startsWith('linger.workflow.start.')));
      assert.equal(rows.length,1);
      assert.match(rows[0][0],/^linger[.]workflow[.]start[.][a-f0-9]{64}$/);
      assert.equal(rows[0][1],attempts[0]);
      assert.ok(!JSON.stringify(rows).includes(draft),'receipt storage contains no task content');
      await page.reload();
      await setup();
      await page.$eval('.wf-start',button=>button.click());
      await page.waitForFunction(()=>lingerWorkflows.state.run?.id==='fixture-reload-0');
      assert.equal(receipts.size,1);
      assert.deepEqual(attempts,[attempts[0],attempts[0]]);
      assert.equal(await page.evaluate(()=>Object.keys(sessionStorage).some(key=>key.startsWith('linger.workflow.start.'))),false);
    }finally{await page.close();}
  }
}

async function checkRetargetRevisionFence(browser,origin,{deadline=false,catalogDeadline=false}={}){
  const page=await browser.newPage();
  const modal='.wf-retarget';
  const editor='[data-wf-focus="run-retarget:execute"]';
  try{
    await page.setViewport({width:deadline?950:1120,height:800});
    await page.goto(origin+'/desktop');
    await page.evaluate(async ({fixture,deadline,catalogDeadline})=>{
      __runs=[{...fixture,status:'paused'}];
      const invoke=__TAURI_INTERNALS__.invoke;
      window.__retargetRevisions=[];
      if(deadline){
        const timer=window.setTimeout;
        window.setTimeout=(callback,delay,...args)=>{
          if(delay===30000&&!__retargetRevisions.length){
            window.__expireRetarget=()=>callback(...args);
            return timer(callback,60000,...args);
          }
          return timer(callback,delay,...args);
        };
      }
      if(catalogDeadline){
        const timer=window.setTimeout;
        window.setTimeout=(callback,delay,...args)=>{
          if(delay===15000&&window.__holdCatalog){
            window.__expireCatalog=()=>callback(...args);
            return timer(callback,60000,...args);
          }
          return timer(callback,delay,...args);
        };
      }
      __TAURI_INTERNALS__.invoke=async (command,args)=>{
        if(command==='workflow_catalog'&&window.__holdCatalog){
          window.__holdCatalog=false;
          return new Promise(resolve=>window.__finishCatalog=async()=>resolve(await invoke(command,args)));
        }
        if(command==='workflow_get_run')return structuredClone(__runs[0]);
        if(command!=='workflow_retarget')return invoke(command,args);
        __retargetRevisions.push(args.revision);
        const host=__runs[0];
        if(args.revision!==host.revision)throw Error('workflow_revision_conflict');
        const next=structuredClone(host);
        next.revision++;
        const step=next.definition.steps.find(step=>step.id===args.stepId);
        step.instruction=args.instruction;
        step.target=args.target;
        __runs=[next];
        if(deadline)return new Promise(resolve=>window.__finishOldRetarget=()=>resolve(structuredClone(next)));
        return structuredClone(next);
      };
      await lingerWorkflows.openRun(fixture.id);
    },{fixture:run(template),deadline,catalogDeadline});
    await page.waitForSelector(editor);await page.$eval(editor,n=>n.click());
    await page.waitForSelector(modal+' textarea');
    await page.$eval(modal+' textarea',n=>{n.value='我的待执行步骤修改';n.dispatchEvent(new Event('input',{bubbles:true}));});
    if(catalogDeadline){
      await page.evaluate(()=>window.__holdCatalog=true);
      await page.$eval(modal+' .wf-primary',n=>n.click());
      await page.waitForFunction(()=>typeof __finishCatalog==='function');
      assert.equal(await page.evaluate(()=>typeof __expireCatalog),'function','desktop catalog preflight has a deadline');
      await page.evaluate(()=>__expireCatalog());
      await page.waitForFunction(()=>document.querySelector('.wf-retarget .wf-action-error')?.textContent.includes('本次操作未提交'));
      assert.deepEqual(await page.evaluate(()=>__retargetRevisions),[]);
      assert.equal(await page.$eval(modal+' textarea',n=>n.value),'我的待执行步骤修改');
      await page.evaluate(()=>__finishCatalog());
      await page.$eval(modal+' .wf-primary',n=>n.click());
      await page.waitForSelector(modal,{hidden:true});
      assert.deepEqual(await page.evaluate(()=>__retargetRevisions),[1],'the expired preflight did not dispatch');
      return;
    }
    if(deadline){
      await page.$eval(modal+' .wf-primary',n=>n.click());
      await page.waitForFunction(()=>typeof __finishOldRetarget==='function');
      assert.equal(await page.evaluate(()=>typeof __expireRetarget),'function','retarget write has an acknowledgement deadline');
      await page.evaluate(()=>__expireRetarget());
      await page.waitForSelector(modal,{hidden:true});
      assert.equal(await page.evaluate(()=>lingerWorkflows.state.run.definition.steps[1].instruction),'我的待执行步骤修改');
      await page.evaluate(async()=>{__finishOldRetarget();await new Promise(resolve=>setTimeout(resolve,0));});
      assert.deepEqual(await page.evaluate(()=>__retargetRevisions),[1],'exact receipt is accepted without a second write');
      assert.equal(await page.evaluate(()=>lingerWorkflows.state.error),'');
      return;
    }
    await page.evaluate(async()=>{
      const latest=structuredClone(__runs[0]);
      latest.revision++;
      latest.definition.steps[1].instruction='另一端保存的修改';
      __runs=[latest];
      await lingerWorkflows.refresh();
    });
    assert.equal(await page.$eval(modal+' textarea',n=>n.value),'我的待执行步骤修改','background update must preserve the draft');
    await page.$eval(modal+' .wf-primary',n=>n.click());
    await page.waitForFunction(()=>__retargetRevisions.length===1&&!lingerWorkflows.state.busy);
    const after=await page.evaluate(()=>({revision:__runs[0].revision,instruction:__runs[0].definition.steps[1].instruction,sent:__retargetRevisions[0]}));
    assert.deepEqual(after,{revision:2,instruction:'另一端保存的修改',sent:1});
    assert.equal(await page.$eval(modal+' textarea',n=>n.value),'我的待执行步骤修改','on conflict the earlier draft remains recoverable');
    assert.match(await page.$eval(modal+' [role="alert"]',n=>n.textContent),/另一端|更新/);
  }finally{await page.close();}
}

async function checkAntigravityOutputRecovery(browser,origin){
  const reason='client_turn_failed:antigravity_visible_output_truncated';
  const recover='[data-wf-focus="run-recover-output"]',input='[data-wf-answer]';
  const definition=structuredClone(template);
  definition.steps[1].target.engine='antigravity';
  definition.steps[1].name='代码编写';
  const fixture={...run(definition),currentStep:1,reason,status:'needs_input',createdAt:Date.now(),
    sessions:{execute:'antigravity-fixture'},attempts:[{stepIndex:1,sessionId:'antigravity-fixture',
      dispatchId:'original',turnId:'original',status:'failed',outbox:'accepted',artifactId:null}]};
  for(const desktop of [true,false]){
    const page=await browser.newPage(),errors=[];
    page.on('pageerror',error=>errors.push(error.message));
    page.setDefaultTimeout(6500);
    try{
      await page.setViewport({width:desktop?1080:390,height:844,isMobile:!desktop});
      await page.goto(origin+(desktop?'/desktop':'/phone?k=fixture-token'));
      await page.evaluate(async ({desktop,catalog,fixture})=>{
        let current=structuredClone(fixture);
        window.__posts=[];
        window.__prompts=[];
        window.confirm=message=>{__prompts.push(message);return !!window.__confirmed;};
        window.__reset=async ({run,attempt,engine,supported=true}={})=>{
          const revision=current.revision+1;
          current={...structuredClone(fixture),revision,...run};
          Object.assign(current.attempts[0],{dispatchId:'attempt-'+revision,turnId:'attempt-'+revision},attempt);
          if(engine)current.definition.steps[1].target.engine=engine;
          catalog.recoverAntigravityOutput=supported;
          await lingerWorkflows.refresh();
        };
        const invoke=async (name,args)=>{
          if(name==='workflow_catalog')return structuredClone(catalog);
          if(name==='workflow_list')return catalog.templates;
          if(name==='workflow_runs'){
            if(window.__offline)throw Error('fixture offline');
            return [structuredClone(current)];
          }
          if(name==='workflow_events')return [{seq:current.revision,kind:'output_recovered',details:{dispatchId:'original'}}];
          if(name!=='workflow_control')throw Error('unexpected '+name);
          __posts.push(args);
          if(args.revision!==current.revision)throw Error('workflow_revision_conflict');
          if(window.__failure)throw Error(__failure);
          current={...current,status:'running',reason:null,revision:current.revision+1};
          current.attempts[0].status='running';
          return structuredClone(current);
        };
        if(desktop)__TAURI_INTERNALS__.invoke=invoke;
        else window.lingerMobileApi=async (_url,args)=>{
          if(args)return invoke(args.action==='events'?'workflow_events':'workflow_control',args);
          return {catalog:await invoke('workflow_catalog'),templates:catalog.templates,runs:await invoke('workflow_runs')};
        };
        await lingerWorkflows.openRun(fixture.id,{fromConversation:true});
      },{desktop,fixture,catalog:{...hostCatalog,templates:[definition],recoverAntigravityOutput:true}});
      const posts=()=>page.evaluate(()=>__posts.map(({action,revision,text})=>[action,revision,text]));
      const fill=text=>page.$eval(input,(el,v)=>{el.value=v;el.dispatchEvent(new Event('input',{bubbles:true}));},text);
      const retry=()=>page.$$eval('.wf-run-page button',buttons=>buttons.find(b=>b.textContent.endsWith('重试当前步骤')).click());
      const idle=()=>page.waitForFunction(()=>!lingerWorkflows.state.busy);
      await page.waitForSelector(recover,{visible:true});
      assert.equal(await page.$eval(recover,n=>n.textContent),'恢复原结果');
      assert.match(await page.$eval('.wf-reason',n=>n.innerText),/回复被截断[\s\S]*不会重发任务[\s\S]*当前工作区/);
      assert.equal(await page.$eval('.wf-reason-details pre',n=>n.textContent),reason);
      await page.screenshot({path:path.join(out,'recover-output-'+(desktop?'desktop':'phone')+'.png')});
      if(!desktop)await page.setViewport({width:320,height:720,isMobile:true});
      assert.ok(await page.$eval('.wf-body',n=>n.scrollWidth<=n.clientWidth+1));
      await page.evaluate(async()=>{window.__offline=true;await lingerWorkflows.refresh(true,{background:true});});
      assert.equal(await page.$eval('.wf-run-state',n=>n.textContent),'同步中断');
      assert.equal(await page.$eval(recover,n=>n.textContent),'恢复原结果');
      await page.evaluate(async()=>{window.__offline=false;await lingerWorkflows.refresh(true,{background:true});});
      assert.equal(await page.$eval('.wf-run-state',n=>n.textContent),'等你处理');
      await retry();
      assert.match(await page.evaluate(()=>__prompts[0]),/重新执行/);
      assert.deepEqual(await posts(),[],'declining a rerun never posts');
      await fill('草稿');
      for(const [error,copy] of [['workflow_output_unavailable',/稍后再恢复/],['workflow_output_changed',/无法安全恢复/],['workflow_output_expired',/单步时限/]]){
        await page.evaluate(code=>window.__failure=code,error);
        await page.$eval(recover,n=>{n.click();n.click();});
        await idle();
        assert.match(await page.$eval('.wf-notice',n=>n.innerText),copy);
        assert.equal(await page.$eval(input,n=>n.value),'草稿');
        assert.ok(await page.$eval(recover,n=>n===document.activeElement));
      }
      await page.evaluate(()=>{delete window.__failure;});
      await page.click(recover);
      await page.waitForSelector('.wf-run-page[data-status="running"]');
      assert.deepEqual(await posts(),Array(4).fill(['recover_output',1,null]),'each recovery reads once without sending the draft or retrying');
      assert.equal(await page.$(recover),null);
      await page.click('.wf-execution-timeline > summary');
      await page.waitForSelector('.wf-execution-event');
      assert.match(await page.$eval('.wf-execution-event',n=>n.innerText),/已读取原会话结果/);
      await page.click('.wf-execution-timeline > summary');
      await page.evaluate(async selector=>{
        await __reset();
        const old=document.querySelector(selector);
        await __reset();
        old.click();
      },recover);
      assert.equal((await posts()).length,4,'a detached button cannot recover another dispatch');
      await page.evaluate(()=>{window.__confirmed=true;});
      await retry();await idle();
      assert.deepEqual((await posts()).at(-1),['retry',4,null]);
      await page.evaluate(()=>__reset({supported:false}));
      assert.equal(await page.$(recover),null,'older hosts do not offer recovery');
      await fill('先核对已完成的工作');await retry();await idle();
      assert.deepEqual((await posts()).at(-1),['answer',6,'先核对已完成的工作']);
      for(const change of [{engine:'cursor'},{attempt:{artifactId:'ordinary-result'}},{attempt:{outbox:'unknown'}},
        {attempt:{sessionId:'other-session'}},{attempt:{turnId:'other-turn'}},
        {attempt:{status:'needs_input'}},{run:{reason:'client_turn_failed:antigravity_native_turn_failed'}}]){
        await page.evaluate(change=>__reset(change),change);
        assert.equal(await page.$(recover),null);
        assert.ok(await page.$$eval('.wf-run-page button',buttons=>buttons.some(b=>b.textContent==='提交并重试当前步骤'&&b.disabled)));
      }
      await page.evaluate(()=>__reset({run:{createdAt:1}}));
      assert.equal(await page.$(recover),null);
      assert.equal(await page.$(input),null);
      assert.deepEqual(errors,[]);
    }finally{await page.close();}
  }
}

async function checkAnswerReceiptAfterLostResponse(browser,origin){
  for(const desktop of [true,false]){
    const page=await browser.newPage();
    page.setDefaultTimeout(7000);
    try{
      await page.setViewport({width:desktop?1000:390,height:840,isMobile:!desktop});
      await page.goto(origin+(desktop?'/desktop':'/phone?k=fixture-token'));
      await page.evaluate(async ({desktop,fixture,catalog,template})=>{
        const question=(revision,dispatchId)=>({...fixture,status:'needs_input',revision,reason:dispatchId,
          attempts:[{...fixture.attempts[0],dispatchId}]});
        window.__answerRun=question(1,'draft-only');
        window.__answerQuestions=question;
        window.__answerPosts=[];
        const invoke=async (command,args)=>{
          if(command==='workflow_catalog')return {...catalog,templates:[template]};
          if(command==='workflow_list')return [template];
          if(command==='workflow_runs')return [structuredClone(__answerRun)];
          if(command==='workflow_get_run')return structuredClone(__answerRun);
          if(command==='workflow_control'&&args.action==='answer'){
            __answerPosts.push(args);
            __answerRun={...question(3,'next-question'),userAnswers:[args.text],answerReceipts:{[args.revision]:0}};
            throw new TypeError('fixture lost the committed answer response');
          }
          return [];
        };
        if(desktop)__TAURI_INTERNALS__.invoke=invoke;
        else window.lingerMobileApi=async (_url,args)=>{
          if(args?.action==='get')return {run:await invoke('workflow_get_run',args)};
          if(args)return invoke('workflow_control',args);
          return {catalog:await invoke('workflow_catalog'),templates:await invoke('workflow_list'),runs:await invoke('workflow_runs')};
        };
        await lingerWorkflows.openRun(fixture.id,{fromConversation:true});
      },{desktop,fixture:run(template),catalog:hostCatalog,template});
      const input='[data-wf-answer]';
      const fill=text=>page.$eval(input,(n,value)=>{n.value=value;n.dispatchEvent(new Event('input',{bubbles:true}));},text);
      await page.waitForSelector(input);
      await fill('同一段文字');
      await page.evaluate(async()=>{__answerRun=__answerQuestions(2,'submit-question');await lingerWorkflows.refresh();});
      await page.waitForFunction(()=>lingerWorkflows.state.run.reason==='submit-question');
      await fill('同一段文字');
      await page.$$eval('button',buttons=>buttons.find(n=>n.textContent==='提交并重试当前步骤').click());
      await page.waitForFunction(()=>__answerPosts.length===1&&!lingerWorkflows.state.busy);
      await page.evaluate(()=>lingerWorkflows.refresh());
      await page.waitForFunction(()=>lingerWorkflows.state.run.reason==='next-question');
      const retained=await page.$$eval('.wf-answer-drafts details',nodes=>nodes.map(n=>n.dataset.wfDisclosure));
      assert.equal(retained.length,1,'only the truly unsent draft survives a committed answer with a lost response');
      assert.match(retained[0],/draft-only/);
      assert.equal(await page.$eval(input,n=>n.value),'','accepted answer must not populate a different question');
      assert.equal(await page.evaluate(()=>__answerPosts.length),1,'receipt reconciliation must not resend');
    }finally{await page.close();}
  }
}

async function checkClosedReviewWriterAttestation(browser,origin){
  for(const desktop of [true,false]){
    const page=await browser.newPage();
    page.setDefaultTimeout(7000);
    try{
      await page.setViewport({width:desktop?1000:390,height:840,isMobile:!desktop});
      await page.goto(origin+(desktop?'/desktop':'/phone?k=fixture-token'));
      await page.evaluate(async ({desktop,fixture,catalog,template})=>{
        window.__writerRun={...fixture,status:'stopped',currentStep:2,reason:'rework_limit_reached',
          lastReview:'review-fixture',reviewFollowupClosed:true,writerCheck:'checking'};
        window.__writerControls=[];
        const invoke=async (command,args)=>{
          if(command==='workflow_catalog')return {...catalog,templates:[template]};
          if(command==='workflow_list')return [template];
          if(command==='workflow_runs')return [structuredClone(__writerRun)];
          if(command==='workflow_get_run')return structuredClone(__writerRun);
          if(command==='workflow_control'){
            __writerControls.push(args.action);
            __writerRun={...__writerRun,writerCheck:'confirmed',revision:__writerRun.revision+1};
            return structuredClone(__writerRun);
          }
          return [];
        };
        if(desktop)__TAURI_INTERNALS__.invoke=invoke;
        else window.lingerMobileApi=async (_url,args)=>{
          if(args?.action==='get')return {run:await invoke('workflow_get_run',args)};
          if(args)return invoke('workflow_control',args);
          return {catalog:await invoke('workflow_catalog'),templates:await invoke('workflow_list'),runs:await invoke('workflow_runs')};
        };
        await lingerWorkflows.openRun(fixture.id);
      },{desktop,fixture:run(template),catalog:hostCatalog,template});
      const confirm='[data-wf-focus="confirm-writers-stopped"]';
      await page.waitForFunction(()=>document.querySelector('.wf-run-page')?.textContent.includes('正在检查后台任务是否已停止'));
      assert.equal(await page.$(confirm),null);
      await page.evaluate(async()=>{__writerRun={...__writerRun,writerCheck:'needs_confirmation'};await lingerWorkflows.refresh();});
      await page.waitForSelector(confirm,{visible:true});
      assert.equal(await page.$('.wf-review-handoff,.wf-rework-exhausted,.wf-review-retry'),null,'closing follow-up must leave review actions closed');
      await page.evaluate(()=>{window.confirm=()=>true;});
      await page.$eval(confirm,button=>button.click());
      await page.waitForFunction(()=>!lingerWorkflows.state.busy&&lingerWorkflows.state.run?.writerCheck==='confirmed');
      assert.deepEqual(await page.evaluate(()=>__writerControls),['confirm_writers_stopped']);
      assert.equal(await page.$(confirm),null);
      assert.equal(await page.evaluate(()=>lingerWorkflows.state.run.reviewFollowupClosed),true);
    }finally{await page.close();}
  }
}

async function checkWorkflowImeEscape(browser,origin){
  for(const desktop of [true,false]){
    const page=await browser.newPage();
    page.setDefaultTimeout(7000);
    try{
      await page.setViewport({width:desktop?950:320,height:720,isMobile:!desktop});
      await page.goto(origin+(desktop?'/desktop':'/phone?k=fixture-token'));
      await page.$eval('#workflow-launch',button=>button.click());
      if(!desktop){
        await page.waitForSelector('.wf-phone-list .wf-nav-item');
        await page.$eval('.wf-phone-list .wf-nav-item',button=>button.click());
      }
      const input='.wf-brief textarea';
      await page.waitForSelector(input);
      await page.focus(input);
      const result=await page.$eval(input,n=>{
        const nativeDefaultAllowed=['Escape','Tab'].every(key=>
          n.dispatchEvent(new KeyboardEvent('keydown',{key,isComposing:true,bubbles:true,cancelable:true})));
        const root=document.querySelector('#linger-workflows');
        return {nativeDefaultAllowed,open:!root.hidden,editing:n.isConnected&&document.activeElement===n};
      });
      assert.deepEqual(result,{nativeDefaultAllowed:true,open:true,editing:true},
        'Escape while composing dismisses IME candidates, not the workflow editor');
      await page.keyboard.press('Escape');
      await page.waitForFunction(desktop=>{
        const root=document.querySelector('#linger-workflows');
        return desktop?root.hidden:root.dataset.phoneScreen==='list';
      },{},desktop);
    }finally{await page.close();}
  }
}

async function checkWorkflowLinkedSessionRestore(browser,origin){
  for(const desktop of [true,false]){
    const page=await browser.newPage();
    page.setDefaultTimeout(7000);
    try{
      await page.setViewport({width:desktop?950:320,height:720,isMobile:!desktop});
      await page.goto(origin+(desktop?'/desktop':'/phone?k=fixture-token'));
      await page.evaluate(async ({desktop,fixture,catalog,template})=>{
        const session='chatgpt-fixture-trashed';
        const run={...fixture,sessions:{plan:session}};
        let restored=false;
        window.__workflowRestores=[];
        window.__workflowOpened=[];
        window.lingerOpenListSession=id=>__workflowOpened.push(id);
        const invoke=async (command,args)=>{
          if(command==='workflow_catalog')return {...catalog,templates:[template]};
          if(command==='workflow_list')return [template];
          if(command==='workflow_runs')return [run];
          if(command==='workflow_get_run')return run;
          if(command==='session_link_states')return {[session]:{id:session,status:restored?'active':'trash'}};
          if(command==='restore_deleted_session_exact'){
            __workflowRestores.push(args.id??args.sessionId);
            restored=true;
            throw new TypeError('fixture lost the committed restore response');
          }
          return [];
        };
        if(desktop)__TAURI_INTERNALS__.invoke=invoke;
        else window.lingerMobileApi=async (url,args)=>{
          if(url==='/api/sessions/links')return invoke('session_link_states',args);
          if(url==='/api/sessions/restore')return invoke('restore_deleted_session_exact',args);
          if(args?.action==='get')return {run};
          return {catalog:await invoke('workflow_catalog'),templates:[template],runs:[run]};
        };
        await lingerWorkflows.openRun(fixture.id);
      },{desktop,fixture:run(template),catalog:hostCatalog,template});
      const linked='.sl-run-links';
      const action=linked+' .sl-link-control button';
      await page.waitForSelector(linked+' summary');
      await page.$eval(linked+' summary',node=>node.click());
      await page.waitForSelector(action);
      await page.focus(action);
      await page.keyboard.press('Enter');
      await page.waitForFunction(selector=>document.querySelector(selector)?.textContent==='打开会话',{},action);
      assert.equal(await page.evaluate(()=>document.activeElement.textContent),'打开会话',
        'focus transfers when an authoritative restore replaces its button');
      assert.equal(await page.evaluate(()=>lingerWorkflows.state.error),'','confirmed restore does not report the lost acknowledgement as an error');
      await page.keyboard.press('Enter');
      await page.waitForFunction(()=>__workflowOpened.length===1);
      assert.deepEqual(await page.evaluate(()=>({restored:__workflowRestores,opened:__workflowOpened})),
        {restored:['chatgpt-fixture-trashed'],opened:['chatgpt-fixture-trashed']});
    }finally{await page.close();}
  }
}

async function checkWorkflowDelayedEditorNavigation(browser,origin){
  const desktop=await browser.newPage(),phone=await browser.newPage();
  desktop.setDefaultTimeout(6500);phone.setDefaultTimeout(6500);
  try{
    await desktop.goto(origin+'/desktop');
    await desktop.$eval('#workflow-launch',button=>button.click());
    await desktop.waitForSelector('.wf-import');
    await desktop.evaluate(async fixture=>{
      window.__runs=[fixture];
      await lingerWorkflows.refresh();
      const invoke=__TAURI_INTERNALS__.invoke;
      __TAURI_INTERNALS__.invoke=(name,args)=>name==='get_state'
        ?new Promise((resolve,reject)=>{window.__resolveOldImport=resolve;window.__rejectOldImport=reject;}):invoke(name,args);
    },run(template));
    await desktop.$eval('.wf-import',button=>button.click());
    await desktop.waitForFunction(()=>typeof __rejectOldImport==='function');
    await desktop.$eval('.wf-new-template',button=>button.click());
    await desktop.waitForSelector('.wf-picker');
    await desktop.evaluate(async()=>{
      __resolveOldImport({activeSessionId:'fixture',sessions:[{id:'fixture',messages:[{role:'user',body:'旧导入'}]}]});
      await new Promise(resolve=>setTimeout(resolve,0));
    });
    assert.equal(await desktop.$('.wf-reader[aria-label="选择当前会话消息"]'),null,'a delayed import cannot stack over another picker');
    await desktop.keyboard.press('Escape');
    await desktop.evaluate(()=>{delete window.__rejectOldImport;});
    await desktop.$eval('.wf-import',button=>button.click());
    await desktop.waitForFunction(()=>typeof __rejectOldImport==='function');
    await desktop.$eval('.wf-new-template',button=>button.click());
    await desktop.waitForSelector('.wf-picker');
    await desktop.keyboard.press('Escape');
    await desktop.waitForSelector('.wf-picker',{hidden:true});
    await desktop.evaluate(async()=>{
      __resolveOldImport({activeSessionId:'fixture',sessions:[{id:'fixture',messages:[{role:'user',body:'旧导入'}]}]});
      await new Promise(resolve=>setTimeout(resolve,0));
    });
    assert.equal(await desktop.$('.wf-reader[aria-label="选择当前会话消息"]'),null,'a dismissed newer picker still supersedes the old import');
    await desktop.evaluate(()=>{delete window.__rejectOldImport;});
    await desktop.$eval('.wf-import',button=>button.click());
    await desktop.waitForFunction(()=>typeof __rejectOldImport==='function');
    await desktop.$eval('.wf-history .wf-nav-item',button=>button.click());
    await desktop.waitForSelector('.wf-run-page');
    await desktop.evaluate(async()=>{
      __rejectOldImport(Error('fixture obsolete import error'));
      await new Promise(resolve=>setTimeout(resolve,0));
    });
    assert.equal(await desktop.evaluate(()=>lingerWorkflows.state.error),'','old import errors cannot leak into another run');

    await phone.setViewport({width:320,height:720,isMobile:true});
    await phone.goto(origin+'/phone?k=fixture-token');
    await phone.evaluate(({template,catalog})=>{
      const nativeTimer=window.setTimeout;
      window.setTimeout=(fn,delay,...args)=>nativeTimer(fn,delay===15000?40:delay,...args);
      window.__startWrites=0;
      window.lingerMobileApi=(_url,args,options)=>{
        if(args?.action==='start')__startWrites++;
        if(!args&&window.__holdPreflight){
          return new Promise((_,reject)=>options?.signal?.addEventListener('abort',
            ()=>reject(new DOMException('Aborted','AbortError')),{once:true}));
        }
        return Promise.resolve({catalog:{...catalog,templates:[template]},templates:[template],runs:[]});
      };
    },{template,catalog:hostCatalog});
    await phone.$eval('#workflow-launch',button=>button.click());
    await phone.waitForSelector('.wf-phone-list .wf-nav-item');
    await phone.$eval('.wf-phone-list .wf-nav-item',button=>button.click());
    await phone.waitForSelector('.wf-start');
    await phone.$eval('.wf-brief textarea',input=>{input.value='仍需保留的运行草稿';input.dispatchEvent(new Event('input',{bubbles:true}));});
    await phone.evaluate(()=>{__holdPreflight=true;});
    await phone.$eval('.wf-start',button=>button.click());
    await phone.waitForFunction(()=>!lingerWorkflows.state.busy&&lingerWorkflows.state.error.includes('未提交'));
    assert.equal(await phone.evaluate(()=>__startWrites),0);
    assert.equal(await phone.$eval('.wf-brief textarea',input=>input.value),'仍需保留的运行草稿');
    await phone.$eval('[data-wf-back]',button=>button.click());
    await phone.waitForSelector('.wf-phone-list .wf-nav-item');
  }finally{await desktop.close();await phone.close();}
}

async function checkReviewDelivery(browser,origin){
  const definition=structuredClone(template);
  Object.assign(definition.steps[2],{name:'Review',target:{engine:'chatgpt',transport:'silent'}});
  const reason='failed to load configuration: invalid transport\nin `mcp_servers.linger`\n';
  for(const desktop of [true,false]){
    const page=await browser.newPage();
    page.setDefaultTimeout(10000);
    try{
      await page.setViewport(desktop?{width:1150,height:850}:{width:320,height:720,isMobile:true});
      await page.goto(origin+(desktop?'/desktop':'/phone?k=fixture-token'));
      await page.evaluate(async ({desktop,fixture,catalog,reason})=>{
        const a={stepIndex:2,dispatchId:'d3',sessionId:'chatgpt-review',status:'dispatching',outbox:'unknown'};
        const current={...fixture,createdAt:Date.now(),status:'needs_reconcile',currentStep:2,reason,
          attempts:[{stepIndex:0,status:'succeeded'},{stepIndex:1,status:'succeeded'},a]};
        window.__reviewControls=[];
        window.__fixtureReviewQuota=()=>{
          Object.assign(current,{status:'waiting_quota',reason:'waiting_quota:quota_unknown',
            quotaWait:{nextCheckAtMs:Date.now()+60000,autoResumes:0}});
          Object.assign(a,{status:'failed',outbox:'accepted'});
          current.revision++;
          document.querySelector('.wf-refresh').click();
        };
        const invoke=async (command,args)=>{
          if(command==='workflow_catalog')return {...catalog,templates:[fixture.definition]};
          if(command==='workflow_list')return [fixture.definition];
          if(command==='workflow_runs')return [structuredClone(current)];
          if(command==='workflow_get_run')return structuredClone(current);
          if(command==='workflow_control'){
            __reviewControls.push([args.action,args.revision,args.text]);
            if(args.action==='reconcile'){
              Object.assign(current,{status:'paused',reason:'delivery_confirmed_not_sent'});
              Object.assign(a,{status:'queued',outbox:'pending'});
            }else if(args.action==='resume'){
              Object.assign(current,{status:'needs_input',reason:'review_config_not_sent:'+reason});
              Object.assign(a,{status:'failed',outbox:'rejected'});
            }else if(args.action==='retry'){
              Object.assign(current,{status:'running',reason:null});
              Object.assign(a,{status:'running',outbox:'accepted',turnId:'d4',dispatchId:'d4'});
            }else throw Error('unexpected control');
            current.revision++;
            return structuredClone(current);
          }
          return [];
        };
        if(desktop)__TAURI_INTERNALS__.invoke=invoke;
        else window.lingerMobileApi=async (_url,args)=>{
          if(args?.action==='get')return {run:await invoke('workflow_get_run',args)};
          if(args)return invoke('workflow_control',args);
          return {catalog:await invoke('workflow_catalog'),templates:[fixture.definition],runs:await invoke('workflow_runs')};
        };
        await lingerWorkflows.openRun(current.id);
      },{desktop,fixture:run(definition),catalog:hostCatalog,reason});
      const action=async (label,status)=>{
        await page.$$eval('.wf-run-page button',(buttons,text)=>buttons.find(n=>n.textContent===text).click(),label);
        await page.waitForFunction(expected=>!lingerWorkflows.state.busy&&document.querySelector('.wf-run-page')?.dataset.status===expected,{},status);
      };
      const visible=()=>page.$eval('.wf-run-page > .wf-reason',n=>n.innerText);
      assert.match(await visible(),/检查评审任务是否已发出/);
      assert.doesNotMatch(await visible(),/invalid transport/);
      assert.equal(await page.$eval('.wf-reason-details pre',n=>n.textContent),reason);
      assert.equal(await page.$eval('.wf-run-state',n=>n.textContent),'待核对投递');
      assert.deepEqual(await page.evaluate(()=>__reviewControls),[]);
      await action('核对原客户端','paused');
      assert.match(await visible(),/沿用原代码快照/);
      assert.deepEqual(await page.evaluate(()=>__reviewControls),[['reconcile',1,null]]);
      await action('继续评审','needs_input');
      assert.match(await visible(),/评审任务未发送/);
      assert.equal(await page.$('[data-wf-answer]'),null);
      assert.ok(await page.$eval('.wf-body',n=>n.scrollWidth<=n.clientWidth));
      assert.doesNotMatch(await page.$eval('.wf-run-page',n=>n.innerText),/核对原客户端|确已停止/);
      await action('重试评审','running');
      assert.deepEqual(await page.evaluate(()=>__reviewControls),[['reconcile',1,null],['resume',2,null],['retry',3,null]]);
      assert.equal(await page.$('.wf-run-page > .wf-reason'),null);
      await page.evaluate(()=>__fixtureReviewQuota());
      await page.waitForFunction(()=>document.querySelector('.wf-run-page')?.dataset.status==='waiting_quota');
      assert.match(await visible(),/额度不足.*自动检测.*无需人工核对/);
      assert.match(await page.$eval('.wf-run-page',n=>n.innerText),/下次检测/);
      assert.doesNotMatch(await page.$eval('.wf-run-page',n=>n.innerText),/核对原客户端|确已停止/);
      assert.deepEqual(await page.evaluate(()=>__reviewControls),[['reconcile',1,null],['resume',2,null],['retry',3,null]]);
    }finally{await page.close();}
  }
}

async function checkWorkflowStopReconciliation(browser,origin){
  for(const desktop of [true,false]){
    const page=await browser.newPage();
    page.setDefaultTimeout(6500);
    try{
      await page.setViewport({width:desktop?950:320,height:720,isMobile:!desktop});
      await page.goto(origin+(desktop?'/desktop':'/phone?k=fixture-token'));
      await page.evaluate(async ({desktop,fixture,catalog,template})=>{
        window.__stoppingRun={...fixture,status:'stopping',reason:'restart_requires_delivery_reconciliation',
          attempts:[{...fixture.attempts[0],dispatchId:'stopping-dispatch',status:'cancel_requested',outbox:'dispatching'}]};
        window.__stoppingControls=[];
        const invoke=async (command,args)=>{
          if(command==='workflow_catalog')return {...catalog,templates:[template]};
          if(command==='workflow_list')return [template];
          if(command==='workflow_runs')return [structuredClone(__stoppingRun)];
          if(command==='workflow_get_run')return structuredClone(__stoppingRun);
          if(command==='workflow_control'){
            __stoppingControls.push([args.action,args.revision]);
            if(args.action!=='reconcile'||__stoppingRun.attempts[0].outbox!=='unknown')throw Error('unexpected stop control');
            if(__stoppingControls.length===1)return structuredClone(__stoppingRun);
            const attempts=[{...__stoppingRun.attempts[0],status:'cancelled',outbox:'cancelled'}];
            __stoppingRun={...__stoppingRun,revision:__stoppingRun.revision+1,status:'stopped',reason:'delivery_confirmed_not_sent',
              attempts,writerCheck:'confirmed'};
            return structuredClone(__stoppingRun);
          }
          return [];
        };
        if(desktop)__TAURI_INTERNALS__.invoke=invoke;
        else window.lingerMobileApi=async (_url,args)=>{
          if(args?.action==='get')return {run:await invoke('workflow_get_run',args)};
          if(args)return invoke('workflow_control',args);
          return {catalog:await invoke('workflow_catalog'),templates:[template],runs:await invoke('workflow_runs')};
        };
        await lingerWorkflows.openRun(fixture.id);
      },{desktop,fixture:run(template),catalog:hostCatalog,template});
      const reconcile=()=>page.evaluate(()=>[...document.querySelectorAll('.wf-run-page button')]
        .some(n=>n.textContent==='核对原客户端'));
      await page.waitForSelector('.wf-run-page[data-status="stopping"]');
      assert.equal(await reconcile(),false,'cannot reconcile a send still in progress');
      await page.evaluate(async()=>{
        __stoppingRun.revision++;
        __stoppingRun.attempts[0].outbox='unknown';
        await lingerWorkflows.refresh();
      });
      assert.equal(await reconcile(),true,'a stopped request with unknown delivery offers original client reconciliation');
      await page.$$eval('.wf-run-page button',buttons=>buttons.find(n=>n.textContent==='核对原客户端').focus());
      await page.keyboard.press('Enter');
      await page.waitForFunction(()=>!lingerWorkflows.state.busy&&lingerWorkflows.state.error.includes('暂未找到可核对的投递回执'));
      assert.equal(await page.evaluate(()=>document.activeElement.dataset.wfFocus),'run-reconcile','inconclusive result keeps keyboard retry available');
      await page.keyboard.press('Enter');
      await page.waitForSelector('.wf-run-page[data-status="stopped"]');
      assert.equal(await reconcile(),false);
      assert.deepEqual(await page.evaluate(()=>__stoppingControls),[['reconcile',2],['reconcile',2]]);
      assert.match(await page.$eval('.wf-run-page',n=>n.textContent),/上次交接没有发出/);
    }finally{await page.close();}
  }
}

async function checkWorkflowRenameReceipt(browser,origin,{deadline=false}={}){
  for(const desktop of [true,false]){
    const page=await browser.newPage();
    page.setDefaultTimeout(6500);
    try{
      await page.setViewport({width:desktop?950:320,height:720,isMobile:!desktop});
      await page.goto(origin+(desktop?'/desktop':'/phone?k=fixture-token'));
      await page.evaluate(async ({desktop,fixture,catalog,template,deadline})=>{
        let authoritative={...fixture,taskTitle:'原任务名称'};
        window.__renameWrites=[];
        if(deadline){
          const timer=window.setTimeout;
          window.setTimeout=(fn,delay,...args)=>{
            if(delay===30000&&__renameWrites.length===1){
              window.__expireRename=()=>fn(...args);
              return timer(fn,60000,...args);
            }
            return timer(fn,delay,...args);
          };
        }

        const invoke=async (command,args)=>{
          if(command==='workflow_catalog')return {...catalog,templates:[template]};
          if(command==='workflow_list')return [template];
          if(command==='workflow_runs'){
            const captured=structuredClone(authoritative);
            if(window.__holdRenameOverview){
              window.__holdRenameOverview=false;
              return new Promise(resolve=>window.__finishOldRenameOverview=()=>resolve([captured]));
            }
            return [captured];
          }
          if(command==='workflow_get_run')return structuredClone(authoritative);
          if(command==='workflow_rename_run'){
            __renameWrites.push([args.expectedTitle,args.title]);
            if(authoritative.taskTitle!==args.expectedTitle)throw Error('workflow_task_title_conflict');
            authoritative={...authoritative,taskTitle:args.title};
            if(__renameWrites.length===2){
              if(!deadline)throw new TypeError('fixture lost committed rename response');
              return new Promise(resolve=>window.__finishRename=()=>resolve(structuredClone(authoritative)));
            }
            return structuredClone(authoritative);
          }
          return [];
        };
        if(desktop)__TAURI_INTERNALS__.invoke=invoke;
        else window.lingerMobileApi=async (_url,args)=>{
          if(args?.action==='get')return {run:await invoke('workflow_get_run',args)};
          if(args?.action==='rename_run')return invoke('workflow_rename_run',args);
          return {catalog:await invoke('workflow_catalog'),templates:[template],runs:await invoke('workflow_runs')};
        };
        await lingerWorkflows.openRun(fixture.id);
      },{desktop,fixture:run(template),catalog:hostCatalog,template,deadline});
      const trigger='[data-wf-focus="rename-run"]',input='.wf-rename-run input';
      const fill=async title=>{
        await page.$eval(trigger,n=>n.click());
        await page.waitForSelector(input);
        await page.$eval(input,(node,value)=>{node.value=value;node.dispatchEvent(new Event('input',{bubbles:true}));},title);
      };
      const submit=()=>page.keyboard.press('Enter');
      await fill('已更新名称');
      await page.evaluate(()=>{
        __holdRenameOverview=true;
        window.__oldRenameRead=lingerWorkflows.refresh(true,{background:true});
      });
      await page.waitForFunction(()=>typeof __finishOldRenameOverview==='function');
      await submit();
      await page.waitForSelector('.wf-rename-run',{hidden:true});
      await page.evaluate(async()=>{__finishOldRenameOverview();await __oldRenameRead;});
      assert.equal(await page.$eval('.wf-run-task-name',n=>n.textContent),'已更新名称','late older overview cannot revert a verified title');
      await fill('回执丢失但已保存');
      await submit();
      if(deadline){
        await page.waitForFunction(()=>typeof __finishRename==='function');
        assert.equal(await page.evaluate(()=>typeof __expireRename),'function','renaming a workflow run has an acknowledgement deadline');
        await page.keyboard.down('Shift');
        await page.keyboard.press('Tab');
        await page.keyboard.up('Shift');
        assert.ok(await page.evaluate(()=>document.querySelector('.wf-rename-run').contains(document.activeElement)),
          'pending rename keeps keyboard focus inside its dialog');

        await page.evaluate(()=>__expireRename());
      }
      await page.waitForSelector('.wf-rename-run',{hidden:true});
      assert.equal(await page.$eval('.wf-run-task-name',n=>n.textContent),'回执丢失但已保存');
      assert.deepEqual(await page.evaluate(()=>__renameWrites),[['原任务名称','已更新名称'],['已更新名称','回执丢失但已保存']]);
    }finally{await page.close();}
  }
}

async function checkWorkflowDeleteReceipt(browser,origin,{deadline=false}={}){
  for(const desktop of [true,false]){
    const page=await browser.newPage();
    page.setDefaultTimeout(6500);
    try{
      await page.setViewport({width:desktop?950:320,height:720,isMobile:!desktop});
      await page.goto(origin+(desktop?'/desktop':'/phone?k=fixture-token'));
      await page.evaluate(async ({desktop,catalog,template,deadline})=>{
        let templates=[template,{...template,id:'keep-this',name:'另一条模板'}];
        window.__deletes=[];
        if(deadline){
          const timer=window.setTimeout;
          window.setTimeout=(fn,delay,...args)=>{
            if(delay===30000&&!__deletes.length){
              window.__expireDelete=()=>fn(...args);
              return timer(fn,60000,...args);
            }
            return timer(fn,delay,...args);
          };
        }

        window.confirm=()=>true;
        const invoke=async (command,args)=>{
          if(command==='workflow_catalog')return {...catalog,templates:[]};
          if(command==='workflow_list'){
            if(__deletes.length===2)throw Error('fixture post-delete overview offline');
            return structuredClone(templates);
          }
          if(command==='workflow_runs')return [];
          if(command==='workflow_delete'){
            __deletes.push([args.id,args.revision]);
            templates=templates.filter(d=>d.id!==args.id);
            if(__deletes.length===1){
              if(!deadline)throw new TypeError('fixture lost committed deletion reply');
              return new Promise(resolve=>window.__finishDelete=()=>resolve(null));
            }
            return null;
          }
          return [];
        };
        if(desktop)__TAURI_INTERNALS__.invoke=invoke;
        else window.lingerMobileApi=async (_url,args)=>{
          if(args?.action==='delete')return invoke('workflow_delete',args);
          return {catalog:await invoke('workflow_catalog'),templates:await invoke('workflow_list'),runs:[]};
        };
        await lingerWorkflows.open({skipTemplatePicker:true});
      },{desktop,catalog:hostCatalog,template,deadline});
      const open=label=>page.$$eval('.wf-nav-item', (nodes,label)=>nodes.find(n=>n.textContent.startsWith(label)).click(),label);
      const remove=async()=>{
        if(!desktop)await page.$eval('[aria-label="模板操作"]',n=>n.click());
        await page.$$eval(desktop?'.wf-heading button':'.wf-action-sheet button',
          nodes=>nodes.find(n=>n.textContent==='删除模板').click());
        if(deadline&&await page.evaluate(()=>__deletes.length===1)){
          await page.waitForFunction(()=>typeof __finishDelete==='function');
          assert.equal(await page.evaluate(()=>typeof __expireDelete),'function','deleting a workflow template has an acknowledgement deadline');
          await page.evaluate(()=>__expireDelete());
        }
        await page.waitForFunction(()=>!lingerWorkflows.state.busy);
      };
      await open(template.name);
      await remove();
      await page.waitForFunction(()=>__deletes.length===1&&!lingerWorkflows.state.busy);
      assert.equal(await page.evaluate(()=>lingerWorkflows.state.error),'','a read confirming absence resolves a lost delete acknowledgement');
      assert.deepEqual(await page.evaluate(()=>lingerWorkflows.state.templates.map(t=>t.id)),['keep-this']);
      if(!desktop)assert.equal(await page.$('.wf-action-sheet'),null);
      await open('另一条模板');
      await remove();
      await page.waitForFunction(()=>__deletes.length===2&&!lingerWorkflows.state.busy);
      assert.equal(await page.evaluate(()=>lingerWorkflows.state.error),'','confirmed deletion is not reported as failed because overview is offline');
      assert.deepEqual(await page.evaluate(()=>lingerWorkflows.state.templates),[]);
      assert.deepEqual(await page.evaluate(()=>__deletes),[[template.id,template.revision],['keep-this',template.revision]]);
    }finally{await page.close();}
  }
}

async function checkWorkflowSaveReceipt(browser,origin,{deadline=false}={}){
  for(const desktop of [true,false]){
    const page=await browser.newPage();
    page.setDefaultTimeout(6500);
    try{
      await page.setViewport({width:desktop?950:320,height:720,isMobile:!desktop});
      await page.goto(origin+(desktop?'/desktop':'/phone?k=fixture-token'));
      await page.evaluate(async ({desktop,catalog,template,deadline})=>{
        let stored=structuredClone(template);
        window.__saves=[];window.__templateReadOffline=false;
        if(deadline){
          const timer=window.setTimeout;
          window.setTimeout=(callback,delay,...args)=>{
            const key=delay===30000&&!__saves.length?'__expireSaveWrite':
              delay===15000&&__saves.length===3?'__expireSaveRead':null;
            if(key){window[key]=()=>callback(...args);return timer(callback,60000,...args);}
            return timer(callback,delay,...args);
          };
        }
        const invoke=async (command,args,options)=>{
          if(command==='workflow_catalog')return {...catalog,templates:[]};
          if(command==='workflow_list'){
            if(__templateReadOffline)throw Error('fixture post-save overview offline');
            if(deadline&&__saves.length===3){
              options?.signal?.addEventListener('abort',()=>{window.__saveReadAborted=true;},{once:true});
              return new Promise(resolve=>window.__finishSaveRead=()=>resolve([structuredClone(stored)]));
            }
            return [structuredClone(stored)];
          }
          if(command==='workflow_runs')return [];
          if(command==='workflow_save'){
            const sent=structuredClone(args.definition);
            __saves.push([sent.name,sent.revision]);
            if(sent.revision!==stored.revision)throw Error('workflow_revision_conflict');
            const rev=stored.revision+1;
            const encoded=Object.fromEntries(Object.entries(sent).reverse());
            encoded.branch=null;
            for(const step of encoded.steps){
              step.target={...step.target,modelParams:[],effort:null,transport:step.target.transport??null};
            }
            stored={...encoded,revision:rev};
            if(__saves.length===1){
              if(!deadline)throw new TypeError('fixture lost committed save response');
              const captured=structuredClone(stored);
              options?.signal?.addEventListener('abort',()=>{window.__saveWriteAborted=true;},{once:true});
              return new Promise(resolve=>window.__finishSaveWrite=()=>resolve(captured));
            }
            if(__saves.length===2)__templateReadOffline=true;
            if(__saves.length===3){
              stored.steps[0].instruction='另一端同时修改指令';
              throw new TypeError('fixture save outcome ambiguous and differs from draft');
            }
            return structuredClone(stored);
          }
          return [];
        };
        if(desktop)__TAURI_INTERNALS__.invoke=invoke;
        else window.lingerMobileApi=async (_url,args,options)=>{
          if(args?.action==='save')return invoke('workflow_save',args,options);
          return {catalog:await invoke('workflow_catalog'),templates:await invoke('workflow_list',undefined,options),runs:[]};
        };
        await lingerWorkflows.open({skipTemplatePicker:true});
      },{desktop,catalog:hostCatalog,template,deadline});
      if(!desktop)await page.$eval('.wf-phone-list .wf-nav-item',node=>node.click());
      const fill=name=>page.$eval('input[name="workflowName"]',(input,value)=>{
        const settings=input.closest('details');if(settings)settings.open=true;
        input.value=value;input.dispatchEvent(new Event('input',{bubbles:true}));
      },name);
      const save=async writes=>{
        await page.$$eval('button',nodes=>nodes.find(n=>n.textContent==='保存模板').click());
        if(deadline&&writes===1){
          await page.waitForFunction(()=>typeof __finishSaveWrite==='function');
          assert.equal(await page.evaluate(()=>typeof __expireSaveWrite),'function','saving a workflow template has an acknowledgement deadline');
          await page.evaluate(()=>__expireSaveWrite());
        }
        if(deadline&&writes===3){
          await page.waitForFunction(()=>typeof __finishSaveRead==='function');
          assert.equal(await page.evaluate(()=>typeof __expireSaveRead),'function','confirming an ambiguous save has a read deadline');
          await page.evaluate(()=>__expireSaveRead());
        }
        await page.waitForFunction(count=>__saves.length===count&&!lingerWorkflows.state.busy,{},writes);
      };
      await fill('回执丢失但已保存');
      await save(1);
      assert.equal(await page.evaluate(()=>lingerWorkflows.state.error),'','a read of the identical new revision confirms save');
      assert.equal(await page.evaluate(()=>lingerWorkflows.state.definition.revision),2);
      if(deadline&&!desktop)assert.equal(await page.evaluate(()=>__saveWriteAborted),true);
      await fill('刷新失败不影响结果');
      await save(2);
      assert.equal(await page.evaluate(()=>lingerWorkflows.state.error),'','post-save overview error must not undo a confirmed save');
      assert.equal(await page.evaluate(()=>lingerWorkflows.state.templates[0].revision),3);
      await page.evaluate(()=>{__templateReadOffline=false;});
      await fill('不要覆盖当前草稿');
      await save(3);
      assert.match(await page.evaluate(()=>lingerWorkflows.state.error),deadline?/无法核对模板保存结果/:/differs from draft/);
      if(deadline){
        if(!desktop)assert.equal(await page.evaluate(()=>__saveReadAborted),true);
        await page.evaluate(async()=>{__finishSaveWrite();__finishSaveRead();await new Promise(resolve=>setTimeout(resolve,0));});
      }
      assert.equal(await page.$eval('input[name="workflowName"]',n=>n.value),'不要覆盖当前草稿');
      assert.equal(await page.evaluate(()=>lingerWorkflows.state.definition.steps[0].instruction),template.steps[0].instruction);
      assert.deepEqual(await page.evaluate(()=>__saves.map(([,rev])=>rev)),[1,2,3]);
    }finally{await page.close();}
  }
}

async function checkWorkflowChatgptStartup(browser,origin){
  for(const desktop of [true,false])for(const scenario of ['new','desktop','bound','legacy']){
    const page=await browser.newPage();
    page.setDefaultTimeout(7000);
    try{
      await page.setViewport({width:desktop?1060:320,height:720,isMobile:!desktop});
      await page.goto(origin+(desktop?'/desktop':'/phone?k=fixture-token'));
      await page.evaluate(async ({desktop,scenario,catalog,template,fixture})=>{
        const edited=structuredClone(template);
        edited.steps[1].target.engine='antigravity';
        if(scenario==='legacy')delete catalog.chatgptTransports;
        if(scenario==='desktop'||scenario==='bound'){
          edited.steps[0].target.sessionId='chatgpt-silent';
          edited.steps[2].target=scenario==='bound'?{engine:'chatgpt',sessionId:'chatgpt-fixed'}
            :{engine:'chatgpt',transport:'desktop',model:'fixture-model',effort:'high'};
        }
        window.__workflowStarts=[];
        let run=null;
        const invoke=async (command,args)=>{
          if(command==='workflow_catalog')return {...catalog,templates:[structuredClone(edited)]};
          if(command==='workflow_list')return [structuredClone(edited)];
          if(command==='workflow_runs')return run?[run]:[];
          if(command==='workflow_sessions')return [
            {id:'chatgpt-silent',engine:'chatgpt',chatgptTransport:'silent'},
            {id:'chatgpt-fixed',engine:'chatgpt',chatgptTransport:'desktop'}
          ];
          if(command==='workflow_start'){
            __workflowStarts.push(structuredClone(args));
            if(args.definition.steps.some(s=>s.target.engine==='chatgpt'&&s.target.transport!=='silent')){
              const code='workflow_chatgpt_debug_port_unavailable:9334;请先在客户端连接设置中启用调试连接';
              if(desktop)throw 'runtime_error: '+code;
              throw Object.assign(Error(code),{status:409});
            }
            run={...fixture,definition:args.definition,requirement:args.requirement};
            return run;
          }
          return [];
        };
        if(desktop)__TAURI_INTERNALS__.invoke=invoke;
        else window.lingerMobileApi=async (_url,args)=>{
          if(args)return invoke('workflow_'+args.action,args);
          return {catalog:await invoke('workflow_catalog'),templates:await invoke('workflow_list'),runs:await invoke('workflow_runs')};
        };
        await lingerWorkflows.open({skipTemplatePicker:true});
      },{desktop,scenario,catalog:hostCatalog,template,fixture:run(template)});
      const click=selector=>page.$eval(selector,n=>n.click());
      if(scenario==='new'||scenario==='legacy'){
        await click('.wf-new-template');
        await click('.wf-template-use');
        const expected=scenario==='new'?'silent':'desktop';
        assert.equal(await page.evaluate(()=>lingerWorkflows.state.definition.steps[0].target.transport),expected);
        await page.$$eval('.wf-body button',nodes=>nodes.find(n=>n.textContent==='＋ 添加步骤').click());
        assert.equal(await page.evaluate(()=>lingerWorkflows.state.definition.steps.at(-1).target.transport),expected);
        if(scenario==='legacy')continue;
        await click('[data-step-id="review"] .wf-client-field button');
        await click('.wf-client-option[data-engine="chatgpt"]');
        await page.waitForFunction(()=>!document.querySelector('.wf-client-picker'));
        assert.equal(await page.evaluate(()=>lingerWorkflows.state.definition.steps[2].target.transport),'silent');
      }else if(!desktop)await click('.wf-phone-list .wf-nav-item');
      await page.evaluate(()=>{
        for(const [selector,value] of [['.wf-brief textarea','保留这次任务'],['[name=taskTitle]','启动检查']]){
          const input=document.querySelector(selector);input.value=value;input.dispatchEvent(new Event('input',{bubbles:true}));
        }
      });
      const start=async count=>{
        await click('.wf-start');
        await page.waitForFunction(n=>!lingerWorkflows.state.busy&&__workflowStarts.length===n,{},count);
      };
      await start(1);
      if(scenario!=='new'){
        const message=await page.$eval('.wf-notice',n=>n.textContent);
        assert.match(message,/第 3 步.*9334.*静默/);
        assert.doesNotMatch(message,/workflow_chatgpt_debug_port_unavailable/);
        assert.equal(await page.evaluate(()=>document.activeElement.closest('.wf-step')?.dataset.stepId),'review');
        assert.equal(await page.evaluate(()=>document.activeElement.offsetHeight>0),true);
        assert.equal(await page.$eval('.wf-brief textarea',n=>n.value),'保留这次任务');
        assert.equal(await page.$eval('[name=taskTitle]',n=>n.value),'启动检查');
        if(scenario==='bound'){
          assert.equal(await page.evaluate(()=>lingerWorkflows.state.definition.steps[2].target.sessionId),'chatgpt-fixed');
          assert.equal(await page.$('[data-step-id="review"] .wf-transport'),null);
          await click('[data-step-id="review"] [aria-label^="会话："]');
          await page.waitForSelector('.wf-menu .wf-option');
          await click('.wf-menu .wf-option');
        }else{
          assert.equal(await page.evaluate(()=>lingerWorkflows.state.definition.steps[2].target.model),'fixture-model');
          await click('[data-step-id="review"] [data-transport="silent"]');
        }
        assert.equal(await page.evaluate(()=>__workflowStarts.length),1,'changing the draft must not run it');
        assert.equal(await page.$eval('.wf-notice',n=>n.hidden),true);
        await start(2);
      }
      assert.equal(await page.evaluate(()=>lingerWorkflows.state.mode),'run');
      const launched=await page.evaluate(()=>__workflowStarts.at(-1));
      assert.equal(launched.definition.steps[1].target.engine,'antigravity');
      assert.equal(launched.definition.steps[2].target.transport,'silent');
      assert.ok(!launched.definition.steps[2].target.sessionId);
      if(scenario!=='new')assert.equal(launched.definition.steps[0].target.sessionId,'chatgpt-silent');
      assert.equal(launched.requirement,'保留这次任务');
      assert.equal(launched.taskTitle,'启动检查');
    }finally{await page.close();}
  }
}

async function checkWorkflowStaleSessionTransport(browser,origin){
  for(const desktop of [true,false]){
    const page=await browser.newPage();
    page.setDefaultTimeout(6500);
    try{
      await page.setViewport({width:desktop?950:320,height:720,isMobile:!desktop});
      await page.goto(origin+(desktop?'/desktop':'/phone?k=fixture-token'));
      await page.evaluate(async ({desktop,catalog,template,fixture})=>{
        const session='chatgpt-explicit-silent';
        const edited=structuredClone(template);
        Object.assign(edited.steps[0].target,{sessionId:session,transport:'silent'});
        window.__transportWrites=[];
        window.__transportOnHost='desktop';
        const invoke=async (command,args)=>{
          if(command==='workflow_catalog')return {...catalog,templates:[]};
          if(command==='workflow_list')return [structuredClone(edited)];
          if(command==='workflow_runs')return [];
          if(command==='workflow_sessions')return [{id:session,chatgptTransport:__transportOnHost}];
          if(command==='workflow_save'||command==='workflow_start'){
            __transportWrites.push([command,args.definition.steps[0].target.transport]);
            if(command==='workflow_save')return {...args.definition,revision:args.definition.revision+1};
            return {...fixture,definition:args.definition};
          }
          return [];
        };
        if(desktop)__TAURI_INTERNALS__.invoke=invoke;
        else window.lingerMobileApi=async (_url,args)=>{
          if(args)return invoke('workflow_'+args.action,args);
          return {catalog:await invoke('workflow_catalog'),templates:await invoke('workflow_list'),runs:[]};
        };
        await lingerWorkflows.open({skipTemplatePicker:true});
      },{desktop,catalog:hostCatalog,template,fixture:run(template)});
      if(!desktop)await page.$eval('.wf-phone-list .wf-nav-item',node=>node.click());
      await page.$eval('.wf-brief textarea',n=>{
        n.value='保持已选静默通道';
        n.dispatchEvent(new Event('input',{bubbles:true}));
      });
      const perform=async label=>{
        await page.$$eval('button',(nodes,label)=>nodes.find(n=>n.textContent===label).click(),label);
        await page.waitForFunction(()=>!lingerWorkflows.state.busy);
      };
      for(const label of ['保存模板','开始运行']){
        await perform(label);
        assert.deepEqual(await page.evaluate(()=>__transportWrites),[],'preflight must not write when a chosen channel changed');
        assert.match(await page.evaluate(()=>lingerWorkflows.state.error),/运行通道已变化/);
        assert.equal(await page.evaluate(()=>lingerWorkflows.state.definition.steps[0].target.transport),'silent','preflight must not rewrite the draft');
      }
      await page.evaluate(()=>{__transportOnHost='silent';});
      await perform('开始运行');
      assert.deepEqual(await page.evaluate(()=>__transportWrites),[['workflow_start','silent']]);
      assert.equal(await page.$eval('.wf-run-task-name',n=>n.textContent),'开发功能');
    }finally{await page.close();}
  }
}

async function checkWorkflowConfirmedRunWrites(browser,origin,{deadline=false,overlap=false}={}){
  for(const desktop of [true,false]){
    const page=await browser.newPage();
    page.setDefaultTimeout(6500);
    try{
      await page.setViewport({width:desktop?950:320,height:720,isMobile:!desktop});
      await page.goto(origin+(desktop?'/desktop':'/phone?k=fixture-token'));
      await page.evaluate(async ({desktop,catalog,template,fixture,deadline,overlap})=>{
        window.__ackWrites=[];
        window.__runOverviewOffline=false;
        let admitted;
        if(deadline){
          const timer=window.setTimeout;
          window.setTimeout=(callback,delay,...args)=>{
            if(delay===30000&&admitted&&__ackWrites.length===1){
              window.__expireRunControl=()=>callback(...args);
              return timer(callback,60000,...args);
            }
            return timer(callback,delay,...args);
          };
        }
        const invoke=async (command,args,options)=>{
          if(command==='workflow_catalog')return {...catalog,templates:[]};
          if(command==='workflow_list')return [structuredClone(template)];
          if(command==='workflow_runs'){
            if(overlap&&window.__holdNewerRunOverview){
              window.__holdNewerRunOverview=false;
              return new Promise(resolve=>window.__finishNewerRunOverview=()=>{
                admitted={...admitted,revision:3,status:'running'};
                resolve([structuredClone(admitted)]);
              });
            }
            if(__runOverviewOffline==='stall')return new Promise(()=>{});
            if(__runOverviewOffline)throw Error('fixture overview offline after acknowledged operation');
            if(window.__staleRunOverview)return [{...admitted,revision:2,status:"paused"}];
            return admitted?[structuredClone(admitted)]:[];
          }
          if(command==='workflow_start'){
            __ackWrites.push(['start',args.requestId]);
            admitted={...fixture,definition:args.definition,requirement:args.requirement};
            __runOverviewOffline=!deadline&&!overlap;
            return structuredClone(admitted);
          }
          if(command==='workflow_control'){
            __ackWrites.push([args.action,args.revision]);
            admitted={...admitted,revision:admitted.revision+1,status:args.action==='resume'?'running':'paused'};
            if((deadline||overlap)&&args.action==='pause'){
              const captured=structuredClone(admitted);
              options?.signal?.addEventListener('abort',()=>{window.__controlTransportAborted=true;},{once:true});
              return new Promise(resolve=>window.__finishOldPause=()=>resolve(captured));
            }
            __runOverviewOffline=deadline?false:'stall';
            return structuredClone(admitted);
          }
          return [];
        };
        if(desktop)__TAURI_INTERNALS__.invoke=invoke;
        else window.lingerMobileApi=async (_url,args,options)=>{
          if(args)return invoke('workflow_'+(args.action==='start'?'start':'control'),args,options);
          return {catalog:await invoke('workflow_catalog'),templates:await invoke('workflow_list'),runs:await invoke('workflow_runs')};
        };
        await lingerWorkflows.open({skipTemplatePicker:true});
      },{desktop,catalog:hostCatalog,template,fixture:run(template),deadline,overlap});
      if(!desktop)await page.$eval('.wf-phone-list .wf-nav-item',node=>node.click());
      await page.$eval('.wf-brief textarea',n=>{
        n.value='确认已启动的运行';
        n.dispatchEvent(new Event('input',{bubbles:true}));
      });
      await page.$eval('.wf-start',node=>node.click());
      await page.waitForFunction(()=>!lingerWorkflows.state.busy&&lingerWorkflows.state.run?.status==='running');
      assert.equal(await page.evaluate(()=>lingerWorkflows.state.error),'','a separately failed overview must not report an acknowledged start as a failure');
      assert.equal(await page.evaluate(()=>lingerWorkflows.state.runs[0]?.status),'running','the acknowledged run is immediately available in history');
      if(overlap){
        await page.evaluate(()=>{
          window.__holdNewerRunOverview=true;
          window.__newerRunRead=lingerWorkflows.refresh(true,{background:true});
        });
        await page.waitForFunction(()=>typeof __finishNewerRunOverview==='function');
      }
      await page.$$eval('.wf-run-page button',nodes=>nodes.find(n=>n.textContent==='暂停').click());
      if(overlap){
        await page.waitForFunction(()=>typeof __finishOldPause==='function');
        await page.evaluate(async()=>{
          __finishNewerRunOverview();
          await __newerRunRead;
          __runOverviewOffline=true;
          __finishOldPause();
        });
        await page.waitForFunction(()=>!lingerWorkflows.state.busy);
        assert.equal(await page.evaluate(()=>lingerWorkflows.state.run.revision),3,'a lower-revision action receipt cannot roll back a newer overview');
        assert.equal(await page.evaluate(()=>lingerWorkflows.state.runs[0].revision),3);
        assert.equal(await page.$eval('.wf-run-page',n=>n.dataset.status),'running');
        assert.deepEqual(await page.evaluate(()=>__ackWrites.slice(1)),[['pause',1]]);
        await page.evaluate(async()=>{
          __runOverviewOffline=false;
          window.__staleRunOverview=true;
          await lingerWorkflows.refresh();
        });
        assert.equal(await page.evaluate(()=>lingerWorkflows.state.run.revision),3,'a stale overview cannot roll back the newer confirmed run');
        assert.equal(await page.evaluate(()=>lingerWorkflows.state.runs[0].revision),3);

        continue;
      }
      if(deadline){
        await page.waitForFunction(()=>typeof __finishOldPause==='function');
        assert.equal(await page.evaluate(()=>typeof __expireRunControl),'function','workflow control acknowledgement has a deadline');
        await page.evaluate(()=>__expireRunControl());
        await page.waitForFunction(()=>!lingerWorkflows.state.busy&&lingerWorkflows.state.run?.status==='paused');
        assert.match(await page.evaluate(()=>lingerWorkflows.state.error),/操作结果尚未确认/);
        if(!desktop)assert.equal(await page.evaluate(()=>__controlTransportAborted),true);
        await page.$$eval('.wf-run-page button',nodes=>nodes.find(n=>n.textContent==='继续').click());
        await page.waitForFunction(()=>!lingerWorkflows.state.busy&&lingerWorkflows.state.run?.revision===3);
        await page.evaluate(async()=>{__finishOldPause();await new Promise(resolve=>setTimeout(resolve,0));});
        assert.equal(await page.evaluate(()=>lingerWorkflows.state.run.status),'running','expired Pause receipt cannot overwrite later Continue');
        assert.deepEqual(await page.evaluate(()=>__ackWrites.slice(1)),[['pause',1],['resume',2]]);
        continue;
      }
      await page.waitForFunction(()=>!lingerWorkflows.state.busy&&lingerWorkflows.state.run?.status==='paused');
      assert.equal(await page.evaluate(()=>lingerWorkflows.state.error),'','a stalled overview must not keep acknowledged pause pending');
      assert.equal(await page.evaluate(()=>lingerWorkflows.state.runs[0]?.status),'paused');
      assert.equal(await page.$$eval('.wf-run-page button',nodes=>nodes.some(n=>n.textContent==='继续'&&!n.disabled)),true);
      const writes=await page.evaluate(()=>__ackWrites);
      assert.equal(writes.length,2);
      assert.equal(writes[0][0],'start');
      assert.deepEqual(writes[1],['pause',1]);
    }finally{await page.close();}
  }
}

async function checkWorkflowOpenRunRevision(browser,origin,{deadline=false}={}){
  for(const desktop of [true,false]){
    const page=await browser.newPage();
    page.setDefaultTimeout(6500);
    try{
      await page.setViewport({width:desktop?950:320,height:720,isMobile:!desktop});
      await page.goto(origin+(desktop?'/desktop':'/phone?k=fixture-token'));
      await page.evaluate(async ({desktop,catalog,template,fixture,deadline})=>{
        let authoritative={...fixture,revision:2,status:'paused'};
        window.__showNewerWorkflowOverview=false;
        window.__openRunControls=[];
        let exactReads=0;
        const invoke=async (command,args,options)=>{
          if(command==='workflow_catalog')return {...catalog,templates:[]};
          if(command==='workflow_list')return [template];
          if(command==='workflow_runs')return __showNewerWorkflowOverview?[structuredClone(authoritative)]:[];
          if(command==='workflow_get_run'){
            if(++exactReads>1)return structuredClone(authoritative);
            options?.signal?.addEventListener('abort',()=>{window.__runDetailAborted=true;},{once:true});
            return new Promise(resolve=>{window.__finishOlderRun=()=>resolve(structuredClone(fixture));});
          }
          if(command==='workflow_control'){
            __openRunControls.push([args.action,args.revision]);
            if(args.action!=='resume'||args.revision!==authoritative.revision)throw Error('workflow_revision_conflict');
            authoritative={...authoritative,revision:3,status:'running'};
            return structuredClone(authoritative);
          }
          return [];
        };
        if(desktop)__TAURI_INTERNALS__.invoke=invoke;
        else window.lingerMobileApi=async (_url,args,options)=>{
          if(args?.action==='get')return {run:await invoke('workflow_get_run',args,options)};
          if(args)return invoke('workflow_control',args);
          return {catalog:await invoke('workflow_catalog'),templates:[template],runs:await invoke('workflow_runs')};
        };
        await lingerWorkflows.open({skipTemplatePicker:true});
        if(deadline){
          const timer=window.setTimeout;
          window.setTimeout=(callback,delay,...args)=>{
            if(delay===15000&&!exactReads){
              window.__expireRunDetail=()=>callback(...args);
              return timer(callback,60000,...args);
            }
            return timer(callback,delay,...args);
          };
        }
        window.__openingWorkflow=lingerWorkflows.openRun(fixture.id,{fromConversation:true});
      },{desktop,catalog:hostCatalog,template,fixture:run(template),deadline});
      await page.waitForFunction(()=>typeof __finishOlderRun==='function');
      if(deadline){
        assert.equal(await page.evaluate(()=>typeof __expireRunDetail),'function','the exact workflow detail read has a deadline');
        await page.evaluate(async()=>{__expireRunDetail();await __openingWorkflow;});
        assert.match(await page.evaluate(()=>lingerWorkflows.state.error),/运行详情超时/);
        assert.equal(await page.$eval('[data-wf-refresh]',n=>n.getAttribute('aria-disabled')),'false');
        if(!desktop)assert.equal(await page.evaluate(()=>__runDetailAborted),true);
        await page.evaluate(()=>lingerWorkflows.openRun('run-ui',{fromConversation:true}));
        await page.waitForSelector('.wf-run-page[data-status="paused"][data-revision="2"]');
        await page.evaluate(async()=>{__finishOlderRun();await new Promise(resolve=>setTimeout(resolve,0));});
        assert.equal(await page.evaluate(()=>lingerWorkflows.state.run.revision),2,'timed out exact lookup does not replace successful retry');
        continue;
      }
      await page.evaluate(async()=>{
        __showNewerWorkflowOverview=true;
        await lingerWorkflows.refresh();
        __finishOlderRun();
        await __openingWorkflow;
      });
      assert.equal(await page.$eval('.wf-run-page',node=>node.dataset.status),'paused',
        'a late exact read must not replace a newer known run revision');
      assert.equal(await page.evaluate(()=>lingerWorkflows.state.run.revision),2);
      await page.$$eval('.wf-run-page button',nodes=>nodes.find(n=>n.textContent==='继续').click());
      await page.waitForSelector('.wf-run-page[data-status="running"][data-revision="3"]');
      assert.deepEqual(await page.evaluate(()=>__openRunControls),[['resume',2]]);
    }finally{await page.close();}
  }
}

async function checkWorkflowOverviewDeadline(browser,origin){
  for(const desktop of [true,false]){
    const page=await browser.newPage();
    page.setDefaultTimeout(6500);
    try{
      await page.setViewport({width:desktop?950:320,height:720,isMobile:!desktop});
      await page.goto(origin+(desktop?'/desktop':'/phone?k=fixture-token'));
      await page.evaluate(async ({desktop,catalog,template,fixture})=>{
        let authoritative;
        window.__overviewReadsAfterStart=0;
        window.__overviewWasAborted=false;
        window.__advanceWorkflowAfterStart=()=>{authoritative={...authoritative,revision:2,status:'paused'};};
        const timer=window.setTimeout,repeat=window.setInterval;
        window.setTimeout=(callback,delay,...args)=>{
          if(delay===15000&&authoritative&&!__overviewReadsAfterStart){
            window.__expireWorkflowOverview=()=>callback(...args);
            return timer(callback,60000,...args);
          }
          return timer(callback,delay,...args);
        };
        window.setInterval=(callback,delay,...args)=>{
          if(delay===2000)window.__workflowPhonePoll=()=>callback(...args);
          return repeat(callback,delay,...args);
        };
        const invoke=async (command,args,options)=>{
          if(command==='workflow_catalog')return {...catalog,templates:[]};
          if(command==='workflow_list')return [structuredClone(template)];
          if(command==='workflow_runs'){
            if(!authoritative)return [];
            __overviewReadsAfterStart++;
            const captured=structuredClone(authoritative);
            if(__overviewReadsAfterStart===1){
              options?.signal?.addEventListener('abort',()=>{__overviewWasAborted=true;},{once:true});
              return new Promise(resolve=>window.__finishTimedOutOverview=()=>resolve([captured]));
            }
            return [captured];
          }
          if(command==='workflow_start'){
            authoritative={...fixture,definition:args.definition,requirement:args.requirement};
            return structuredClone(authoritative);
          }
          return [];
        };
        if(desktop)__TAURI_INTERNALS__.invoke=invoke;
        else window.lingerMobileApi=async (_url,args,options)=>{
          if(args?.action==='get'&&args.runId===authoritative?.id)return {run:structuredClone(authoritative)};
          if(args)return invoke('workflow_'+args.action,args,options);
          return {catalog:await invoke('workflow_catalog'),templates:await invoke('workflow_list'),runs:await invoke('workflow_runs',undefined,options)};
        };
        await lingerWorkflows.open({skipTemplatePicker:true});
      },{desktop,catalog:hostCatalog,template,fixture:run(template)});
      if(!desktop)await page.$eval('.wf-phone-list .wf-nav-item',node=>node.click());
      await page.$eval('.wf-brief textarea',n=>{
        n.value='在同步超时后恢复';
        n.dispatchEvent(new Event('input',{bubbles:true}));
      });
      await page.$eval('.wf-start',node=>node.click());
      await page.waitForFunction(()=>!lingerWorkflows.state.busy&&typeof __finishTimedOutOverview==='function');
      assert.equal(await page.evaluate(()=>typeof __expireWorkflowOverview),'function','the background workflow read has a deadline');
      await page.evaluate(desktop=>{
        __advanceWorkflowAfterStart();
        if(desktop)__workflowEvent();else __workflowPhonePoll();
      },desktop);
      assert.equal(await page.evaluate(()=>__overviewReadsAfterStart),1,'overlapping refresh work is initially coalesced');
      await page.evaluate(async desktop=>{
        __expireWorkflowOverview();
        await new Promise(resolve=>setTimeout(resolve,0));
        if(!desktop)__workflowPhonePoll();
      },desktop);
      await page.waitForSelector('.wf-run-page[data-status="paused"][data-revision="2"]');
      if(!desktop){
        assert.equal(await page.evaluate(()=>__overviewWasAborted),true,'mobile transport receives abort');
        assert.equal(await page.evaluate(()=>__overviewReadsAfterStart),1,'recovery uses the selected run without retrying the entire history');
      }
      await page.evaluate(async()=>{
        __finishTimedOutOverview();
        await new Promise(resolve=>setTimeout(resolve,0));
      });
      assert.equal(await page.evaluate(()=>lingerWorkflows.state.run.revision),2,'late timed-out overview cannot revert the run');
      assert.equal(await page.evaluate(()=>lingerWorkflows.state.error),'','post-write background sync never changes confirmed write feedback');
    }finally{await page.close();}
  }
}

async function checkPhoneOpenRunWithFailedOverviewAndSummary(browser,origin){
  const page=await browser.newPage();
  page.setDefaultTimeout(6500);
  const unhandled=[];
  page.on('pageerror',err=>unhandled.push(String(err)));
  try{
    await page.setViewport({width:390,height:844,isMobile:true});
    await page.goto(origin+'/phone?k=fixture-token');
    await page.evaluate(({catalog,template,fixture})=>{
      const summaryOf=r=>({
        id:r.id,revision:r.revision,summary:true,
        definition:{name:r.definition.name,steps:r.definition.steps.map(s=>({id:s.id,name:s.name,role:s.role,target:{engine:s.target.engine}}))},
        status:r.status,currentStep:r.currentStep,requirement:r.requirement,taskTitle:r.taskTitle||'任务标题',
        sessions:r.sessions||{},attempts:(r.attempts||[]).slice(-1).map(a=>({
          dispatchId:a.dispatchId||'d-1',stepIndex:a.stepIndex,turnId:a.turnId||null,
          sessionId:a.sessionId||'s-1',status:a.status,outbox:a.outbox||'accepted',artifactId:a.artifactId||null,
        })),
        reviewFollowupClosed:false,reason:r.reason||null,createdAt:r.createdAt||1,updatedAt:r.updatedAt||1,
      });
      window.__fullFixture={...fixture,revision:2,status:'paused',taskTitle:'详情任务',
        attempts:[{dispatchId:'d-1',stepIndex:0,status:'running',outbox:'accepted',prompt:'full prompt'}],
        artifacts:[{id:'art-1',stepId:'plan',dispatchId:'d-1',body:'完整计划正文'}]};
      window.__failOverview=true;
      window.__apiCalls=[];
      window.__getRunCalls=0;
      window.lingerMobileApi=async (url,body)=>{
        window.__apiCalls.push({url,action:body?.action||null,view:body?.view});
        if(body?.action==='get'){
          window.__getRunCalls++;
          return {run:structuredClone(window.__fullFixture)};
        }
        if(url==='/api/workflows?view=runs-summary'){
          if(window.__failOverview)throw Error('overview timeout');
          return {runs:[summaryOf(window.__fullFixture)]};
        }
        if(url==='/api/workflows?view=summary'){
          if(window.__failOverview)throw Error('overview timeout');
          return {catalog:{...catalog,templates:[]},templates:[structuredClone(template)],runs:[summaryOf(window.__fullFixture)]};
        }
        throw Error('unexpected mobile call: '+url+' '+JSON.stringify(body));
      };
    },{catalog:hostCatalog,template,fixture:run(template)});
    await page.evaluate(id=>lingerWorkflows.openRun(id,{fromConversation:true}),'run-ui');
    await page.waitForSelector('.wf-run-page[data-revision="2"]');
    assert.equal(await page.$eval('.wf-toolbar h1',n=>n.textContent),'运行详情');
    assert.equal(await page.$eval('.wf-notice',n=>n.hidden),false,'failed overview notice stays visible when detail loads');
    assert.match(await page.$eval('.wf-notice',n=>n.textContent),/overview timeout/);
    assert.equal(await page.evaluate(()=>lingerWorkflows.state.run.artifacts.length),1,'full run detail renders without catalog');
    assert.equal(await page.evaluate(()=>__apiCalls[0].url),'/api/workflows?view=summary','cold phone open uses summary overview');
    assert.equal(await page.evaluate(()=>__apiCalls.find(call=>call.action==='get').view),'detail','phone asks for details without events or diff');
    // Retry while overview still fails: error remains visible with no unhandled rejection.
    await page.click('[data-wf-refresh]');
    await page.waitForFunction(()=>!lingerWorkflows.state.loading);
    assert.equal(await page.$eval('.wf-notice',n=>n.hidden),false);
    assert.ok(await page.$('.wf-run-page[data-revision="2"]'),'detail stays visible across failed retry');
    // Succeed with summary overview: catalog loads, notice clears, full run is preserved.
    await page.evaluate(()=>{window.__failOverview=false;});
    await page.click('[data-wf-refresh]');
    await page.waitForFunction(()=>!lingerWorkflows.state.loading&&!!lingerWorkflows.state.catalog);
    assert.equal(await page.$eval('.wf-notice',n=>n.hidden),true,'successful retry clears notice');
    assert.equal(await page.evaluate(()=>!lingerWorkflows.state.run.summary&&lingerWorkflows.state.run.artifacts.length===1),true);
    // Background poll with unchanged summary skips get_run.
    const callsBeforePoll=await page.evaluate(()=>__getRunCalls);
    await page.evaluate(()=>lingerWorkflows.refresh(true,{background:true}));
    assert.equal(await page.evaluate(()=>__apiCalls.at(-1).url),'/api/workflows?view=runs-summary');
    assert.equal(await page.evaluate(()=>__getRunCalls),callsBeforePoll,'unchanged summary poll skips full detail fetch');
    await page.click('[data-wf-refresh]');
    await page.waitForFunction(()=>!lingerWorkflows.state.loading);
    assert.equal(await page.evaluate(()=>__getRunCalls),callsBeforePoll,'manual refresh also trusts an unchanged summary');
    // Background poll with newer revision fetches full detail.
    await page.evaluate(()=>{window.__fullFixture={...window.__fullFixture,revision:3,status:'running'};});
    await page.evaluate(()=>lingerWorkflows.refresh(true,{background:true}));
    await page.waitForSelector('.wf-run-page[data-revision="3"][data-status="running"]');
    assert.equal(await page.evaluate(()=>__getRunCalls),callsBeforePoll+1,'advanced summary revision fetches full detail');
    // Opening a summary row from the phone list fetches full detail before rendering.
    await page.evaluate(()=>{lingerWorkflows.state.run=null;lingerWorkflows.state.mode='edit';lingerWorkflows.state.phoneScreen='list';lingerWorkflows.state.phoneTab='runs';lingerWorkflows.close();return lingerWorkflows.open({skipTemplatePicker:true});});
    await page.waitForSelector('.wf-phone-list .wf-nav-item');
    const callsBeforeClick=await page.evaluate(()=>__getRunCalls);
    await page.click('.wf-phone-list .wf-nav-item');
    await page.waitForSelector('.wf-run-page[data-revision="3"]');
    assert.equal(await page.evaluate(()=>__getRunCalls),callsBeforeClick+1);
    assert.equal(await page.evaluate(()=>!lingerWorkflows.state.run.summary&&lingerWorkflows.state.run.artifacts.length===1),true);
    assert.deepEqual(unhandled,[],'no unhandled page errors');
  }finally{await page.close();}
}

async function checkPhoneRunSyncRecovery(browser,origin){
  const page=await browser.newPage();
  page.setDefaultTimeout(6500);
  const unhandled=[];
  page.on('pageerror',error=>unhandled.push(String(error)));
  try{
    await page.setViewport({width:390,height:844,isMobile:true});
    await page.goto(origin+'/phone?k=fixture-token');
    await page.evaluate(({catalog,fixture})=>{
      window.__run=fixture;
      window.__calls=[];
      window.__slow=true;
      const timeout=window.setTimeout,interval=window.setInterval;
      window.setInterval=(fn,ms,...args)=>{
        if(ms===2000){window.__poll=fn;return 0;}
        return interval(fn,ms,...args);
      };
      window.setTimeout=(fn,ms,...args)=>{
        if(ms===15000&&!window.__expireOverview){
          window.__expireOverview=fn;
          return timeout(fn,60000,...args);
        }
        return timeout(fn,ms,...args);
      };
      window.lingerMobileApi=async(url,body,options)=>{
        __calls.push(body?.action||url);
        if(body?.action==='get')return {run:structuredClone(__run)};
        if(body?.action==='pause')throw Error('fixture pause failed');
        if(body)throw Error('unexpected write');
        if(__slow){
          options.signal.addEventListener('abort',()=>{window.__aborted=true;},{once:true});
          return new Promise(resolve=>{window.__late=()=>resolve({catalog,templates:[],runs:[fixture]});});
        }
        return {catalog,templates:[],runs:[{...__run,summary:true}]};
      };
    },{catalog:{...hostCatalog,templates:[]},fixture:run(template)});
    await page.evaluate(()=>lingerWorkflows.openRun('run-ui',{fromConversation:true}));
    await page.waitForSelector('.wf-run-page[data-revision="1"]');
    await page.evaluate(()=>__expireOverview());
    await page.waitForFunction(()=>window.__aborted&&typeof __poll==='function');
    assert.match(await page.$eval('.wf-notice',n=>n.textContent),/读取工作流状态超时/);
    assert.equal(await page.$eval('.wf-run-state',n=>n.textContent),'同步中断');
    await page.evaluate(async()=>{
      __run={...__run,revision:2,currentStep:1};
      await __poll();
      __late();
    });
    assert.deepEqual(await page.evaluate(()=>__calls),['/api/workflows?view=summary','get','get'],
      'after an overview deadline, poll only the selected run, even on a cold open');
    assert.equal(await page.evaluate(()=>lingerWorkflows.state.run.revision),2,'late overview cannot undo direct recovery');
    assert.equal(await page.$eval('.wf-notice',n=>n.hidden),true,'recovery clears the refresh alert');
    assert.equal(await page.$eval('[data-wf-refresh]',n=>n.dataset.state),'idle');
    assert.equal(await page.$eval('.wf-run-page',n=>n.hasAttribute('data-sync-lost')),false);
    await page.evaluate(()=>__poll());
    assert.equal(await page.evaluate(()=>__calls.length),3,'direct reads back off between polls');
    await page.evaluate(()=>{window.__slow=false;});
    await page.click('[data-wf-refresh]');
    await page.waitForFunction(()=>!!lingerWorkflows.state.catalog&&!lingerWorkflows.state.loading);
    await page.click('[data-wf-focus="run-toggle"]');
    await page.waitForFunction(()=>lingerWorkflows.state.error==='fixture pause failed');
    await page.evaluate(()=>__poll());
    assert.equal(await page.evaluate(()=>__calls.at(-1)),'/api/workflows?view=runs-summary');
    assert.equal(await page.$eval('.wf-notice',n=>n.innerText),'fixture pause failed','polls preserve unrelated control errors');
    assert.equal(await page.evaluate(()=>__calls.filter(c=>c==='pause').length),1,'a failed control is never replayed');
    assert.deepEqual(unhandled,[]);
  }finally{await page.close();}
}

async function checkPhoneDeferredCodeDiff(browser,origin){
  const page=await browser.newPage();
  page.setDefaultTimeout(6500);
  try{
    await page.setViewport({width:390,height:844,isMobile:true});
    await page.goto(origin+'/phone?k=fixture-token');
    await page.evaluate(async({catalog,fixture})=>{
      const run={...fixture,codeSnapshotId:'accepted',codeDiffDeferred:true,
        verification:{status:'passed',snapshotId:'accepted'}};
      window.__diffRequests=[];
      window.lingerMobileApi=async(url,body)=>{
        if(!body)return {catalog,templates:[],runs:[{...run,summary:true}]};
        if(body.action==='get'&&body.view==='detail')return {run};
        if(body.action==='get'&&body.view==='code-diff'){
          __diffRequests.push(body);
          if(__diffRequests.length===1)throw Error('offline');
          if(__diffRequests.length===2)return {runId:run.id,snapshotId:'other',codeDiff:'wrong diff'};
          return {runId:run.id,snapshotId:'accepted',codeDiff:'+<img src=x>'};
        }
        throw Error('unexpected '+JSON.stringify(body));
      };
      await lingerWorkflows.openRun(run.id,{fromConversation:true});
    },{catalog:{...hostCatalog,templates:[]},fixture:run(template)});
    const diff='.wf-verification-report > section:first-of-type';
    const open=async()=>{
      await page.$$eval('.wf-run-page button',buttons=>buttons.find(n=>n.textContent==='查看代码差异与验证').click());
      await page.waitForSelector(diff+' summary',{visible:true});
    };
    await open();
    assert.equal(await page.evaluate(()=>__diffRequests.length),0,'opening verification alone never loads the diff');
    await page.click(diff+' summary');
    await page.waitForSelector(diff+' button',{visible:true});
    assert.deepEqual(await page.evaluate(()=>__diffRequests[0]),{action:'get',view:'code-diff',runId:'run-ui',snapshotId:'accepted'});
    await page.click(diff+' button');
    await page.waitForFunction(selector=>document.querySelector(selector)?.innerText.includes('评审快照已更新'),{},diff);
    assert.equal(await page.$(diff+' code'),null,'an unrelated snapshot must not render');
    await page.keyboard.press('Escape');
    await page.waitForSelector(diff,{hidden:true});
    await open();
    await page.click(diff+' summary');
    await page.waitForSelector(diff+' code.language-diff');
    assert.equal(await page.$eval(diff+' code',n=>n.textContent),'+<img src=x>');
    assert.equal(await page.$(diff+' img'),null);
    assert.equal(await page.evaluate(()=>lingerWorkflows.state.error),'','diff failures stay local to the reader');
  }finally{await page.close();}
}

async function checkWorkflowScopedExport(browser,origin,{deadline=false}={}){
  for(const desktop of [true,false]){
    const page=await browser.newPage();
    page.setDefaultTimeout(6500);
    try{
      await page.setViewport({width:desktop?950:320,height:720,isMobile:!desktop});
      await page.goto(origin+(desktop?'/desktop':'/phone?k=fixture-token'));
      await page.evaluate(async ({desktop,catalog,template,fixture,deadline})=>{
        window.__exportRun=fixture;
        window.__heldRunExports=[];
        window.__workflowDownloads=[];
        window.__exportWasAborted=false;
        if(deadline){
          const nativeTimer=window.setTimeout;
          window.setTimeout=(callback,delay,...args)=>{
            if(delay===30000&&!__heldRunExports.length){
              window.__expireRunExport=()=>callback(...args);
              return nativeTimer(callback,60000,...args);
            }
            return nativeTimer(callback,delay,...args);
          };
        }
        const click=HTMLAnchorElement.prototype.click;
        HTMLAnchorElement.prototype.click=function(){
          if(this.download)__workflowDownloads.push(this.download);
          else click.call(this);
        };
        const invoke=async (command,args,options)=>{
          if(command==='workflow_catalog')return {...catalog,templates:[]};
          if(command==='workflow_list')return [template];
          if(command==='workflow_runs')return [structuredClone(__exportRun)];
          if(command==='workflow_get_run')return structuredClone(__exportRun);
          if(command==='workflow_export'){
            options?.signal?.addEventListener('abort',()=>{__exportWasAborted=true;},{once:true});
            const captured=structuredClone(__exportRun);
            return new Promise(resolve=>__heldRunExports.push({id:args.runId,resolve:id=>resolve({run:id?{...captured,id}:captured,events:[]})}));
          }
          return [];
        };
        if(desktop)__TAURI_INTERNALS__.invoke=invoke;
        else window.lingerMobileApi=async (_url,args,options)=>{
          if(args?.action==='get')return {run:await invoke('workflow_get_run',args)};
          if(args?.action==='export')return invoke('workflow_export',args,options);
          return {catalog:await invoke('workflow_catalog'),templates:[template],runs:await invoke('workflow_runs')};
        };
        await lingerWorkflows.openRun(fixture.id);
      },{desktop,catalog:hostCatalog,template,fixture:run(template),deadline});
      const selector='.wf-run-page';
      const press=()=>page.$$eval(selector+' button',nodes=>nodes.find(n=>n.textContent==='导出记录').click());
      await page.waitForSelector(selector);
      await press();
      await page.waitForFunction(()=>__heldRunExports.length===1);
      if(deadline){
        assert.equal(await page.evaluate(()=>typeof __expireRunExport),'function','a hanging workflow export must have a deadline');
        await page.evaluate(()=>__expireRunExport());
        await page.waitForFunction(()=>lingerWorkflows.state.error.includes('导出超时'));
        const enabled=await page.$$eval(selector+' button',nodes=>nodes.find(n=>n.textContent==='导出记录').getAttribute('aria-disabled'));
        assert.equal(enabled,null,'timed out export re-enables the same button');
        if(!desktop)assert.equal(await page.evaluate(()=>__exportWasAborted),true,'phone export gets an abort signal');
        await press();
        await page.waitForFunction(()=>__heldRunExports.length===2);
        await page.evaluate(()=>__heldRunExports[1].resolve());
        await page.waitForFunction(()=>__workflowDownloads.length===1);
        await page.evaluate(async()=>{
          __heldRunExports[0].resolve();
          await new Promise(resolve=>setTimeout(resolve,0));
        });
        assert.deepEqual(await page.evaluate(()=>__workflowDownloads),['run-ui.json'],'the old timed-out result does not download after retry');
        assert.equal(await page.evaluate(()=>lingerWorkflows.state.error),'','successful retry clears the timeout alert');
        continue;
      }
      await page.evaluate(async()=>{
        __exportRun={...__exportRun,revision:2};
        await lingerWorkflows.refresh();
      });
      await press();
      assert.equal(await page.evaluate(()=>__heldRunExports.length),1,'rerendered record export is still pending and cannot be duplicated');
      await page.evaluate(()=>__heldRunExports[0].resolve());
      await page.waitForFunction(()=>__workflowDownloads.length===1);
      await press();
      await page.waitForFunction(()=>__heldRunExports.length===2);
      await page.$eval('[data-wf-close]',n=>n.click());
      await page.waitForSelector('#linger-workflows',{hidden:true});
      await page.evaluate(async()=>{
        __heldRunExports[1].resolve();
        await new Promise(resolve=>setTimeout(resolve,0));
      });
      assert.deepEqual(await page.evaluate(()=>__workflowDownloads),['run-ui.json'],
        'closing the original drawer prevents a late old record download');
      if(!desktop)await page.waitForFunction(()=>!lingerWorkflows.handlesHistory);
      await page.evaluate(()=>lingerWorkflows.openRun(__exportRun.id));
      await page.waitForSelector(selector);
      await press();
      await page.waitForFunction(()=>__heldRunExports.length===3);
      await page.evaluate(()=>__heldRunExports[2].resolve('wrong-run'));
      await page.waitForFunction(()=>lingerWorkflows.state.error.includes('不匹配'));
      assert.deepEqual(await page.evaluate(()=>__workflowDownloads),['run-ui.json'],'a different run record cannot be downloaded as the requested one');
    }finally{await page.close();}
  }
}

async function checkWorkflowHandoffScope(browser,origin){
  for(const desktop of [true,false]){
    const page=await browser.newPage();
    page.setDefaultTimeout(6500);
    try{
      await page.setViewport({width:desktop?950:320,height:720,isMobile:!desktop});
      await page.goto(origin+(desktop?'/desktop':'/phone?k=fixture-token'));
      await page.evaluate(async ({desktop,catalog,template,fixture})=>{
        window.__handoffRun={...fixture,status:'stopped',writerCheck:'confirmed'};
        window.__preparedScopedHandoffs=[];
        window.lingerOpenListSession=id=>__preparedScopedHandoffs.push(id);
        window.lingerOpenWorkflowRepairDraft=(id,draft)=>{__preparedScopedHandoffs.push([id,draft]);return 'opened';};
        const invoke=async (command,args)=>{
          if(command==='workflow_catalog')return {...catalog,templates:[],chatRepairReview:false};
          if(command==='workflow_list')return [template];
          if(command==='workflow_runs')return [structuredClone(__handoffRun)];
          if(command==='workflow_get_run')return structuredClone(__handoffRun);
          if(command==='session_link_states')return new Promise(resolve=>{
            window.__finishScopedHandoff=()=>resolve(Object.fromEntries(args.ids.map(id=>[id,{id,status:'active'}])));
          });
          return [];
        };
        if(desktop)__TAURI_INTERNALS__.invoke=invoke;
        else window.lingerMobileApi=async (url,args)=>{
          if(url==='/api/sessions/links')return invoke('session_link_states',args);
          if(args?.action==='get')return {run:await invoke('workflow_get_run',args)};
          return {catalog:await invoke('workflow_catalog'),templates:[template],runs:await invoke('workflow_runs')};
        };
        await lingerWorkflows.openRun(fixture.id);
      },{desktop,catalog:hostCatalog,template,fixture:exhaustedFixture()});
      const action='[data-wf-focus="open-handoff-session"]';
      await page.waitForSelector(action);
      assert.equal(await page.$eval(action,n=>n.textContent),'继续修复');
      await page.$eval(action,n=>n.click());
      await page.waitForFunction(()=>typeof __finishScopedHandoff==='function');
      await page.evaluate(async()=>{
        __handoffRun={...__handoffRun,reviewFollowupClosed:true,revision:__handoffRun.revision+1};
        await lingerWorkflows.refresh();
        __finishScopedHandoff();
        await new Promise(resolve=>setTimeout(resolve,0));
      });
      assert.equal(await page.$(action),null);
      assert.deepEqual(await page.evaluate(()=>__preparedScopedHandoffs),[],'late lookup cannot prepare a draft after another client closed follow-up');
      assert.equal(await page.evaluate(()=>lingerWorkflows.state.error),'');
    }finally{await page.close();}
  }
}

async function checkWorkflowChatReceiptDeadline(browser,origin){
  for(const desktop of [true,false]){
    const page=await browser.newPage();
    page.setDefaultTimeout(6500);
    try{
      await page.setViewport({width:desktop?950:320,height:720,isMobile:!desktop});
      await page.goto(origin+(desktop?'/desktop':'/phone?k=fixture-token'));
      await page.evaluate(({desktop,fixture})=>{
        const session='review-session';
        const host=document.createElement('div');
        host.className='wf-chat-repair-host';
        document.body.append(host);
        window.lingerSessionList={isRepairChat:(repair,id)=>id===repair.reviewSessionId,pinChatAnswer:()=>{}};
        window.__chatEvidenceWrites=[];window.__chatEvidenceReads=0;
        const timer=window.setTimeout;
        window.setTimeout=(callback,delay,...args)=>{
          const key=delay===30000?'__expireEvidenceWrite':delay===15000?'__expireEvidenceRead':null;
          if(key){window[key]=()=>callback(...args);return timer(callback,60000,...args);}
          return timer(callback,delay,...args);
        };
        let receipt;
        const invoke=async (command,args,options)=>{
          if(command==='workflow_control'){
            __chatEvidenceWrites.push([args.action,args.revision,args.text]);
            if(__chatEvidenceWrites.length>1)throw TypeError('fixture connection lost before answering');
            receipt={...fixture,status:'running',revision:args.revision+1,
              userAnswers:[args.text],answerReceipts:{[args.revision]:0}};
            options?.signal?.addEventListener('abort',()=>{window.__evidenceWriteAborted=true;},{once:true});
            return new Promise(resolve=>window.__finishEvidenceWrite=()=>resolve(receipt));
          }
          if(command==='workflow_get_run'){
            __chatEvidenceReads++;
            if(__chatEvidenceReads===1)return structuredClone(receipt);
            options?.signal?.addEventListener('abort',()=>{window.__evidenceReadAborted=true;},{once:true});
            return new Promise(resolve=>window.__finishEvidenceRead=()=>resolve(receipt));
          }
          return [];
        };
        if(desktop)__TAURI_INTERNALS__.invoke=invoke;
        else window.lingerMobileApi=async (_url,args,options)=>{
          if(args?.action==='get')return {run:await invoke('workflow_get_run',args,options)};
          return invoke('workflow_control',args,options);
        };
        window.__showChatEvidence=revision=>lingerWorkflows.renderChatRepair(host,session,[{
          ...fixture,title:'待复审',status:'needs_input',
          repairChat:{stage:'review_evidence',revision,reviewId:'review-'+revision,reviewSessionId:session}
        }]);
        __showChatEvidence(1);
      },{desktop,fixture:run(template)});
      const control='.wf-review-evidence-input button';
      const fill=text=>page.$eval('.wf-review-evidence-input textarea',(n,text)=>{
        n.value=text;n.dispatchEvent(new Event('input',{bubbles:true}));
      },text);
      await fill('第一份已提交的证据');
      await page.$eval(control,n=>n.click());
      await page.waitForFunction(()=>typeof __finishEvidenceWrite==='function');
      assert.equal(await page.evaluate(()=>lingerWorkflows.prepareAccountSwitch()),false);
      assert.equal(await page.evaluate(()=>typeof __expireEvidenceWrite),'function','review evidence write has acknowledgement deadline');
      await page.evaluate(()=>__expireEvidenceWrite());
      await page.waitForFunction(()=>document.querySelector('.wf-chat-repair-feedback').textContent.includes('证据已提交'));
      assert.equal(await page.evaluate(()=>lingerWorkflows.prepareAccountSwitch()),true,'confirmed receipt releases the account gate');
      assert.deepEqual(await page.evaluate(()=>__chatEvidenceWrites),[['answer_review',1,'第一份已提交的证据']]);
      if(!desktop)assert.equal(await page.evaluate(()=>__evidenceWriteAborted),true);
      await page.evaluate(()=>__showChatEvidence(3));
      await fill('第二份未确认的证据');
      await page.$eval(control,n=>n.click());
      await page.waitForFunction(()=>typeof __finishEvidenceRead==='function');
      assert.equal(await page.evaluate(()=>typeof __expireEvidenceRead),'function','uncertain receipt lookup has a deadline');
      await page.evaluate(()=>__expireEvidenceRead());
      await page.waitForFunction(()=>document.querySelector('.wf-chat-repair-feedback').textContent.includes('fixture connection lost'));
      assert.equal(await page.$eval(control,n=>n.disabled),false);
      assert.equal(await page.$eval('.wf-review-evidence-input textarea',n=>n.value),'第二份未确认的证据');
      if(!desktop)assert.equal(await page.evaluate(()=>__evidenceReadAborted),true);
      await page.evaluate(async()=>{
        __finishEvidenceWrite();__finishEvidenceRead();await new Promise(resolve=>setTimeout(resolve,0));
      });
      assert.equal(await page.evaluate(()=>__chatEvidenceWrites.length),2,'neither timeout nor late resolution resends the evidence');
      assert.match(await page.$eval('.wf-chat-repair-feedback',n=>n.textContent),/fixture connection lost/);
    }finally{await page.close();}
  }
}

async function checkWorkflowDraftPersistence(browser,origin){
  const appJsSource=fs.readFileSync(path.join(root,'src-tauri/src/mobile/web/app.js'),'utf8');
  assert.match(appJsSource,/api\.workflowDraftScope\s*=\s*\(\)\s*=>\s*!context\.stopped\s*&&\s*!context\.frozen\s*&&\s*context\.scope\s*\?\s*context\.scope\s*:\s*null;/,'mobile API exposes stable workflowDraftScope without ephemeral epoch/generation');
  const context=await browser.createBrowserContext();
  try{
    phoneTemplates=[structuredClone(template)];
    phoneProjectPaths=['/workspaces/fixture-project'];
    const phone=await context.newPage();
    await phone.setViewport({width:390,height:844,isMobile:true});
    await phone.goto(origin+'/phone?k=fixture-token');
    await phone.click('#workflow-launch');
    await phone.waitForSelector('.wf-phone-list');
    await phone.click('.wf-new-template');
    await phone.waitForSelector('.wf-template-picker');
    await phone.click('.wf-template-use');
    await phone.waitForSelector('.wf-step');
    const fill=async(label,value)=>{
      await phone.evaluate(({label,value})=>{
        const field=[...document.querySelectorAll('.wf-field')].find(n=>n.querySelector('.wf-label')?.textContent.startsWith(label));
        for(let parent=field?.parentElement;parent&&parent!==document.body;parent=parent.parentElement){
          if(parent.tagName==='DETAILS')parent.open=true;
        }
        const input=field.querySelector('input,textarea');
        input.value=value;
        input.dispatchEvent(new Event('input',{bubbles:true}));
      },{label,value});
    };
    await fill('工作流名称','ChatGPT–Gemini');
    await fill('这次要完成的任务','排查手机端焦点和键盘位置问题');
    await fill('任务名称','工作流业务修复');
    const projectTrigger='.wf-project-field > button';
    await phone.click(projectTrigger);
    await phone.waitForSelector('.wf-menu [role="option"]');
    await phone.$$eval('.wf-menu button',buttons=>buttons.find(n=>n.textContent.includes('linger')).click());
    await phone.waitForSelector('.wf-branch-field > button');
    await phone.click('.wf-branch-field > button');
    await phone.waitForSelector('.wf-menu [role="option"]');
    await phone.$$eval('.wf-menu button',buttons=>buttons.find(n=>n.textContent==='feature/review').click());
    await phone.$$eval('.wf-step-fold',folds=>folds[0].open=true);
    await phone.click('[data-step-id="plan"] [data-wf-focus="model"]');
    await phone.waitForSelector('.wf-model-choice[data-model="phone-model"]');
    await phone.click('.wf-model-choice[data-model="phone-model"]');
    for(const choice of ['高','快速']){
      await phone.$$eval('.wf-model-chip',(buttons,choice)=>buttons.find(n=>n.textContent===choice).click(),choice);
    }
    await phone.click('.wf-model-footer .wf-primary');
    await phone.$$eval('[data-step-id="plan"] .wf-step-instructions textarea',inputs=>{
      inputs[0].closest('details').open=true;
      inputs[0].value='先定位焦点和键盘错位根因';
      inputs[0].dispatchEvent(new Event('input',{bubbles:true}));
    });
    await phone.$$eval('.wf-advanced',n=>n[0].open=true);
    await fill('验证命令','[bad json');
    await phone.evaluate(()=>window.dispatchEvent(new Event('pagehide')));
    const beforeFail=await phone.evaluate(()=>({
      name:lingerWorkflows.state.definition.name,
      workspace:lingerWorkflows.state.definition.workspace,
      branch:lingerWorkflows.state.definition.branch,
      requirement:lingerWorkflows.state.requirement,
      taskTitle:lingerWorkflows.state.taskTitle,
      invalidVerification:lingerWorkflows.state.invalidVerification,
      instruction:lingerWorkflows.state.definition.steps[0].instruction,
      target:lingerWorkflows.state.definition.steps[0].target,
    }));
    assert.equal(beforeFail.invalidVerification,'[bad json');
    await phone.reload();
    await phone.click('#workflow-launch');
    await phone.waitForSelector('.wf-draft-notice');
    assert.equal(await phone.evaluate(()=>lingerWorkflows.state.phoneScreen),'detail','reloading an unsaved draft reopens the editor');
    assert.deepEqual(await phone.evaluate(()=>({
      name:lingerWorkflows.state.definition.name,
      workspace:lingerWorkflows.state.definition.workspace,
      branch:lingerWorkflows.state.definition.branch,
      requirement:lingerWorkflows.state.requirement,
      taskTitle:lingerWorkflows.state.taskTitle,
      invalidVerification:lingerWorkflows.state.invalidVerification,
      instruction:lingerWorkflows.state.definition.steps[0].instruction,
      target:lingerWorkflows.state.definition.steps[0].target,
    })),beforeFail,'pagehide flush restores every unsaved draft field including invalid JSON');
    await phone.screenshot({path:path.join(out,'phone-draft-restored.png')});
    // Fix JSON and trigger a failed start with desktop port unavailable.
    await fill('验证命令','');
    phoneStartConflict='workflow_chatgpt_debug_port_unavailable:9334;请先在客户端连接设置中启用调试连接';
    await phone.$$eval('.wf-editor-actions button',buttons=>buttons.find(n=>n.textContent==='开始运行').click());
    await phone.waitForFunction(()=>!lingerWorkflows.state.busy&&!document.querySelector('.wf-notice').hidden);
    // Reload immediately after failed start without waiting for debounce.
    await phone.reload();
    await phone.click('#workflow-launch');
    await phone.waitForSelector('.wf-draft-notice');
    assert.match(await phone.$eval('.wf-draft-notice',n=>n.textContent),/上次未成功启动.*尚未保存到模板/);
    assert.equal(await phone.evaluate(()=>lingerWorkflows.state.definition.name),'ChatGPT–Gemini');
    assert.equal(await phone.evaluate(()=>lingerWorkflows.state.requirement),'排查手机端焦点和键盘位置问题');
    assert.equal(await phone.evaluate(()=>lingerWorkflows.state.taskTitle),'工作流业务修复');
    assert.equal(await phone.evaluate(()=>lingerWorkflows.state.definition.workspace),'/workspaces/fixture-project');
    assert.equal(await phone.evaluate(()=>lingerWorkflows.state.definition.branch),'feature/review');
    assert.equal(await phone.evaluate(()=>lingerWorkflows.state.definition.steps[0].target.model),'phone-model');
    assert.equal(await phone.evaluate(()=>lingerWorkflows.state.definition.steps[0].target.effort),'high');
    assert.deepEqual(await phone.evaluate(()=>lingerWorkflows.state.definition.steps[0].target.modelParams),[{id:'serviceTier',value:'priority'}]);
    assert.equal(await phone.evaluate(()=>lingerWorkflows.state.definition.steps[0].instruction),'先定位焦点和键盘错位根因');
    // Saving the template clears the restored-draft banner while preserving unsaved task inputs across reload.
    await phone.$$eval('.wf-editor-actions button',buttons=>buttons.find(n=>n.textContent==='保存模板').click());
    await phone.waitForFunction(()=>!lingerWorkflows.state.busy&&lingerWorkflows.state.definition.revision===1);
    assert.equal(await phone.$('.wf-draft-notice'),null,'saving clears the restored draft banner');
    await phone.reload();
    await phone.click('#workflow-launch');
    await phone.waitForSelector('.wf-phone-list');
    await phone.waitForSelector('.wf-draft-notice');
    assert.match(await phone.$eval('.wf-draft-notice',n=>n.textContent),/已保留上次填写的任务内容/);
    await phone.click('.wf-draft-notice .wf-btn');
    await phone.waitForSelector('.wf-step');
    assert.equal(await phone.evaluate(()=>lingerWorkflows.state.definition.revision),1);
    assert.equal(await phone.evaluate(()=>lingerWorkflows.state.requirement),'排查手机端焦点和键盘位置问题','task description survives reload even after template save');
    assert.equal(await phone.evaluate(()=>lingerWorkflows.state.taskTitle),'工作流业务修复','task title survives reload even after template save');
    // Successful start clears the persisted draft.
    phoneStartConflict=null;
    await phone.$$eval('.wf-editor-actions button',buttons=>buttons.find(n=>n.textContent==='开始运行').click());
    await phone.waitForSelector('.wf-timeline');
    await phone.reload();
    await phone.click('#workflow-launch');
    await phone.waitForSelector('.wf-phone-list');
    assert.equal(await phone.$('.wf-draft-notice'),null,'successful start clears the persisted draft');
    // Abandoning a restored draft respects confirmation cancel/accept.
    await phone.click('.wf-new-template');
    await phone.waitForSelector('.wf-template-use');
    await phone.click('.wf-template-use');
    await phone.waitForSelector('.wf-step');
    await fill('工作流名称','待放弃的草稿');
    await phone.evaluate(()=>window.dispatchEvent(new Event('pagehide')));
    await phone.reload();
    await phone.click('#workflow-launch');
    await phone.waitForSelector('.wf-draft-notice');
    phone.once('dialog',dialog=>dialog.dismiss());
    await phone.click('.wf-draft-notice .wf-btn');
    assert.equal(await phone.evaluate(()=>lingerWorkflows.state.definition.name),'待放弃的草稿','cancelling abandon keeps the draft');
    phone.once('dialog',dialog=>dialog.accept());
    await phone.click('.wf-draft-notice .wf-btn');
    await phone.waitForSelector('.wf-phone-list');
    await phone.reload();
    await phone.click('#workflow-launch');
    await phone.waitForSelector('.wf-phone-list');
    assert.equal(await phone.$('.wf-draft-notice'),null,'confirming abandon removes the persisted draft');
    // Corrupt draft JSON is safely discarded without crashing open().
    await phone.evaluate(()=>{
      for(let i=localStorage.length-1;i>=0;i--){
        const k=localStorage.key(i);if(k?.startsWith('linger.workflow.draft.v1'))localStorage.removeItem(k);
      }
      const hash=input=>{
        let h1=0x811c9dc5,h2=0x9e3779b9;
        for(let i=0;i<input.length;i++){const c=input.charCodeAt(i);h1^=c;h1=Math.imul(h1,0x01000193);h2^=c+i;h2=Math.imul(h2,0x85ebca6b);}
        return (h1>>>0).toString(16).padStart(8,'0')+(h2>>>0).toString(16).padStart(8,'0');
      };
      localStorage.setItem('linger.workflow.draft.v1:legacy:'+hash(JSON.stringify([location.origin,'direct','fixture-token'])),'{broken json');
    });
    await phone.reload();
    await phone.click('#workflow-launch');
    await phone.waitForSelector('.wf-phone-list');
    assert.equal(await phone.evaluate(()=>Object.keys(localStorage).filter(k=>k.startsWith('linger.workflow.draft.v1')).length),0,'corrupt draft is removed cleanly');
    // Account/workspace isolation via workflowDraftScope(), matching accounts.js removal prefix.
    const scopedResult=await phone.evaluate(async()=>{
      const origFetch=window.fetch.bind(window);
      const makeApi=(scope,epoch)=>{
        const api=async(endpoint,payload)=>{
          const url=endpoint+(endpoint.includes('?')?'&':'?')+'k=fixture-token';
          const res=await origFetch(url,payload?{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(payload)}:undefined);
          return res.json();
        };
        api.workflowDraftScope=()=>scope;
        api.workflowReceiptScope=()=>JSON.stringify([scope,epoch,1]);
        return api;
      };
      const scopeA=JSON.stringify([location.origin,'user-a','ws-1']);
      const scopeB=JSON.stringify([location.origin,'user-b','ws-1']);
      const keyA='linger.partition.'+scopeA+'.linger.workflow.draft.v1';
      window.lingerMobileApi=makeApi(scopeA,1);
      lingerWorkflows.close();
      await lingerWorkflows.open();
      document.querySelector('.wf-new-template').click();
      await new Promise(r=>setTimeout(r,20));
      document.querySelector('.wf-template-use').click();
      await new Promise(r=>setTimeout(r,20));
      const input=[...document.querySelectorAll('.wf-field')].find(n=>n.querySelector('.wf-label')?.textContent==='工作流名称').querySelector('input');
      input.value='账号A草稿';input.dispatchEvent(new Event('input',{bubbles:true}));
      window.dispatchEvent(new Event('pagehide'));
      const savedInPartition=Boolean(localStorage.getItem(keyA));
      // Pending timer scheduled under A must not write into B after resetAccount().
      input.value='账号A延迟草稿';input.dispatchEvent(new Event('input',{bubbles:true}));
      lingerWorkflows.resetAccount();
      window.lingerMobileApi=makeApi(scopeB,2);
      await new Promise(r=>setTimeout(r,200));
      const keyB='linger.partition.'+scopeB+'.linger.workflow.draft.v1';
      const leakedToB=Boolean(localStorage.getItem(keyB));
      await lingerWorkflows.open();
      const bSawDraft=Boolean(document.querySelector('.wf-draft-notice'));
      lingerWorkflows.resetAccount();
      // Reconnect Account A with a new receipt epoch: draft must still restore.
      window.lingerMobileApi=makeApi(scopeA,99);
      await lingerWorkflows.open();
      const aName=lingerWorkflows.state.definition?.name;
      const aBanner=Boolean(document.querySelector('.wf-draft-notice'));
      delete window.lingerMobileApi;
      localStorage.removeItem(keyA);
      return {savedInPartition,leakedToB,bSawDraft,aName,aBanner};
    });
    assert.deepEqual(scopedResult,{savedInPartition:true,leakedToB:false,bSawDraft:false,aName:'账号A草稿',aBanner:true},'drafts are partitioned per account/workspace and survive reconnect epochs');
    await phone.close();
  }finally{phoneTemplates=[template];phoneProjectPaths=[];phoneStartConflict=null;await context.close();}
  // Desktop draft survives reload and skips the template picker.
  const desk=await browser.newPage();
  await desk.setViewport({width:1280,height:900});
  await desk.goto(origin+'/desktop');
  await desk.click('#workflow-launch');
  await desk.waitForSelector('.wf-step');
  await desk.evaluate(()=>{
    const field=[...document.querySelectorAll('.wf-field')].find(n=>n.querySelector('.wf-label')?.textContent==='工作流名称');
    const input=field.querySelector('input');input.value='桌面未保存草稿';input.dispatchEvent(new Event('input',{bubbles:true}));
    window.dispatchEvent(new Event('pagehide'));
  });
  await desk.reload();
  await desk.click('#workflow-launch');
  await desk.waitForSelector('.wf-draft-notice');
  assert.equal(await desk.$('.wf-template-picker'),null,'restored desktop draft skips template picker');
  assert.equal(await desk.evaluate(()=>lingerWorkflows.state.definition.name),'桌面未保存草稿');
  desk.once('dialog',dialog=>dialog.accept());
  await desk.click('.wf-draft-notice .wf-btn');
  await desk.waitForFunction(()=>!document.querySelector('.wf-draft-notice'));
  await desk.close();
}

async function checkWaitingQuota(browser,origin){
  const previous=phoneRun;
  const resetAt=Date.now()+3600*1000,nextCheck=Date.now()+300*1000;
  const quotaFixture=()=>({
    ...run(template),
    id:'run-quota',
    status:'waiting_quota',
    currentStep:1,
    reason:'waiting_quota:usage_limit_exceeded',
    quotaWait:{engine:'chatgpt',sessionId:'chatgpt-existing',stepIndex:1,source:'turn_failed',reason:'usage_limit_exceeded',resetAtMs:resetAt,nextCheckAtMs:nextCheck,probeAttempts:0,autoResumes:2,enteredAtMs:Date.now()-30000},
    attempts:[
      {stepIndex:0,status:'succeeded',ordinal:1,dispatchId:'d0',prompt:'plan prompt'},
      {stepIndex:1,status:'failed',ordinal:1,dispatchId:'d1',prompt:'execute prompt'}
    ],
    artifacts:[{stepId:'plan',body:'plan output'}]
  });
  try{
    // Desktop: template quotaPolicy dropdown + waiting_quota status/metadata/actions.
    const desk=await browser.newPage();
    await desk.setViewport({width:1280,height:900});
    const dErrors=[];desk.on('pageerror',e=>dErrors.push(e.message));
    await desk.goto(origin+'/desktop');
    await desk.click('#workflow-launch');
    await desk.waitForSelector('.wf-time-limits');
    await desk.click('.wf-time-limits > summary');
    const policyState=await desk.evaluate(()=>{
      const sel=document.querySelector('.wf-time-limits select');
      const def=sel?.value;
      sel.value='needs_input';sel.dispatchEvent(new Event('change',{bubbles:true}));
      const changed=window.lingerWorkflows.state.definition.limits.quotaPolicy;
      sel.value='wait_and_resume';sel.dispatchEvent(new Event('change',{bubbles:true}));
      const reset=Object.hasOwn(window.lingerWorkflows.state.definition.limits,'quotaPolicy');
      return {def,changed,reset};
    });
    assert.deepEqual(policyState,{def:'wait_and_resume',changed:'needs_input',reset:false});
    await desk.evaluate(fixture=>{
      window.__runs=[fixture];
      const orig=window.__TAURI_INTERNALS__.invoke;
      window.__TAURI_INTERNALS__.invoke=async(cmd,args={})=>{
        if(cmd==='workflow_runs')return window.__runs;
        if(cmd==='workflow_get')return window.__runs[0];
        if(cmd==='workflow_events')return {events:[{seq:1,kind:'quota_account_switched',at:Date.now(),revision:1,details:{status:'running'}}]};
        return orig(cmd,args);
      };
    },quotaFixture());
    await desk.evaluate(()=>window.lingerWorkflows.refresh());
    await desk.waitForSelector('.wf-nav section:last-child .wf-nav-item');
    await desk.click('.wf-nav section:last-child .wf-nav-item');
    await desk.waitForSelector('.wf-run-page[data-status="waiting_quota"]');
    const deskText=await desk.$eval('.wf-run-page',n=>n.innerText);
    assert.match(deskText,/等待额度/);
    assert.match(deskText,/预计重置：/);
    assert.match(deskText,/下次检测：/);
    assert.match(deskText,/已自动续跑 2 次/);
    assert.match(deskText,/立即重试/);
    assert.match(deskText,/暂停自动等待/);
    assert.match(deskText,/修改当前步骤/);
    assert.match(deskText,/停止并接管/);
    await desk.screenshot({path:path.join(out,'waiting-quota-desktop.png')});
    await desk.$$eval('.wf-run-page button',btns=>btns.find(b=>b.textContent==='立即重试').click());
    await desk.waitForFunction(()=>window.__calls.some(([c,a])=>c==='workflow_control'&&a.action==='retry_quota'));
    assert.deepEqual(dErrors,[]);
    await desk.close();

    // Phone: waiting_quota status, no horizontal overflow, retry_quota & pause actions.
    phoneRun=quotaFixture();phoneCalls.length=0;
    const phone=await browser.newPage();
    await phone.setViewport({width:320,height:720,isMobile:true,hasTouch:true});
    const pErrors=[];phone.on('pageerror',e=>pErrors.push(e.message));
    await phone.goto(origin+'/phone?k=fixture-token');
    await phone.evaluate(()=>window.lingerWorkflows.open());
    await phone.waitForSelector('[data-wf-tab="runs"]');
    await phone.click('[data-wf-tab="runs"]');
    await phone.waitForSelector('.wf-phone-list .wf-nav-item');
    await phone.click('.wf-phone-list .wf-nav-item');
    await phone.waitForSelector('.wf-run-page[data-status="waiting_quota"]');
    assert.ok(await phone.$eval('.wf-body',n=>n.scrollWidth<=n.clientWidth+1),'waiting_quota fits 320px phone without overflow');
    const phoneText=await phone.$eval('.wf-run-page',n=>n.innerText);
    assert.match(phoneText,/等待额度/);
    assert.match(phoneText,/已自动续跑 2 次/);
    await phone.screenshot({path:path.join(out,'waiting-quota-phone.png')});
    await phone.$$eval('.wf-run-page button',btns=>btns.find(b=>b.textContent==='立即重试').click());
    await phone.waitForFunction(()=>document.querySelector('.wf-run-page')?.dataset.status==='running');
    assert.ok(phoneCalls.some(c=>c.action==='retry_quota'));
    phoneRun={...quotaFixture(),revision:phoneRun.revision};
    await phone.evaluate(()=>window.lingerWorkflows.refresh());
    await phone.waitForSelector('.wf-run-page[data-status="waiting_quota"]');
    await phone.$$eval('.wf-run-page button',btns=>btns.find(b=>b.textContent==='暂停自动等待').click());
    await phone.waitForFunction(()=>document.querySelector('.wf-run-page')?.dataset.status==='paused');
    assert.ok(phoneCalls.some(c=>c.action==='pause'));
    // Friendly label for quota_reset_time_unavailable.
    phoneRun={...quotaFixture(),status:'needs_input',reason:'quota_reset_time_unavailable',quotaWait:null,revision:phoneRun.revision};
    await phone.evaluate(()=>window.lingerWorkflows.refresh());
    await phone.waitForFunction(()=>document.querySelector('.wf-run-page')?.innerText.includes('客户端未返回额度重置时间'));
    assert.deepEqual(pErrors,[]);
    await phone.close();
  }finally{phoneRun=previous;}
}

(async()=>{await new Promise(r=>server.listen(0,'127.0.0.1',r));const origin='http://127.0.0.1:'+server.address().port;const browser=await puppeteer.launch({executablePath:process.env.CHROME_PATH||'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:'new',windowsHide:true,args:['--no-first-run','--disable-gpu']});
 try{
  if(process.argv.includes('--waiting-quota')){
    await checkWaitingQuota(browser,origin);
    console.log('Waiting quota passed on desktop and phone: quotaPolicy default/toggle, reset/next-check/resumes, retry_quota, pause, retarget button, and quota_reset_time_unavailable copy. Screenshots: '+out);
    return;
  }
  if(process.argv.includes('--draft-persistence')){
    await checkWorkflowDraftPersistence(browser,origin);
    console.log('Workflow draft persistence passed: failed start, reload recovery, save/start/abandon, corrupt JSON, account isolation, and desktop reload.');
    return;
  }
  if(process.argv.includes('--chat-receipt-deadline')){
    await checkWorkflowChatReceiptDeadline(browser,origin);
    console.log('Workflow chat evidence is bounded, verifies actual receipts, and keeps unsent drafts.');
    return;
  }
  if(process.argv.includes('--handoff-scope')){
    await checkWorkflowHandoffScope(browser,origin);
    console.log('Workflow handoff cannot open a repair draft after remote review closure.');
    return;
  }
  if(process.argv.includes('--export-deadline')){
    await checkWorkflowScopedExport(browser,origin,{deadline:true});
    console.log('Workflow export deadlines unlock retry and discard late downloads on desktop and phone.');
    return;
  }
  if(process.argv.includes('--scoped-export')){
    await checkWorkflowScopedExport(browser,origin);
    console.log('Workflow exports stay scoped to the original drawer and reject duplicated clicks after rerender.');
    return;
  }
  if(process.argv.includes('--phone-sync-recovery')){
    await checkPhoneRunSyncRecovery(browser,origin);
    console.log('Phone detail recovers independently after an overview deadline and preserves control errors.');
    return;
  }
  if(process.argv.includes('--phone-deferred-diff')){
    await checkPhoneDeferredCodeDiff(browser,origin);
    console.log('Phone loads diffs on demand, retries failed reads and rejects mismatched snapshots.');
    return;
  }
  if(process.argv.includes('--open-run-summary')){
    await checkPhoneOpenRunWithFailedOverviewAndSummary(browser,origin);
    console.log('Phone openRun renders full detail on failed overview and polls lightweight summaries.');
    return;
  }
  if(process.argv.includes('--overview-deadline')){
    await checkWorkflowOverviewDeadline(browser,origin);
    console.log('Workflow refresh deadlines release queued refresh and discard late overview results.');
    return;
  }
  if(process.argv.includes('--open-run-deadline')){
    await checkWorkflowOpenRunRevision(browser,origin,{deadline:true});
    console.log('Workflow run detail timeouts unlock the drawer and discard old replies on desktop and phone.');
    return;
  }
  if(process.argv.includes('--open-run-revision')){
    await checkWorkflowOpenRunRevision(browser,origin);
    console.log('Open workflow detail keeps the newest known revision across overlapping reads.');
    return;
  }
  if(process.argv.includes('--control-overlap')){
    await checkWorkflowConfirmedRunWrites(browser,origin,{overlap:true});
    console.log('Workflow action acknowledgement cannot replace a newer observed run revision.');
    return;
  }
  if(process.argv.includes('--control-deadline')){
    await checkWorkflowConfirmedRunWrites(browser,origin,{deadline:true});
    console.log('Workflow control deadlines restore actions and ignore old acknowledgements on desktop and phone.');
    return;
  }
  if(process.argv.includes('--confirmed-run-writes')){
    await checkWorkflowConfirmedRunWrites(browser,origin);
    console.log('Confirmed workflow start and control results survive a failed overview refresh on desktop and phone.');
    return;
  }
  if(process.argv.includes('--chatgpt-start')){
    await checkWorkflowChatgptStartup(browser,origin);
    console.log('Workflow startup uses silent ChatGPT drafts and directs desktop connection failures to the affected step on desktop and phone.');
    return;
  }
  if(process.argv.includes('--stale-session-transport')){
    await checkWorkflowStaleSessionTransport(browser,origin);
    console.log('Workflow preflight refuses a changed explicit transport and preserves the draft on desktop and phone.');
    return;
  }
  if(process.argv.includes('--save-deadline')){
    await checkWorkflowSaveReceipt(browser,origin,{deadline:true});
    console.log('Workflow template save has bounded acknowledgements and exact read-back without resending.');
    return;
  }
  if(process.argv.includes('--save-receipt')){
    await checkWorkflowSaveReceipt(browser,origin);
    console.log('Workflow save reconciles the exact committed template without hiding concurrent edits.');
    return;
  }
  if(process.argv.includes('--delete-deadline')){
    await checkWorkflowDeleteReceipt(browser,origin,{deadline:true});
    console.log('Workflow template deletion verifies missing state after a timed-out acknowledgement.');
    return;
  }
  if(process.argv.includes('--delete-receipt')){
    await checkWorkflowDeleteReceipt(browser,origin);
    console.log('Workflow deletion acknowledges a committed result without confusing failed overview refresh.');
    return;
  }
  if(process.argv.includes('--rename-deadline')){
    await checkWorkflowRenameReceipt(browser,origin,{deadline:true});
    console.log('Workflow rename confirms the exact requested title after a timed-out acknowledgement.');
    return;
  }
  if(process.argv.includes('--rename-receipt')){
    await checkWorkflowRenameReceipt(browser,origin);
    console.log('Workflow rename rejects pre-write overview values and confirms a lost reply on desktop and phone.');
    return;
  }
  if(process.argv.includes('--review-delivery')){
    await checkReviewDelivery(browser,origin);
    console.log('Desktop and phone distinguish unsent Review configuration errors from unknown delivery.');
    return;
  }
  if(process.argv.includes('--stop-reconciliation')){
    await checkWorkflowStopReconciliation(browser,origin);
    console.log('Workflow stopping exposes safe original-client reconciliation on desktop and phone.');
    return;
  }
  if(process.argv.includes('--delayed-editor-navigation')){
    await checkWorkflowDelayedEditorNavigation(browser,origin);
    console.log('Stale desktop imports do not leak errors and phone preflight deadlines preserve editable drafts.');
    return;
  }
  if(process.argv.includes('--linked-session-restore')){
    await checkWorkflowLinkedSessionRestore(browser,origin);
    console.log('Workflow restore rechecks uncertain results and preserves keyboard focus on desktop and phone.');
    return;
  }
  if(process.argv.includes('--ime-escape')){
    await checkWorkflowImeEscape(browser,origin);
    console.log('Workflow editor keeps IME Escape native on desktop and phone.');
    return;
  }
  if(process.argv.includes('--closed-review-writer')){
    await checkClosedReviewWriterAttestation(browser,origin);
    console.log('Closed review still exposes required writer attestation on desktop and phone.');
    return;
  }
  if(process.argv.includes('--recover-output')){
    await checkAntigravityOutputRecovery(browser,origin);
    console.log('Antigravity recovery passed on desktop and phone. Screenshots: '+out);
    return;
  }
  if(process.argv.includes('--answer-receipt')){
    await checkAnswerReceiptAfterLostResponse(browser,origin);
    console.log('Workflow answer receipts discard only the exact accepted draft on desktop and phone.');
    return;
  }
  if(process.argv.includes('--start-receipt')){
    await checkStartReceiptRetry(browser,origin);
    await checkStartReceiptAcrossReload(browser,origin);
    console.log('Lost workflow start response retains one request across retry and reload on desktop and phone.');
    return;
  }
  if(process.argv.includes('--retarget-catalog-deadline')){
    await checkRetargetRevisionFence(browser,origin,{catalogDeadline:true});
    console.log('workflow desktop retarget catalogue timeout retains its draft and sends no obsolete request');
    return;
  }
  if(process.argv.includes('--retarget-deadline')){
    await checkRetargetRevisionFence(browser,origin,{deadline:true});
    console.log('Desktop retarget deadlines confirm the exact admitted edit without a duplicate write.');
    return;
  }
  if(process.argv.includes('--retarget-revision')){
    await checkRetargetRevisionFence(browser,origin);
    console.log('Workflow retarget rejects stale modal drafts without replacing a newer edit.');
    return;
  }
  if(process.argv.includes('--session-picker-race')){
    await checkScopedSessionPickerReceipt(browser,origin);
    console.log('Workflow session picker preserves the shown session transport after an older response.');
    return;
  }
  if(process.argv.includes('--keyboard-layout')){
    await checkChoiceKeyboardLayout(browser,origin);
    console.log('Workflow picker keyboard and narrow layout passed on desktop and phone.');
    return;
  }
  if(process.argv.includes('--button-feedback')){
    await checkButtonFeedback(browser,origin);
    console.log('Workflow button feedback passed on desktop and phone: save, start, cancellable loading, delete, retry and reduced motion.');
    return;
  }
  if(process.argv.includes('--execution-timeline')){
    await checkExecutionTimeline(browser,origin);
    console.log('Execution timeline passed on desktop and phone: lazy paging, legacy attribution, rework, delivery, recovery, originals, and refresh. Screenshots: '+out);
    return;
  }
  if(process.argv.includes('--run-history')){
    await checkRunHistory(browser,origin);
    console.log('Run history passed on desktop and phone. Screenshots: '+out);
    return;
  }
  if(process.argv.includes('--review-rounds')){
    await checkReviewRoundSettings(browser,origin);
    await checkReviewRepair(browser,origin);
    await checkTimingSettings(browser,origin);
    console.log('Review and repair rounds passed on desktop and phone: legacy settings, independent fields, explicit zero, save, repair controls, and timing. Screenshots: '+out);
    return;
  }
  if(process.argv.includes('--rework-exhausted')){
    await checkReworkExhausted(browser,origin);
    console.log('Exhausted rework passed on 320px, 390px and desktop: latest findings, keyboard navigation, evidence provenance, single Review retry, takeover and legacy states. Screenshots: '+out);
    return;
  }
  if(process.argv.includes('--manual-review')){
    await checkManualReview(browser,origin);
    console.log('Manual review passed on desktop and phone: writer check, single submission, preparing status, findings, and verdict. Screenshots: '+out);
    return;
  }
  if(process.argv.includes('--run-artifacts')){
    await checkRunArtifacts(browser,origin);
    console.log('Run artifact Markdown passed on desktop and phone. Screenshots: '+out);
    return;
  }
  if(process.argv.includes('--writer-confirmation')){
    await checkWriterConfirmation(browser,origin);
    console.log('Background task confirmation passed on desktop and phone. Screenshots: '+out);
    return;
  }
  if(process.argv.includes('--verification-evidence')){
    await checkVerificationEvidence(browser,origin);
    console.log('Verification report passed on desktop and phone: collapsed diff, command logs, proof provenance, mismatched and legacy records.');
    return;
  }
  if(!process.argv.includes('--review-repair'))await checkRunProgress(browser,origin);
  if(process.argv.includes('--run-progress')){console.log('Run progress passed: execution, dispatch, pause/resume, forward and rework transitions, stage navigation, sync recovery, terminal states and reduced motion. Screenshots: '+out);return;}
  await checkReviewRepair(browser,origin);
  if(process.argv.includes('--review-repair')){console.log('review repair passed: desktop selection, phone direct submission, findings, limits and missing targets');return;}
  await checkRunHistory(browser,origin);
  await checkExecutionTimeline(browser,origin);
  await checkAntigravityOutputRecovery(browser,origin);
  await checkRunArtifacts(browser,origin);
  await checkWriterConfirmation(browser,origin);
  await checkVerificationEvidence(browser,origin);
  await checkReworkExhausted(browser,origin);
  await checkManualReview(browser,origin);
  await checkWaitingQuota(browser,origin);
  await checkReviewRoundSettings(browser,origin);
  await checkTimingSettings(browser,origin);
  const slow=await browser.newPage();await slow.setViewport({width:1280,height:900});await slow.goto(origin+'/desktop');
  await slow.evaluate(()=>{const original=__TAURI_INTERNALS__.invoke;let first=true;__TAURI_INTERNALS__.invoke=async(cmd,args)=>{if(cmd==='workflow_list'&&first){first=false;return new Promise(resolve=>window.__resolveFirst=resolve);}return original(cmd,args);};});
  await slow.click('#workflow-launch');await slow.waitForFunction(()=>typeof __resolveFirst==='function');
  assert.ok(await slow.$eval('.wf-body [role="status"]',n=>n.textContent.includes('正在加载')),'cold opening paints loading content before data resolves');
  assert.equal(await slow.$eval('[data-wf-close]',n=>n.disabled),false,'loading must remain dismissible');
  await slow.click('[data-wf-close]');await slow.click('#workflow-launch');await slow.waitForSelector('.wf-step');
  await slow.evaluate(async()=>{__resolveFirst([{...__templates[0],id:'stale-response'}]);await new Promise(resolve=>setTimeout(resolve,0));});
  assert.equal(await slow.evaluate(()=>lingerWorkflows.state.templates[0].id),'fixture','a closed opening must not overwrite a newer opening');
  await slow.evaluate(()=>{const original=__TAURI_INTERNALS__.invoke;__TAURI_INTERNALS__.invoke=async(cmd,args)=>cmd==='workflow_sessions'?new Promise(resolve=>window.__resolveSessions=resolve):original(cmd,args);});
  await slow.$$eval('.wf-step',cards=>[...cards[0].querySelectorAll('button')].find(n=>n.getAttribute('aria-label')?.startsWith('会话：')).click());
  await slow.waitForFunction(()=>typeof __resolveSessions==='function');assert.ok(await slow.$eval('.wf-menu [role="status"]',n=>n.textContent.includes('正在加载会话')));
  assert.equal(await slow.$$('.wf-step').then(n=>n.length),3,'a slow session picker does not block the editor');await slow.keyboard.press('Escape');
  await slow.evaluate(async()=>{__resolveSessions([{id:'chatgpt-late',title:'迟到的会话'}]);await new Promise(resolve=>setTimeout(resolve,0));});
  assert.equal(await slow.$('.wf-menu'),null,'a closed session menu must not reappear after loading');
  await slow.evaluate(()=>{
    const invoke=__TAURI_INTERNALS__.invoke;
    window.__groupReads=[];
    __TAURI_INTERNALS__.invoke=(cmd,args)=>cmd==='workflow_project_groups'
      ? new Promise(resolve=>__groupReads.push(resolve)) : invoke(cmd,args);
    window.addEventListener('linger:workflow-project-groups',({detail})=>{
      detail.isDismissed=key=>key==='c:/hidden';
    });
  });
  const projects='.wf-project-field > button';
  await slow.click(projects);
  await slow.waitForSelector('.wf-project-field [role="status"]');
  assert.equal(await slow.$('.wf-project-field .wf-option'),null,'no false empty state while the host is loading');
  await slow.keyboard.press('Escape');
  await slow.click(projects);
  await slow.waitForFunction(()=>__groupReads.length===2);
  await slow.evaluate(()=>{
    const groups=['C:/Hidden','D:/Only'].map(path=>({path,key:path.toLowerCase(),name:path.slice(3)}));
    __groupReads[1]({groups,selectedKey:'c:/project'});
  });
  await slow.waitForSelector('.wf-project-field .wf-option:not(:disabled) small');
  await slow.evaluate(()=>__groupReads[0]({groups:[],selectedKey:''}));
  assert.deepEqual(await slow.$$eval('.wf-project-field .wf-option:not(:disabled) small',rows=>rows.map(n=>n.textContent)),['D:/Only']);
  await slow.click('.wf-project-field .wf-option:last-child');
  assert.equal(await slow.evaluate(()=>lingerWorkflows.state.definition.workspace),'D:/Only');
  assert.equal(await slow.$eval(projects,n=>n.firstChild.textContent),'Only','the selected project keeps its name after rendering');
  await slow.evaluate(()=>{lingerWorkflows.state.definition.workspace='C:/project';});
  await slow.click('[data-wf-close]');
  await slow.evaluate(()=>{const original=__TAURI_INTERNALS__.invoke;__TAURI_INTERNALS__.invoke=async(cmd,args)=>cmd==='workflow_list'?new Promise(resolve=>window.__resolveReopen=resolve):original(cmd,args);});
  await slow.click('#workflow-launch');await slow.waitForFunction(()=>typeof __resolveReopen==='function');assert.equal(await slow.$$('.wf-step').then(n=>n.length),3,'cached editor stays visible while refreshing');
  await slow.evaluate(()=>{window.__typing=document.querySelector('.wf-body textarea');__typing.focus();__typing.value='正在输入的任务';__typing.dispatchEvent(new Event('input',{bubbles:true}));__resolveReopen(__templates);});
  await slow.waitForFunction(()=>!lingerWorkflows.state.loading);assert.equal(await slow.evaluate(()=>document.activeElement===__typing&&__typing.value==='正在输入的任务'),true,'background refresh preserves the focused draft input');
  await slow.goto(origin+'/desktop');
  await slow.evaluate(()=>{const original=__TAURI_INTERNALS__.invoke;let first=true;__TAURI_INTERNALS__.invoke=async(cmd,args)=>{if(cmd==='workflow_catalog'&&first){first=false;return new Promise((resolve,reject)=>window.__rejectCatalog=reject);}return original(cmd,args);};});
  await slow.click('#workflow-launch');await slow.waitForFunction(()=>typeof __rejectCatalog==='function');await slow.evaluate(()=>__rejectCatalog(Error('catalog unavailable')));
  await slow.waitForFunction(()=>!lingerWorkflows.state.loading&&!document.querySelector('.wf-notice').hidden);
  assert.ok(await slow.$eval('.wf-body',n=>n.textContent.includes('加载失败')),'failed loading has a visible retry state');
  await slow.click('[data-wf-refresh][data-state="error"]');await slow.waitForSelector('.wf-step');assert.equal(await slow.$eval('.wf-notice',n=>n.hidden),true,'retry clears the previous loading error');
  await slow.evaluate(()=>{const original=__TAURI_INTERNALS__.invoke;let first=true;__TAURI_INTERNALS__.invoke=async(cmd,args)=>{if(cmd==='workflow_sessions'&&first){first=false;throw Error('session list unavailable');}return original(cmd,args);};});
  const openSessions=()=>slow.$$eval('.wf-step',cards=>[...cards[0].querySelectorAll('button')].find(n=>n.getAttribute('aria-label')?.startsWith('会话：')).click());
  await openSessions();await slow.waitForFunction(()=>document.querySelector('.wf-notice').textContent.includes('session list unavailable'));assert.equal(await slow.$('.wf-menu'),null);assert.equal(await slow.$$('.wf-step').then(n=>n.length),3);
  await openSessions();await slow.waitForSelector('.wf-menu [role="option"]');await slow.keyboard.press('Escape');await slow.close();
  let page=await browser.newPage();await page.setViewport({width:1280,height:900});const errors=[];page.on('pageerror',e=>errors.push(e.message));
  await page.goto(origin+'/desktop');
  await page.addScriptTag({path:path.join(root,'frontend/assets/linger-session-list.js')});
  await page.addStyleTag({path:path.join(root,'frontend/assets/linger-interactions.css')});
  await page.addScriptTag({path:path.join(root,'frontend/assets/linger-interactions.js')});
  await page.evaluate(()=>{
    window.__surfaceEntrances=[];
    const reveal=lingerInteractions.reveal;
    lingerInteractions.reveal=element=>{__surfaceEntrances.push(element.className);return reveal(element);};
  });
  assert.equal(await page.evaluate(()=>typeof lingerDevTeams.open),'function','team module is loaded beside workflows');assert.equal(await page.$('#linger-dev-teams'),null,'closed teams leave workflow controls untouched');assert.equal(await page.evaluate(()=>__calls.filter(([name])=>name.startsWith('dev_team_')).length),0,'closed teams issue no IPC');assert.equal(await page.$$('#workflow-launch').then(n=>n.length),1,'desktop has one workflow launcher');assert.equal(await page.$eval('#workflow-launch',n=>n.parentElement.className),'linger-ui-titlebar','desktop launcher belongs to the global titlebar');assert.equal(await page.$eval('#workflow-launch',n=>getComputedStyle(n).position),'static','workflow launcher must not float over chat actions');await page.click('#workflow-launch');await page.waitForSelector('#linger-workflows:not([hidden]) .wf-step');assert.equal(await page.$$('.wf-step').then(x=>x.length),3);
  assert.deepEqual(await page.evaluate(()=>__surfaceEntrances),['wf-panel'],'workbench entrance runs once on user open, not on background renders');
  assert.deepEqual(await page.$$eval('.wf-step-instructions',rows=>rows.map(row=>row.open)),[false,false,false],'desktop step instructions start collapsed');
  const instructions='[data-step-id="plan"] .wf-step-instructions';
  const instructionInput=instructions+' textarea';
  const customInstruction='核对需求并给出实施计划。';
  await page.focus(instructions+' > summary');
  await page.keyboard.press('Enter');
  await page.keyboard.press('Tab');
  assert.equal(await page.$eval(instructionInput,input=>input===document.activeElement),true,'keyboard can open and edit the instruction');
  await page.$eval(instructionInput,(input,value)=>{input.value=value;input.dispatchEvent(new Event('input',{bubbles:true}));},customInstruction);
  await page.focus(instructions+' > summary');
  await page.keyboard.press('Enter');
  assert.equal(await page.$eval(instructions,row=>row.open),false);
  await page.click('.wf-branch-field > button');
  await page.waitForSelector('.wf-branch-field [role="option"]');
  assert.deepEqual(await page.$$eval('.wf-branch-field [role="option"]',rows=>rows.map(row=>row.textContent)),['跟随当前分支（main）','main','feature/review']);
  await page.keyboard.press('Escape');
  assert.equal(await page.evaluate(()=>lingerWorkflows.state.definition.branch),undefined,'browsing branches keeps the current-branch default');
  assert.equal(await page.evaluate(()=>__calls.some(c=>c[0]==='get_state'||c[0]==='workflow_sessions')),false,'opening must not load full history or session choices');
  await page.$$eval('.wf-step',cards=>[...cards[0].querySelectorAll('button')].find(n=>n.getAttribute('aria-label')?.startsWith('会话：')).click());
  await page.waitForSelector('.wf-menu [role="option"]');
  assert.deepEqual(await page.$$eval('.wf-menu button',buttons=>buttons.map(n=>n.textContent)),['新建专用会话','已有计划会话'],'session picker loads light metadata lazily and filters by engine');
  await page.keyboard.press('Escape');

  const clientButton='[data-step-id="execute"] .wf-client-trigger';
  await page.click(clientButton);
  assert.deepEqual(await page.$$eval('.wf-client-option',rows=>rows.map(n=>n.dataset.engine)),['chatgpt','claude','grok','antigravity','kiro','cursor','grok-bot']);
  await page.click('.wf-client-option[data-engine="chatgpt"]');
  assert.equal(await page.evaluate(()=>lingerWorkflows.state.definition.steps[1].target.transport),'silent');
  assert.equal(await page.$('[data-step-id="execute"] [data-transport="desktop"]'),null);
  await page.click(clientButton);await page.click('.wf-client-option[data-engine="kiro"]');
  assert.equal(await page.$('[data-step-id="execute"] [data-wf-focus="mode"]'),null);
  await page.evaluate(()=>{const target=lingerWorkflows.state.definition.steps[1].target;target.model='retained';target.sessionId='kiro-retained';});
  await page.click(clientButton);await page.click('.wf-client-option[data-engine="kiro"]');
  assert.equal(await page.evaluate(()=>lingerWorkflows.state.definition.steps[1].target.sessionId),'kiro-retained');
  assert.equal(await page.evaluate(()=>lingerWorkflows.state.definition.steps[1].target.model),'retained');
  await page.evaluate(()=>{lingerWorkflows.state.catalog.sessionClients[0].defaultEngine='kiro-ide';});
  await page.click(clientButton);
  assert.equal(await page.$('.wf-client-option[data-engine="kiro"]'),null);
  assert.match(await page.$eval('.wf-client-option[data-engine="kiro-ide"]',row=>row.textContent),/Kiro IDE 的项目会话/);
  assert.equal(await page.evaluate(()=>lingerWorkflows.state.definition.steps[1].target.sessionId),'kiro-retained');
  await page.click('.wf-client-option[data-engine="kiro-ide"]');
  assert.equal(await page.evaluate(()=>lingerWorkflows.state.definition.steps[1].target.engine),'kiro-ide');
  assert.equal(await page.evaluate(()=>lingerWorkflows.state.definition.steps[1].target.sessionId),null);
  await page.evaluate(()=>{lingerWorkflows.state.catalog.sessionClients[0].defaultEngine='kiro';});
  await page.$eval(clientButton,button=>button.click());
  await page.click('.wf-client-option[data-engine="kiro"]');
  await page.click('[data-step-id="review"] .wf-client-trigger');
  assert.deepEqual(await page.$$eval('.wf-client-option',rows=>rows.map(n=>n.dataset.engine)),workflowCapabilities.map(c=>c.engine).filter(engine=>engine!=='kiro-ide'));
  assert.equal(await page.$('.wf-other-clients'),null);
  await page.click('.wf-client-option[data-engine="chatgpt"]');
  assert.ok(await page.$$eval('[data-step-id="review"] .wf-fixed-property',rows=>rows.some(n=>n.textContent==='评审方式代码差异和验证结果')));
  assert.equal(await page.evaluate(()=>lingerWorkflows.state.definition.steps[2].repairTarget),'execute');
  await page.$eval(clientButton,button=>button.scrollIntoView({block:'center'}));
  await page.click(clientButton);await page.click('.wf-client-option[data-engine="cursor"]');
  await page.click('[data-step-id="execute"] [data-wf-focus="model"]');
  await page.waitForSelector('.wf-model-choice[data-model="cursor-fixture"]');
  await page.click('.wf-model-choice[data-model="cursor-fixture"]');
  await page.$$eval('.wf-model-chip',buttons=>buttons.find(n=>n.textContent==='快速').click());
  assert.deepEqual(await page.$$eval('.wf-model-chip[aria-pressed="true"]',buttons=>buttons.map(n=>n.textContent)),['高','快速']);
  await page.$$eval('.wf-model-footer button',buttons=>buttons.find(n=>n.textContent==='完成').click());
  assert.deepEqual(await page.evaluate(()=>lingerWorkflows.state.definition.steps[1].target.modelParams),[
    {id:'effort',value:'high'},{id:'fast',value:'true'},
  ]);
  assert.equal(await page.evaluate(()=>lingerWorkflows.state.definition.steps[1].target.maxMode),true);
  assert.equal(await page.evaluate(()=>__calls.filter(([cmd])=>cmd==='workflow_models').at(-1)[1].workspace),'C:/project');
  await page.click(clientButton);await page.click('.wf-client-option[data-engine="grok"]');
  assert.equal(await page.evaluate(()=>lingerWorkflows.state.definition.steps[1].target.modelParams),undefined);
  assert.equal(await page.evaluate(()=>lingerWorkflows.state.definition.steps[1].target.maxMode),undefined);
  await page.evaluate(()=>{document.querySelector('.wf-advanced').open=true;const input=[...document.querySelectorAll('.wf-field')].find(n=>n.querySelector('.wf-label')?.textContent.startsWith('验证命令')).querySelector('textarea');input.value='broken JSON';input.dispatchEvent(new Event('input',{bubbles:true}));});
  await page.$$eval('button',buttons=>buttons.find(n=>n.textContent==='保存模板').click());await page.waitForFunction(()=>document.querySelector('.wf-notice').textContent.includes('修正'));assert.equal(await page.evaluate(()=>window.__calls.filter(c=>c[0]==='workflow_save').length),0,'invalid verification input must block persistence');
  await page.evaluate(()=>{const input=[...document.querySelectorAll('.wf-field')].find(n=>n.querySelector('.wf-label')?.textContent.startsWith('验证命令')).querySelector('textarea');input.value='[["node","test.cjs"]]';input.dispatchEvent(new Event('input',{bubbles:true}));});
  await page.$$eval('button',buttons=>buttons.find(n=>n.textContent==='保存模板').click());await page.waitForFunction(()=>window.lingerWorkflows.state.definition.revision===2);
  assert.equal(await page.evaluate(()=>__templates[0].steps[0].instruction),customInstruction,'collapsing the editor preserves the instruction that is saved');
  assert.equal(await page.evaluate(()=>__templates[0].steps[2].target.engine),'chatgpt','saving preserves the selected evidence reviewer');
  await page.evaluate(()=>{const label=[...document.querySelectorAll('.wf-field')].find(n=>n.querySelector('.wf-label')?.textContent==='这次要完成的任务');const input=label.querySelector('textarea');input.value='给测试项目增加功能';input.dispatchEvent(new Event('input',{bubbles:true}));});
  await page.screenshot({path:path.join(out,'desktop-editor.png')});
  await page.$$eval('button',buttons=>buttons.find(n=>n.textContent==='开始运行').click());await page.waitForSelector('.wf-timeline');assert.equal(await page.$$('.wf-timeline li').then(x=>x.length),3);assert.equal(await page.evaluate(()=>window.__xss),undefined);
  for(const fail of [false,true]){
    await page.evaluate(()=>{window.__eventInvoke=__TAURI_INTERNALS__.invoke;window.__eventReads=0;__TAURI_INTERNALS__.invoke=async(cmd,args)=>{if(cmd==='workflow_runs'&&++window.__eventReads===1){const snapshot=JSON.parse(JSON.stringify(__runs));return new Promise((resolve,reject)=>{window.__finishEventRead=()=>resolve(snapshot);window.__failEventRead=()=>reject(Error('superseded_event_read'));});}return __eventInvoke(cmd,args);};__workflowEvent();__workflowEvent();__workflowEvent();});
    await page.waitForFunction(()=>typeof __finishEventRead==='function');assert.equal(await page.evaluate(()=>__eventReads),1,'native events coalesce behind one in-flight read');
    await page.evaluate(fail=>{__runs[0].requirement=fail?'latest-after-failure':'latest-after-overlap';if(fail)__failEventRead();else __finishEventRead();},fail);
    await page.waitForFunction(expected=>!lingerWorkflows.state.loading&&lingerWorkflows.state.run.requirement===expected,{},fail?'latest-after-failure':'latest-after-overlap');assert.equal(await page.evaluate(()=>__eventReads),2,'queued completion is read after the current snapshot settles');assert.equal(await page.evaluate(()=>lingerWorkflows.state.error),'','old failure cannot overwrite the queued success');await page.evaluate(()=>__TAURI_INTERNALS__.invoke=__eventInvoke);
  }
  await page.click('.wf-run-step-detail > summary');await page.evaluate(()=>lingerWorkflows.refresh());assert.equal(await page.$eval('.wf-run-step-detail',n=>n.open),true,'refresh must preserve expanded results');
  await page.click('.wf-run-step-detail[open] [aria-haspopup="dialog"]');assert.ok((await page.$eval('.wf-reader pre',n=>n.textContent)).includes('<img'));assert.equal(await page.$('.wf-reader img'),null);await page.$eval('.wf-reader button',n=>n.click());
  await page.focus('.wf-run-step-detail[open] [aria-haspopup="dialog"]');await page.keyboard.press('Enter');await page.waitForSelector('.wf-reader');await page.keyboard.press('Tab');assert.equal(await page.evaluate(()=>document.activeElement.closest('.wf-reader')!==null),true,'nested dialog traps keyboard focus');await page.keyboard.press('Escape');assert.equal(await page.evaluate(()=>document.activeElement.getAttribute('aria-label')),'查看输入原文','Escape restores dialog opener');
  await page.$$eval('button',buttons=>buttons.find(n=>n.textContent==='暂停').click());await page.waitForFunction(()=>document.querySelector('.wf-status').textContent==='已暂停');
  assert.equal(await page.$$eval('.wf-timeline li',rows=>rows[0].textContent.includes('修改待执行步骤')),false,'in-flight step cannot be retargeted');
  await page.evaluate(()=>{const original=window.__TAURI_INTERNALS__.invoke;window.__TAURI_INTERNALS__.invoke=async(cmd,args)=>{if(cmd==='workflow_retarget'){const r=window.__runs[0];if(args.revision!==r.revision)throw Error('workflow_revision_conflict');const step=r.definition.steps.find(s=>s.id===args.stepId);step.target=args.target;step.instruction=args.instruction;r.revision++;return r;}return original(cmd,args);};});
  await page.$$eval('button',buttons=>buttons.find(n=>n.textContent==='修改待执行步骤').click());await page.click('.wf-reader .wf-client-trigger');await page.click('.wf-client-option[data-engine="claude"]');assert.equal(await page.evaluate(()=>document.activeElement.closest('.wf-reader')!==null&&document.activeElement.dataset.wfFocus==='choice:客户端'),true,'pending-step selection restores keyboard focus');await page.$$eval('.wf-reader button',buttons=>buttons.find(n=>n.textContent==='保存修改').click());await page.waitForFunction(()=>window.lingerWorkflows.state.run.definition.steps[1].target.engine==='claude');
  await page.$$eval('.wf-timeline li',items=>items[2].querySelector('button').click());
  await page.click('.wf-retarget .wf-client-trigger');
  await page.click('.wf-client-option[data-engine="kiro"]');
  await page.$$eval('.wf-retarget button',buttons=>buttons.find(n=>n.textContent==='保存修改').click());
  await page.waitForFunction(()=>lingerWorkflows.state.run.definition.steps[2].target.engine==='kiro');
  await page.$$eval('button',buttons=>buttons.find(n=>n.textContent==='继续').click());await page.waitForFunction(()=>document.querySelector('.wf-status').textContent==='运行中');
  assert.ok(await page.$eval('.wf-run-stage-name',heading=>{
    const rect=heading.getBoundingClientRect();
    return heading.contains(document.elementFromPoint(rect.left+8,rect.top+rect.height/2));
  }),'desktop action feedback leaves the current stage visible');
  await page.screenshot({path:path.join(out,'desktop-run.png')});assert.deepEqual(errors,[]);await page.close();
  page=await browser.newPage();await page.setViewport({width:390,height:844,isMobile:true});const mobileErrors=[];page.on('pageerror',e=>mobileErrors.push(e.message));await page.goto(origin+'/phone?k=fixture-token');const beforeReads=phoneReads;await page.click('#workflow-launch');await page.waitForSelector('.wf-nav-item');assert.equal(phoneReads-beforeReads,1,'phone opening loads a single consistent overview');assert.equal(await page.$$('.wf-phone-list').then(x=>x.length),1,'phone opens the template list');await page.click('[data-wf-tab="runs"]');
  await page.$$eval('.wf-nav-item',buttons=>buttons.find(n=>n.textContent.includes('运行中')).click());await page.waitForSelector('.wf-timeline');await page.$$eval('button',buttons=>buttons.find(n=>n.textContent==='暂停').click());await page.waitForFunction(()=>document.querySelector('.wf-status').textContent==='已暂停');assert.equal(phoneCalls.at(-1).action,'pause');assert.equal(phoneCalls.at(-1).revision,1);
  await page.evaluate(()=>{const original=URL.createObjectURL;URL.createObjectURL=blob=>{window.__exportBlob=blob;return original(blob);};});await page.$$eval('button',buttons=>buttons.find(n=>n.textContent==='导出记录').click());await page.waitForFunction(()=>!!window.__exportBlob);assert.equal(await page.evaluate(async()=>JSON.parse(await __exportBlob.text()).events[0].kind),'fixture-event','phone export includes backend event history');
  assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),'no horizontal overflow');await page.screenshot({path:path.join(out,'phone-run.png')});assert.deepEqual(mobileErrors,[]);await page.keyboard.press('Escape');assert.equal(await page.$eval('.wf-nav',n=>n.hidden),false,'Escape returns to phone list');await page.keyboard.press('Escape');assert.equal(await page.$eval('#linger-workflows',n=>n.hidden),true);await page.close();
  for(const fixture of [
    {url:'/phone#s=fixture-account',stored:{},auth:{k:null,s:'fixture-account'}},
    {url:'/phone',stored:{'linger.mobile.accountSession':'fixture-account'},auth:{k:null,s:'fixture-account'}},
    {url:'/phone#k=fixture-token',stored:{'linger.mobile.accountSession':'fixture-account'},auth:{k:'fixture-token',s:null}},
    {url:'/phone',stored:{'linger.mobile.token':'fixture-token','linger.mobile.accountSession':'fixture-account'},auth:{k:'fixture-token',s:null}}
  ]){
    const context=await browser.createBrowserContext();
    try{
      const phone=await context.newPage();await phone.setViewport({width:390,height:844,isMobile:true});
      await phone.evaluateOnNewDocument(stored=>{for(const [key,value] of Object.entries(stored))localStorage.setItem(key,value);},fixture.stored);
      phoneRun=run(template);const first=phoneAuth.length;
      await phone.goto(origin+fixture.url);await phone.click('#workflow-launch');await phone.waitForSelector('.wf-nav-item');await phone.click('[data-wf-tab="runs"]');
      await phone.$$eval('.wf-nav-item',buttons=>buttons.find(n=>n.textContent.includes('运行中')).click());await phone.waitForSelector('.wf-timeline');
      await phone.$$eval('button',buttons=>buttons.find(n=>n.textContent==='暂停').click());await phone.waitForFunction(()=>document.querySelector('.wf-status').textContent==='已暂停');
      const requests=phoneAuth.slice(first);assert.ok(requests.some(r=>r.method==='GET')&&requests.some(r=>r.method==='POST'),'credentials cover overview and control');
      for(const request of requests)assert.deepEqual({k:request.k,s:request.s},fixture.auth,'phone credentials: '+fixture.url);
    }finally{await context.close();}
  }
  {
    const context=await browser.createBrowserContext();
    try{
      const phone=await context.newPage();await phone.setViewport({width:390,height:844,isMobile:true});
      await phone.evaluateOnNewDocument(source=>{
        Object.defineProperty(crypto,'randomUUID',{value:undefined});
        window.__underlyingPops=0;
        const actualInterval=setInterval;
        window.setInterval=(fn,ms,...args)=>{
          if(ms!==2000)return actualInterval(fn,ms,...args);
          window.__workflowPoll=fn;
          return 0;
        };
        const $=()=>null,view=null,hideImageLightbox=()=>{},leaveSession=()=>{},showSession=()=>{},sessionTitleOf=()=>'';
        eval(source);
      },mobileHistorySource);
      phoneTemplates=[];await phone.goto(origin+'/phone#s=fixture-account');await phone.click('#workflow-launch');await phone.waitForSelector('.wf-phone-list');await phone.click('.wf-phone-list .wf-new-template');await phone.waitForSelector('.wf-template-picker');await phone.click('.wf-template-use');await phone.waitForSelector('.wf-step');
      assert.equal(await phone.evaluate(()=>lingerWorkflows.state.definition.revision),0,'empty phone starts from built-in template');
      assert.equal(await phone.$$('.wf-step-fold[open]').then(rows=>rows.length),0,'phone steps start compact');
      assert.equal(await phone.$eval('.wf-nav',n=>n.hidden),true,'phone editor hides list navigation');
      await phone.click('.wf-step-summary');await phone.waitForSelector('.wf-step-fold[open] .wf-step',{visible:true});
      await phone.evaluate(()=>lingerWorkflows.refresh());assert.equal(await phone.$$('.wf-step-fold[open]').then(rows=>rows.length),1,'refresh preserves expanded step');
      await phone.click('.wf-step-fold[open]>.wf-step-summary');
      await phone.click('.wf-settings>summary');assert.equal(await phone.$eval('.wf-settings',n=>n.open),true,'template settings open on tap');
      const fill=async(label,value)=>phone.evaluate((label,value)=>{const input=[...document.querySelectorAll('.wf-body .wf-field')].find(n=>n.querySelector('.wf-label')?.textContent===label).querySelector('input,textarea');input.value=value;input.dispatchEvent(new Event('input',{bubbles:true}));},label,value);
      const projectTrigger='.wf-project-field > button';
      await phone.click(projectTrigger);
      await phone.waitForSelector('.wf-project-field .wf-option');
      assert.equal(await phone.$eval('.wf-project-field [aria-selected="true"] small',n=>n.textContent),'C:/project','legacy workspace remains selected');
      assert.equal(await phone.$eval('.wf-project-field .wf-option:disabled:last-child',n=>n.textContent),'暂无项目分组');
      await phone.keyboard.press('Escape');
      phoneProjectPaths=['C:/Project','D:/手机 分组'];
      failProjectRead=true;
      await phone.click(projectTrigger);
      await phone.waitForFunction(()=>lingerWorkflows.state.error.includes('读取项目分组失败'));
      assert.equal(await phone.$('.wf-project-field .wf-menu'),null);
      await phone.click(projectTrigger);
      await phone.waitForSelector('.wf-project-field .wf-option:not(:disabled) small');
      assert.deepEqual(await phone.$$eval('.wf-project-field .wf-option:not(:disabled) small',rows=>rows.map(n=>n.textContent)),phoneProjectPaths);
      assert.equal(await phone.evaluate(()=>lingerWorkflows.state.error),'','successful retry clears the previous error');
      assert.equal(await phone.$eval('.wf-project-field [aria-selected="true"] small',n=>n.textContent),'C:/Project');
      await phone.keyboard.press('Escape');
      await phone.evaluate(()=>window.addEventListener('linger:workflow-project-groups',({detail})=>{
        detail.groups=['C:/Project','C:/team-a/phone-project','D:/team-b/phone-project'].map(path=>({key:path.toLowerCase(),name:path.split('/').at(-1),path}));
        detail.selectedKey=(detail.workspace||'').toLowerCase();
      }));
      await phone.click(projectTrigger);
      assert.deepEqual(await phone.$$eval('.wf-project-field .wf-option:not(:disabled) small',rows=>rows.map(n=>n.textContent)),
        ['C:/Project','C:/team-a/phone-project','D:/team-b/phone-project'],'reopening reads both same-name groups from the current host');
      assert.equal(await phone.$eval('.wf-project-field [aria-selected="true"] small',n=>n.textContent),'C:/Project','equivalent legacy path matches the real group');
      await phone.keyboard.press('Enter');
      assert.equal(await phone.evaluate(()=>lingerWorkflows.state.definition.workspace),'C:/Project','choosing a matched group writes its actual path');
      await phone.click(projectTrigger);
      await phone.click('.wf-project-field .wf-option:last-child');
      assert.equal(await phone.$eval(projectTrigger+' small',n=>n.textContent),'D:/team-b/phone-project');
      const branchTrigger='.wf-branch-field > button';
      assert.equal(await phone.$eval(branchTrigger,n=>n.textContent),'跟随当前分支');
      await phone.click(branchTrigger);
      await phone.waitForSelector('.wf-branch-field [role="option"]');
      assert.match(await phone.$eval('.wf-branch-field [aria-selected="true"]',n=>n.textContent),/main/);
      await phone.click('.wf-branch-field .wf-option:last-child');
      assert.equal(await phone.evaluate(()=>lingerWorkflows.state.definition.branch),'feature/review');
      await phone.click(projectTrigger);
      await phone.click('.wf-project-field .wf-option:nth-last-child(2)');
      assert.equal(await phone.$eval(branchTrigger,n=>n.textContent),'跟随当前分支','changing projects resets the named branch');
      await phone.click(projectTrigger);
      await phone.click('.wf-project-field .wf-option:last-child');
      await phone.click(branchTrigger);
      await phone.waitForSelector('.wf-branch-field [role="option"]');
      await phone.click('.wf-branch-field .wf-option:last-child');
      await fill('工作流名称','手机创建模板');await fill('这次要完成的任务','手机启动任务');
      await phone.evaluate(()=>{window.__readFetch=fetch;let first=true;window.fetch=(url,options)=>{if(!options?.method&&first){first=false;return new Promise((resolve,reject)=>window.__rejectStaleRead=reject);}return __readFetch(url,options);};});await phone.click('[data-wf-refresh]');await phone.waitForFunction(()=>!!window.__rejectStaleRead);await phone.evaluate(()=>lingerWorkflows.refresh());await phone.waitForFunction(()=>!lingerWorkflows.state.loading);await phone.evaluate(async()=>{__rejectStaleRead(Error('stale_read_failure'));await new Promise(requestAnimationFrame);});assert.equal(await phone.evaluate(()=>lingerWorkflows.state.error),'','stale refresh failure cannot replace a newer success');await phone.evaluate(async()=>{window.fetch=__readFetch;await lingerWorkflows.refresh();});
      await phone.evaluate(()=>{let first=true;window.fetch=(url,options)=>{if(!options?.method&&first){first=false;return new Promise((resolve,reject)=>window.__rejectOldForeground=reject);}return __readFetch(url,options);};});await phone.click('[data-wf-refresh]');await phone.waitForFunction(()=>!!window.__rejectOldForeground);await phone.evaluate(()=>lingerWorkflows.refresh(false));assert.equal(await phone.evaluate(()=>lingerWorkflows.state.loading),false,'latest internal refresh clears the foreground loading state');await phone.evaluate(async()=>{__rejectOldForeground(Error('old_read'));window.fetch=__readFetch;await lingerWorkflows.refresh();});


      await phone.evaluate(()=>{window.__workflowFetch=fetch;window.fetch=(url,options)=>{if(options?.body&&JSON.parse(options.body).action==='models')return new Promise(resolve=>window.__finishSlowModels=()=>resolve(new Response(JSON.stringify({models:[{id:'late-model',label:'迟到的模型'}]}))));return __workflowFetch(url,options);};});
      await phone.$$eval('.wf-body button',buttons=>buttons.find(n=>n.textContent.startsWith('模型：')).click());await phone.waitForSelector('.wf-picker [role="status"]');assert.equal(await phone.evaluate(()=>lingerWorkflows.state.busy),false,'slow model fetch must not lock the workflow');
      await phone.$$eval('.wf-picker button',buttons=>buttons.find(n=>n.textContent==='取消').click());assert.equal(await phone.$eval('.wf-panel',n=>n.inert),false,'slow picker can be cancelled immediately');await phone.evaluate(async()=>{__finishSlowModels();await new Promise(requestAnimationFrame);});assert.equal(await phone.$('.wf-picker'),null,'late model response cannot reopen a cancelled picker');
      await phone.evaluate(()=>{window.fetch=(url,options)=>options?.body&&JSON.parse(options.body).action==='models'?Promise.resolve(new Response(JSON.stringify({error:'fixture_catalog_offline'}),{status:503})):__workflowFetch(url,options);});
      await phone.$$eval('.wf-body button',buttons=>buttons.find(n=>n.textContent.startsWith('模型：')).click());await phone.waitForSelector('.wf-picker [role="alert"]');await phone.evaluate(()=>window.fetch=__workflowFetch);await phone.$$eval('.wf-picker button',buttons=>buttons.find(n=>n.textContent==='重试').click());await phone.waitForSelector('.wf-model-choice[data-model="phone-model"]');await phone.keyboard.press('Escape');await phone.waitForSelector('.wf-model-picker',{hidden:true});
      const beforeReorder=await phone.evaluate(()=>JSON.stringify(lingerWorkflows.state.definition));await phone.$$eval('.wf-step-more',items=>items[2].click());await phone.click('.wf-step-actions [aria-label^="上移步骤"]');await phone.waitForFunction(()=>lingerWorkflows.state.error.includes('前序依赖'));assert.equal(await phone.evaluate(()=>JSON.stringify(lingerWorkflows.state.definition)),beforeReorder,'blocked reorder cannot silently delete dependencies');
      await phone.$$eval('button',buttons=>buttons.find(n=>n.textContent==='＋ 添加步骤').click());const addedStep=await phone.evaluate(()=>lingerWorkflows.state.definition.steps.at(-1).id);assert.equal(await phone.evaluate(()=>document.activeElement.closest('.wf-step')?.dataset.stepId),addedStep,'new step receives focus');
      const addedInstructions='[data-step-id="'+addedStep+'"] .wf-step-instructions';
      assert.equal(await phone.$eval(addedInstructions,row=>row.open),false,'new phone steps keep instructions collapsed');
      await phone.click(addedInstructions+' > summary');
      await phone.waitForSelector(addedInstructions+' textarea',{visible:true});
      await phone.$eval(addedInstructions+' textarea',input=>{
        input.value='';input.dispatchEvent(new Event('input',{bubbles:true}));
        input.closest('.wf-step-instructions').open=false;
        input.closest('.wf-step-fold').open=false;
      });
      const savesBeforeInvalid=phoneCalls.filter(c=>c.action==='save').length;await phone.$$eval('button',buttons=>buttons.find(n=>n.textContent==='保存模板').click());await phone.waitForFunction(()=>!lingerWorkflows.state.busy&&document.activeElement.matches('[aria-invalid="true"]'));assert.equal(phoneCalls.filter(c=>c.action==='save').length,savesBeforeInvalid,'invalid step never reaches persistence');assert.equal(await phone.evaluate(()=>document.activeElement.closest('.wf-step-fold').open),true,'validation opens the folded invalid field');
      assert.equal(await phone.$eval(addedInstructions,row=>row.open&&row.contains(document.activeElement)),true,'validation opens the instruction and focuses it');
      await phone.evaluate(id=>{const card=[...document.querySelectorAll('.wf-step')].find(n=>n.dataset.stepId===id),input=card.querySelector('textarea');input.value='独立处理';input.dispatchEvent(new Event('input',{bubbles:true}));for(const check of card.querySelectorAll('.wf-inputs input')){check.checked=false;check.dispatchEvent(new Event('change',{bubbles:true}));}card.querySelector('.wf-step-more').click();},addedStep);await phone.click('.wf-step-actions [aria-label^="上移步骤"]');await phone.waitForFunction(id=>lingerWorkflows.state.definition.steps[2].id===id,{},addedStep);
      phone.once('dialog',dialog=>dialog.accept());await phone.$$eval('.wf-step',(cards,id)=>cards.find(n=>n.dataset.stepId===id).querySelector('.wf-step-more').click(),addedStep);await phone.click('.wf-step-actions .wf-danger');await phone.waitForFunction(()=>lingerWorkflows.state.definition.steps.length===3);assert.equal(await phone.evaluate(()=>JSON.stringify(lingerWorkflows.state.definition)),beforeReorder,'independent reorder and removal preserve other steps');
      await phone.evaluate(()=>window.fetch=(url,options)=>options?.body&&JSON.parse(options.body).action==='models'?Promise.resolve(new Response(JSON.stringify({models:Array.from({length:200},(_,i)=>({id:'many-'+i,label:'长列表模型 '+i+' '+('model-'.repeat(12))}))}))):__workflowFetch(url,options));await phone.$$eval('.wf-body button',buttons=>buttons.find(n=>n.textContent.startsWith('模型：')).click());await phone.waitForFunction(()=>document.querySelectorAll('.wf-model-choice[data-model^="many-"]').length===200);
      await phone.$eval('.wf-model-picker',n=>Promise.all(n.getAnimations().map(animation=>animation.finished)));
      for(const [width,height] of [[390,844],[844,390],[390,300]]){await phone.setViewport({width,height,isMobile:true});await phone.waitForFunction(()=>Math.abs(document.querySelector('#linger-workflows').getBoundingClientRect().height-visualViewport.height)<2);assert.ok(await phone.$eval('.wf-model-footer button',button=>{const r=button.getBoundingClientRect();return r.top>=0&&r.bottom<=innerHeight&&button.contains(document.elementFromPoint(r.x+r.width/2,r.y+r.height/2));}),'long model list keeps cancel reachable at '+width+'x'+height);assert.ok(await phone.$eval('.wf-picker-options',n=>n.scrollWidth<=n.clientWidth),'long model labels wrap without horizontal overflow');}
      await phone.screenshot({path:path.join(out,'phone-models-short-screen.png')});await phone.click('.wf-model-footer button');await phone.setViewport({width:390,height:844,isMobile:true});await phone.evaluate(()=>{window.fetch=(url,options)=>options?.body&&JSON.parse(options.body).action==='save'?Promise.resolve(new Response(JSON.stringify({error:'network-path-'.repeat(500)}),{status:500})):__workflowFetch(url,options);});
      await phone.$$eval('button',buttons=>buttons.find(n=>n.textContent==='保存模板').click());await phone.waitForFunction(()=>!lingerWorkflows.state.busy&&lingerWorkflows.state.error.length>1000);assert.ok(await phone.$eval('.wf-notice',n=>n.clientHeight<=document.querySelector('.wf-panel').clientHeight*.25+1),'long backend error cannot consume the editor');assert.ok(await phone.$eval('.wf-editor-actions',n=>n.getBoundingClientRect().bottom<=innerHeight),'long error keeps actions on screen');await phone.evaluate(()=>window.fetch=__workflowFetch);
      await phone.$$eval('.wf-step-fold',folds=>folds[0].open=true);
      const modelTrigger='[data-step-id="plan"] [data-wf-focus="model"]';
      await phone.click(modelTrigger);
      await phone.waitForSelector('.wf-model-choice[data-model="phone-model"]');
      assert.equal(await phone.$eval('.wf-model-choice[data-model="disabled-model"]',n=>n.disabled),true);
      await phone.click('.wf-model-choice[data-model="phone-model"]');
      for(const choice of ['高','快速']){
        await phone.$$eval('.wf-model-chip',(buttons,choice)=>buttons.find(n=>n.textContent===choice).click(),choice);
      }
      assert.deepEqual(await phone.$$eval('.wf-model-chip[aria-pressed="true"]',buttons=>buttons.map(n=>n.textContent)),['高','快速']);
      await phone.$eval('.wf-model-picker',n=>Promise.all(n.getAnimations().map(animation=>animation.finished)));
      await phone.screenshot({path:path.join(out,'phone-chatgpt-model-options.png')});
      await phone.click('.wf-model-footer .wf-primary');
      assert.equal(await phone.evaluate(()=>document.activeElement.dataset.wfFocus),'model','model selection restores focus after its label changes');
      assert.equal(await phone.evaluate(()=>document.activeElement.closest('.wf-step')?.dataset.stepId),'plan','focus returns to the selected step');
      assert.match(await phone.$eval(modelTrigger,n=>n.textContent),/手机选择模型 · 高 · 快速/);
      await phone.click(modelTrigger);
      await phone.waitForSelector('.wf-model-choice[data-model="basic-model"]');
      assert.deepEqual(await phone.$$eval('.wf-model-chip[aria-pressed="true"]',buttons=>buttons.map(n=>n.textContent)),['高','快速']);
      await phone.click('.wf-model-choice[data-model="basic-model"]');
      assert.equal(await phone.$('.wf-model-group'),null,'a model-only entry has no extra controls');
      await phone.click('.wf-model-footer button');
      assert.equal(await phone.evaluate(()=>lingerWorkflows.state.definition.steps[0].target.effort),'high','cancel preserves the configured step');
      await phone.$$eval('.wf-step-fold',folds=>folds[0].open=false);
      await phone.evaluate(()=>{window.fetch=(url,options)=>options?.body&&JSON.parse(options.body).action==='sessions'?new Promise(resolve=>window.__finishSlowSessions=()=>resolve(new Response(JSON.stringify([])))):__workflowFetch(url,options);});await phone.$$eval('.wf-step',cards=>[...cards[1].querySelectorAll('button')].find(n=>n.getAttribute('aria-label')?.startsWith('会话：')).click());await phone.waitForSelector('.wf-menu [role="status"]');await phone.goBack();assert.equal(await phone.$('.wf-menu'),null,'browser back closes a loading session menu');assert.equal(await phone.$$eval('.wf-step',cards=>[...cards[1].querySelectorAll('button')].find(n=>n.getAttribute('aria-label')?.startsWith('会话：')).getAttribute('aria-expanded')),'false','closing a loading menu resets accessibility state');await phone.evaluate(async()=>{__finishSlowSessions();window.fetch=__workflowFetch;await new Promise(requestAnimationFrame);});assert.equal(await phone.$('.wf-menu'),null,'late session choices stay dismissed');
      await phone.$$eval('.wf-step',cards=>[...cards[1].querySelectorAll('button')].find(n=>n.getAttribute('aria-label')?.startsWith('会话：')).click());await phone.waitForSelector('.wf-menu [role="option"]');await phone.$$eval('.wf-menu button',buttons=>buttons.find(n=>n.textContent==='已有执行会话').click());assert.equal(await phone.evaluate(()=>lingerWorkflows.state.definition.steps[1].target.sessionId),'grok-existing');
      await phone.evaluate(()=>{window.fetch=(url,options)=>options?.body&&JSON.parse(options.body).action==='preview'?new Promise(resolve=>window.__finishSlowPreview=()=>resolve(new Response(JSON.stringify({prompt:'late preview'})))):__workflowFetch(url,options);});await phone.$$eval('.wf-body button',buttons=>buttons.find(n=>n.textContent==='预览交接').click());await phone.waitForSelector('.wf-reader [role="status"]');assert.equal(await phone.evaluate(()=>lingerWorkflows.state.busy),false,'preview loading cannot lock the editor');await phone.mouse.click(1,1);assert.equal(await phone.$('.wf-reader'),null,'tap on backdrop cancels preview');await phone.evaluate(async()=>{__finishSlowPreview();window.fetch=__workflowFetch;await new Promise(requestAnimationFrame);});assert.equal(await phone.$('.wf-reader'),null,'late preview cannot reopen after cancellation');
      await phone.$$eval('.wf-body button',buttons=>buttons.find(n=>n.textContent==='预览交接').click());await phone.waitForFunction(()=>document.querySelector('.wf-reader')?.textContent.includes('phone handoff preview'));assert.match(await phone.$eval('.wf-reader',n=>n.textContent),/phone handoff preview/);await phone.keyboard.press('Escape');
      await phone.$$eval('button',buttons=>buttons.find(n=>n.textContent==='保存模板').focus());await phone.$$eval('button',buttons=>buttons.find(n=>n.textContent==='保存模板').click());await phone.waitForFunction(()=>lingerWorkflows.state.definition.revision===1&&!lingerWorkflows.state.busy&&!lingerWorkflows.state.loading);assert.equal(await phone.evaluate(()=>document.activeElement.textContent),'保存模板','saving preserves the action button focus');
      await phone.reload();await phone.click('#workflow-launch');await phone.waitForSelector('.wf-phone-list');await phone.click('.wf-phone-list .wf-nav-item');await phone.waitForSelector('.wf-step');assert.equal(await phone.evaluate(()=>lingerWorkflows.state.definition.name),'手机创建模板','saved template survives reload');
      assert.deepEqual(await phone.evaluate(()=>{
        const {model,effort,modelParams}=lingerWorkflows.state.definition.steps[0].target;
        return {model,effort,modelParams};
      }),{model:'phone-model',effort:'high',modelParams:[{id:'serviceTier',value:'priority'}]});
      assert.equal(await phone.$eval(projectTrigger+' small',n=>n.textContent),'D:/team-b/phone-project','saved path survives a reload even when a group is absent');
      assert.equal(await phone.$eval(branchTrigger,n=>n.textContent),'feature/review');
      await fill('工作流名称','手机编辑模板');await phone.$$eval('button',buttons=>buttons.find(n=>n.textContent==='保存模板').click());await phone.waitForFunction(()=>lingerWorkflows.state.definition.revision===2);
      await fill('工作流名称','尚未保存的手机修改');phone.once('dialog',dialog=>dialog.dismiss());await phone.click('[data-wf-back]');assert.equal(await phone.evaluate(()=>lingerWorkflows.state.phoneScreen),'detail','cancelled back keeps phone draft');
      phone.once('dialog',dialog=>dialog.accept());await phone.click('[data-wf-back]');await phone.waitForSelector('.wf-phone-list');assert.equal(await phone.evaluate(()=>lingerWorkflows.state.definition.name),'手机编辑模板','confirmed back discards only unsaved edits');
      await phone.click('.wf-phone-list .wf-nav-item');await phone.waitForSelector('.wf-step');await phone.click('[aria-label="模板操作"]');await phone.goBack();await phone.waitForFunction(()=>!document.querySelector('.wf-action-sheet'));assert.equal(await phone.evaluate(()=>lingerWorkflows.state.phoneScreen),'detail','browser back dismisses the sheet first');
      await fill('工作流名称','浏览器返回前的草稿');phone.once('dialog',dialog=>dialog.dismiss());await phone.goBack();assert.equal(await phone.evaluate(()=>lingerWorkflows.state.phoneScreen),'detail','cancelled browser back preserves draft');
      phone.once('dialog',dialog=>dialog.accept());await phone.goBack();await phone.waitForSelector('.wf-phone-list');assert.equal(await phone.evaluate(()=>lingerWorkflows.state.definition.name),'手机编辑模板','browser back discards only after confirmation');assert.equal(await phone.evaluate(()=>window.__underlyingPops),0,'workflow back must not navigate the underlying chat');
      await phone.screenshot({path:path.join(out,'phone-template-list.png')});await phone.click('[data-wf-tab="runs"]');await phone.waitForSelector('.wf-phone-list .wf-nav-item');await phone.click('[data-wf-tab="templates"]');await phone.click('.wf-phone-list .wf-nav-item');await phone.waitForSelector('.wf-step');
      for(let reopen=0;reopen<3;reopen++){
        await phone.click('[aria-label="模板操作"]');await phone.waitForSelector('.wf-action-sheet');
        assert.deepEqual(await phone.$$eval('.wf-action-sheet button',buttons=>buttons.map(n=>n.textContent)),['','复制','删除模板'],'bottom sheet actions survive dismissing');
        await phone.focus('.wf-action-sheet .wf-sheet-handle');await phone.keyboard.press('Enter');
        await phone.waitForSelector('.wf-action-sheet',{hidden:true});
        assert.equal(await phone.evaluate(()=>document.activeElement.getAttribute('aria-label')),'模板操作');
      }
      await phone.click('[aria-label="模板操作"]');await phone.waitForSelector('.wf-action-sheet');await phone.screenshot({path:path.join(out,'phone-template-actions.png')});await phone.$$eval('.wf-action-sheet button',buttons=>buttons.find(n=>n.textContent==='复制').click());await phone.$$eval('button',buttons=>buttons.find(n=>n.textContent==='保存模板').click());await phone.waitForFunction(()=>lingerWorkflows.state.definition.revision===1);assert.equal(phoneTemplates.length,2,'copy saves separately');
      for(const [width,height] of [[320,568],[390,844],[844,390],[932,430]]){await phone.setViewport({width,height,isMobile:true});await phone.waitForFunction(()=>Math.abs(document.querySelector('#linger-workflows').getBoundingClientRect().height-visualViewport.height)<2);assert.ok(await phone.evaluate(()=>document.documentElement.scrollWidth<=innerWidth&&document.querySelector('.wf-body').scrollWidth<=document.querySelector('.wf-body').clientWidth),'phone editor fits '+width);assert.ok(await phone.$eval('.wf-body',n=>n.clientWidth>=innerWidth-32),'phone editor uses landscape width');assert.equal(await phone.$eval('.wf-editor-actions',n=>getComputedStyle(n).display),'flex','phone footer survives rotation');}
      await phone.setViewport({width:844,height:390,isMobile:true});await phone.$$eval('.wf-body button',buttons=>buttons.find(n=>n.textContent.startsWith('模型：')).click());await phone.waitForSelector('.wf-model-picker');await phone.$eval('.wf-model-picker',n=>Promise.all(n.getAnimations().map(animation=>animation.finished)));assert.ok(await phone.$eval('.wf-model-picker',n=>{const r=n.getBoundingClientRect();return r.top>=0&&r.bottom<=innerHeight&&r.left>=0&&r.right<=innerWidth;}),'model picker fits the short landscape viewport');await phone.keyboard.press('Escape');await phone.waitForSelector('.wf-model-picker',{hidden:true});
      await phone.$eval('.wf-settings',n=>n.open=false);await phone.setViewport({width:390,height:844,isMobile:true});
      await phone.evaluate(()=>{Object.defineProperty(visualViewport,'height',{configurable:true,value:430});Object.defineProperty(visualViewport,'offsetTop',{configurable:true,value:12});visualViewport.dispatchEvent(new Event('resize'));});
      assert.ok(await phone.$eval('.wf-editor-actions',n=>n.getBoundingClientRect().bottom<=443),'action bar fits the simulated visual viewport');
      await phone.evaluate(()=>{delete visualViewport.height;delete visualViewport.offsetTop;visualViewport.dispatchEvent(new Event('resize'));});
      await phone.$eval('.wf-body',n=>n.scrollTop=n.scrollHeight);
      assert.ok(await phone.$eval('.wf-editor-actions',n=>{const r=n.getBoundingClientRect();return r.top>=0&&r.bottom<=innerHeight&&n.contains(document.elementFromPoint(r.x+r.width/2,r.y+r.height/2));}),'phone action bar stays visible and clickable while scrolling');
      await phone.$eval('.wf-body',n=>n.scrollTop=0);
      await phone.screenshot({path:path.join(out,'phone-editor.png')});
      await phone.click('.wf-step-summary');await phone.screenshot({path:path.join(out,'phone-editor-expanded.png')});await phone.click('.wf-step-fold[open]>.wf-step-summary');
      await fill('工作流名称','占用时编辑的模板');await fill('这次要完成的任务','从手机启动');
      const clickAction=label=>phone.$$eval('.wf-editor-actions button',(buttons,label)=>buttons.find(n=>n.textContent===label).click(),label);
      const draft=await phone.evaluate(()=>lingerWorkflows.state.definition),previousRun=phoneRun;
      const startCount=()=>phoneCalls.filter(call=>call.action==='start').length;
      for(const [code,detail] of [
        ['workflow_writer_busy:team','「管理已有独立开发任务」'],
        ['runtime_error: workflow_writer_busy:autonomy','「按目标执行」'],
        ['autonomy_resource_busy','运行所需资源仍被占用']
      ]){
        phoneStartConflict=code;
        const before=startCount();
        await clickAction('开始运行');
        await phone.waitForFunction(detail=>!lingerWorkflows.state.busy&&document.querySelector('.wf-notice').textContent.includes(detail),{},detail);
        const message=await phone.$eval('.wf-notice',n=>n.textContent);
        assert.match(message,/工作流未启动/);assert.match(message,/可先保存模板/);
        assert.ok(!message.includes(code),'the alert hides internal error codes');
        assert.equal(startCount(),before+1,'a rejected start makes one request');
        assert.equal(phoneRun,previousRun,'a rejected start leaves the previous run alone');
        assert.equal(await phone.$('.wf-timeline'),null);
        assert.deepEqual(await phone.evaluate(()=>lingerWorkflows.state.definition),draft,'busy errors preserve the edited template');
        assert.equal(await phone.evaluate(()=>lingerWorkflows.state.requirement),'从手机启动','busy errors preserve the task');
      }
      const rejectedStarts=startCount();
      await clickAction('保存模板');
      await phone.waitForFunction(revision=>!lingerWorkflows.state.busy&&lingerWorkflows.state.definition.revision===revision+1,{},draft.revision);
      assert.equal(phoneTemplates.find(t=>t.id===draft.id).name,draft.name,'the template can be saved while execution is busy');
      phoneStartConflict=null;
      await phone.evaluate(()=>lingerWorkflows.refresh());
      assert.equal(startCount(),rejectedStarts,'saving and refreshing do not retry execution');
      assert.equal(phoneRun,previousRun);
      await clickAction('开始运行');await phone.waitForSelector('.wf-timeline');assert.equal(phoneCalls.at(-1).action,'start');
      assert.equal(startCount(),rejectedStarts+1,'manual retry starts exactly once');assert.equal(phoneRun.requirement,'从手机启动');
      assert.equal(phoneCalls.at(-1).definition.workspace,'D:/team-b/phone-project','development receives the selected group directory');
      assert.equal(phoneCalls.at(-1).definition.branch,'feature/review','start uses the saved local branch');
      assert.equal(phoneCalls.at(-1).definition.steps[0].target.effort,'high');
      assert.deepEqual(phoneCalls.at(-1).definition.steps[0].target.modelParams,[{id:'serviceTier',value:'priority'}]);
      await phone.waitForFunction(()=>!lingerWorkflows.state.busy&&!lingerWorkflows.state.loading);
      const beforePollTop=await phone.evaluate(()=>{
        const top=document.querySelector('.wf-body').getBoundingClientRect().top;
        window.__workflowReads=[];
        window.lingerMobileApi=(endpoint,payload,options)=>new Promise((resolve,reject)=>{
          __workflowReads.push({background:options?.background===true,showNetworkProgress:options?.showNetworkProgress,resolve,reject});
        });
        window.__firstPoll=window.__workflowPoll();
        window.__workflowPoll();
        return top;
      });
      assert.equal(await phone.evaluate(()=>__workflowReads.length),1,'background polling does not overlap an in-flight overview');
      assert.equal(await phone.$eval('[data-wf-refresh]',n=>n.dataset.state),'idle','automatic refresh leaves the control idle');
      assert.equal(await phone.$eval('.wf-columns',n=>n.getAttribute('aria-busy')),'false','automatic refresh does not mark the content busy');
      assert.equal(await phone.$eval('.wf-body',n=>n.getBoundingClientRect().top),beforePollTop,'automatic refresh keeps the detail layout steady');
      assert.equal(await phone.evaluate(()=>__workflowReads[0].background),true,'polling opts out of the mobile network indicator');
      phoneRun={...phoneRun,revision:phoneRun.revision+1,currentStep:1};
      await phone.evaluate(async run=>{
        const {templates,catalog}=lingerWorkflows.state;
        __workflowReads[0].resolve({templates,runs:[run],catalog});
        await __firstPoll;
      },phoneRun);
      await phone.waitForFunction(()=>document.querySelectorAll('.wf-timeline li')[1]?.classList.contains('on'));
      await phone.evaluate(async()=>{
        const pending=window.__workflowPoll();
        __workflowReads[1].reject(Error('fixture_background_offline'));
        await pending;
      });
      assert.equal(await phone.$eval('.wf-notice',n=>n.hidden),true,'background network failure keeps the last loaded detail visible');
      assert.equal(await phone.$eval('.wf-timeline li.on strong',n=>n.textContent),phoneRun.definition.steps[1].name);
      await phone.focus('[data-wf-refresh]');
      await phone.keyboard.press('Enter');
      await phone.waitForFunction(()=>__workflowReads.length===3);
      assert.ok(await phone.$eval('[data-wf-refresh]',n=>n.dataset.state==='loading'&&n===document.activeElement&&n.getAttribute('aria-disabled')==='true'),'loading is visible on the focused control');
      assert.equal(await phone.$eval('.wf-body',n=>n.getBoundingClientRect().top),beforePollTop,'manual refresh does not add a toolbar row');
      await phone.keyboard.press('Enter');
      assert.equal(await phone.evaluate(()=>__workflowReads.length),3,'repeated activation does not send a second refresh');
      assert.equal(await phone.evaluate(()=>__workflowReads[2].background),false,'manual refresh retains foreground error feedback');
      assert.equal(await phone.evaluate(()=>__workflowReads[2].showNetworkProgress),false,'manual refresh skips the header network indicator');
      await phone.evaluate(()=>__workflowReads[2].reject(Error('fixture_manual_refresh_failed')));
      await phone.waitForFunction(()=>!lingerWorkflows.state.loading&&!document.querySelector('.wf-notice').hidden);
      assert.equal(await phone.$eval('.wf-notice',n=>n.textContent),'fixture_manual_refresh_failed','manual refresh errors are visible');
      await phone.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'reduce'}]);
      await phone.click('[data-wf-refresh][data-state="error"]');
      await phone.waitForFunction(()=>__workflowReads.length===4);
      assert.equal(await phone.$('.wf-refresh-spinner'),null,'manual refresh keeps its toolbar icon static');
      await phone.evaluate(()=>{
        const {templates,runs,catalog}=lingerWorkflows.state;
        __workflowReads[3].resolve({templates,runs,catalog});
        delete window.lingerMobileApi;
      });
      await phone.waitForSelector('[data-wf-refresh][data-state="success"]');
      assert.equal(await phone.$eval('.wf-notice',n=>n.hidden),true,'successful retry clears the error');
      await phone.waitForSelector('[data-wf-refresh][data-state="idle"]');
      await phone.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'no-preference'}]);


      await phone.evaluate(()=>Object.defineProperty(navigator,'clipboard',{configurable:true,value:undefined}));
      if(!await phone.$eval('.wf-run-steps',n=>n.open))await phone.click('.wf-run-steps > summary');
      if(!await phone.$eval('.wf-run-step-detail',n=>n.open))await phone.click('.wf-run-step-detail > summary');
      await phone.click('.wf-run-step-detail[open] [data-wf-focus^="copy-artifact-"]');await phone.waitForSelector('.wf-copy-text');assert.ok(await phone.$eval('.wf-copy-text',n=>n.readOnly&&n.value.includes('script')),'LAN HTTP copy has a selectable fallback');await phone.keyboard.press('Escape');assert.equal(await phone.evaluate(()=>lingerWorkflows.state.phoneScreen),'detail','closing copy fallback retains the run');

      await phone.click('[data-wf-back]');await phone.click('.wf-phone-list .wf-nav-item');await phone.waitForSelector('.wf-step');const deleting=await phone.evaluate(()=>lingerWorkflows.state.definition.id);
      await phone.click('[aria-label="模板操作"]');phone.once('dialog',dialog=>dialog.dismiss());await phone.$$eval('.wf-action-sheet button',buttons=>buttons.find(n=>n.textContent==='删除模板').click());assert.ok(phoneTemplates.some(t=>t.id===deleting),'cancelled delete preserves template');
      await phone.click('[aria-label="模板操作"]');phone.once('dialog',dialog=>dialog.accept());await phone.$$eval('.wf-action-sheet button',buttons=>buttons.find(n=>n.textContent==='删除模板').click());await phone.waitForFunction(()=>!lingerWorkflows.state.busy&&lingerWorkflows.state.phoneScreen==='list');assert.ok(!phoneTemplates.some(t=>t.id===deleting));assert.equal(await phone.evaluate(()=>lingerWorkflows.state.error),'','null delete response is a success');assert.ok(!await phone.evaluate(id=>lingerWorkflows.state.templates.some(t=>t.id===id),deleting),'deleted template disappears from refreshed list');await phone.evaluate(()=>{lingerWorkflows.close();void lingerWorkflows.open();});await phone.waitForFunction(()=>lingerWorkflows.state.open&&!lingerWorkflows.state.loading);assert.equal(await phone.evaluate(()=>history.state?.lingerWorkflow),true,'rapid close/reopen preserves the browser-back guard');await phone.goBack();await phone.waitForFunction(()=>!lingerWorkflows.state.open);assert.equal(await phone.evaluate(()=>window.__underlyingPops),0,'back after rapid reopen does not navigate the chat');await phone.click('#workflow-launch');await phone.waitForSelector('.wf-phone-list');await phone.click('[data-wf-close]');await phone.waitForFunction(()=>!history.state?.lingerWorkflow);assert.equal(await phone.evaluate(()=>window.__underlyingPops),0,'explicit workflow close consumes only its own history entry');

      phoneTemplates=[{...template,id:'limit-check',steps:Array.from({length:64},(_,i)=>({id:'s-'+i,name:'步骤 '+i,role:'text',target:{engine:'chatgpt',model:null,mode:null,sessionId:null},instruction:'处理内容',inputs:i?['s-'+(i-1)]:[],repairTarget:null,confirmAfter:false}))}];await phone.goto(origin+'/phone#s=fixture-account');await phone.click('#workflow-launch');await phone.waitForFunction(()=>!lingerWorkflows.state.loading&&lingerWorkflows.state.templates.some(t=>t.id==='limit-check'));await phone.click('.wf-phone-list .wf-nav-item');await phone.waitForFunction(()=>document.querySelectorAll('.wf-step').length===64);assert.equal(await phone.$$eval('button',buttons=>buttons.find(n=>n.textContent==='＋ 添加步骤').disabled),true,'step limit is enforced before creating an unusable draft');
    }finally{phoneTemplates=[template];await context.close();}
  }
  {
    const context=await browser.createBrowserContext();
    try{
      phoneTemplates=[structuredClone(template)];const phone=await context.newPage();await phone.setViewport({width:390,height:844,isMobile:true});await phone.goto(origin+'/phone?k=fixture-token');await phone.click('#workflow-launch');await phone.waitForSelector('.wf-phone-list .wf-nav-item');await phone.click('.wf-phone-list .wf-nav-item');await phone.waitForSelector('.wf-step');
      phoneTemplates=[{...phoneTemplates[0],name:'电脑更新的模板',revision:2}];await phone.evaluate(()=>lingerWorkflows.refresh());assert.equal(await phone.evaluate(()=>lingerWorkflows.state.definition.name),'电脑更新的模板','refresh updates an unchanged selected template');
      await phone.click('.wf-settings>summary');await phone.evaluate(()=>{const input=[...document.querySelectorAll('.wf-field')].find(n=>n.querySelector('.wf-label')?.textContent==='工作流名称').querySelector('input');input.focus();input.setSelectionRange(3,3);});phoneTemplates=[{...phoneTemplates[0],name:'电脑再次更新',revision:3}];await phone.evaluate(()=>lingerWorkflows.refresh());assert.equal(await phone.evaluate(()=>document.activeElement.value),'电脑更新的模板','refresh preserves an active editor');assert.equal(await phone.evaluate(()=>document.activeElement.selectionStart),3,'refresh preserves the caret');
      await phone.evaluate(()=>{const input=document.activeElement;input.value='手机正在修改';input.dispatchEvent(new Event('input',{bubbles:true}));});assert.equal(await phone.evaluate(()=>lingerWorkflows.state.definition.name),'手机正在修改','typing after a deferred refresh still updates the live draft');await phone.click('[data-wf-refresh]');await phone.waitForFunction(()=>!lingerWorkflows.state.loading);assert.equal(await phone.evaluate(()=>lingerWorkflows.state.definition.name),'手机正在修改','external changes cannot overwrite a dirty draft');
    }finally{phoneTemplates=[template];await context.close();}
  }
  {
    const context=await browser.createBrowserContext();
    try{
      phoneRun={...run(template),status:'needs_input',createdAt:Date.now(),reason:'旧问题',currentStep:63};phoneRun.definition={...template,steps:Array.from({length:64},(_,i)=>({...template.steps[0],id:'q-step-'+i,name:'步骤 '+(i+1),role:'text',inputs:[]}))};phoneRun.attempts[0].stepIndex=63;phoneRun.attempts[0].dispatchId='question-one';const phone=await context.newPage();await phone.setViewport({width:390,height:844,isMobile:true});await phone.goto(origin+'/phone?k=fixture-token');await phone.click('#workflow-launch');await phone.waitForSelector('[data-wf-tab="runs"]');await phone.click('[data-wf-tab="runs"]');await phone.click('.wf-phone-list .wf-nav-item');await phone.waitForSelector('[data-wf-answer]');assert.ok(await phone.$eval('[data-wf-answer]',n=>{const r=n.getBoundingClientRect();return r.top>=0&&r.bottom<=innerHeight&&r.top<document.querySelector('.wf-run-steps').getBoundingClientRect().top;}),'answer input is visible before a 64-step timeline');assert.equal(await phone.$eval('.wf-run-steps',n=>n.open),false,'long progress defaults to a compact disclosure');await phone.$eval('[data-wf-answer]',n=>{n.focus();n.value='旧问题的答案';n.dispatchEvent(new Event('input',{bubbles:true}));window.__oldAnswerSubmit=[...document.querySelectorAll('button')].find(n=>n.textContent==='提交并重试当前步骤');});
      const answersBefore=phoneCalls.filter(c=>c.action==='answer').length;phoneRun={...phoneRun,revision:2,reason:'新问题',attempts:[{...phoneRun.attempts[0],dispatchId:'question-two'}]};await phone.evaluate(()=>lingerWorkflows.refresh());assert.equal(await phone.$eval('.wf-reason',n=>n.textContent),'新问题','question changes are rendered even while the answer is focused');assert.equal(await phone.$eval('[data-wf-answer]',n=>n.value),'','old answer is not copied into a new question');
      await phone.click('.wf-answer-drafts details > summary');
      await phone.waitForSelector('.wf-answer-drafts details[open] .linger-artifact-article',{visible:true});
      assert.match(await phone.$eval('.wf-answer-drafts details[open]',n=>n.innerText),/旧问题的答案/,'old answer remains recoverable');
      await phone.evaluate(()=>__oldAnswerSubmit.click());await phone.waitForFunction(()=>lingerWorkflows.state.error.includes('问题状态已经变化'));assert.equal(phoneCalls.filter(c=>c.action==='answer').length,answersBefore,'stale submit handler cannot post to a new question');
      await phone.$eval('[data-wf-answer]',n=>{n.value='当前输入';n.dispatchEvent(new Event('input',{bubbles:true}));});await phone.$$eval('.wf-answer-drafts button',buttons=>buttons.find(n=>n.textContent==='追加到当前输入').click());assert.equal(await phone.$eval('[data-wf-answer]',n=>n.value),'当前输入\n\n旧问题的答案','manual recovery appends without overwriting new input');assert.equal(phoneCalls.filter(c=>c.action==='answer').length,answersBefore,'recovering a draft never submits it');await phone.$$eval('button',buttons=>buttons.find(n=>n.textContent==='提交并重试当前步骤').click());await phone.waitForFunction(()=>!lingerWorkflows.state.busy);assert.equal(phoneCalls.filter(c=>c.action==='answer').at(-1).text,'当前输入\n\n旧问题的答案');
      phoneRun={...phoneRun,status:'needs_input',revision:phoneRun.revision+1,createdAt:Date.now(),reason:'另一个问题',attempts:[{...phoneRun.attempts[0],dispatchId:'question-three'}]};await phone.evaluate(()=>lingerWorkflows.refresh());await phone.waitForSelector('[data-wf-answer]');await phone.$eval('[data-wf-answer]',n=>{n.value='希望保留的补充信息';n.dispatchEvent(new Event('input',{bubbles:true}));});await phone.$$eval('button',buttons=>buttons.find(n=>n.textContent==='停止并接管').click());await phone.waitForFunction(()=>!lingerWorkflows.state.busy);assert.equal(phoneCalls.at(-1).action,'takeover');assert.equal(phoneCalls.at(-1).text,null,'non-answer controls never send an unsent answer');
      await phone.click('.wf-answer-drafts details > summary');
      await phone.waitForSelector('.wf-answer-drafts details[open] .linger-artifact-article',{visible:true});
      assert.match(await phone.$eval('.wf-answer-drafts details[open]',n=>n.innerText),/希望保留的补充信息/,'stopping does not erase unsent text');
      const firstRun=structuredClone(phoneRun);await phone.click('[data-wf-back]');phoneRun={...run(template),id:'other-run',status:'needs_input',createdAt:Date.now(),reason:'另一个运行的问题'};phoneRun.attempts[0].dispatchId='other-question';await phone.evaluate(()=>lingerWorkflows.refresh());await phone.click('.wf-phone-list .wf-nav-item');await phone.waitForSelector('[data-wf-answer]');assert.equal(await phone.$eval('[data-wf-answer]',n=>n.value),'','another run cannot inherit the old answer');await phone.$eval('[data-wf-answer]',n=>{n.value='第二个运行的草稿';n.dispatchEvent(new Event('input',{bubbles:true}));});const secondRun=structuredClone(phoneRun);
      await phone.click('[data-wf-back]');phoneRun={...firstRun,status:'needs_input',revision:firstRun.revision+1};await phone.evaluate(()=>lingerWorkflows.refresh());await phone.click('.wf-phone-list .wf-nav-item');await phone.waitForSelector('[data-wf-answer]');assert.equal(await phone.$eval('[data-wf-answer]',n=>n.value),'希望保留的补充信息','returning to the same question restores its own draft');await phone.click('[data-wf-back]');phoneRun=secondRun;await phone.evaluate(()=>lingerWorkflows.refresh());await phone.click('.wf-phone-list .wf-nav-item');await phone.waitForSelector('[data-wf-answer]');assert.equal(await phone.$eval('[data-wf-answer]',n=>n.value),'第二个运行的草稿','run drafts stay isolated');
      await phone.click('[data-wf-close]');await phone.waitForFunction(()=>!history.state?.lingerWorkflow);await phone.click('#workflow-launch');await phone.waitForSelector('[data-wf-answer]');assert.equal(await phone.$eval('[data-wf-answer]',n=>n.value),'第二个运行的草稿','closing the overlay does not discard an answer');
    }finally{await context.close();phoneRun=run(template);}
  }
  page=await browser.newPage();await page.setViewport({width:1280,height:900});await page.goto(origin+'/desktop');await page.click('#workflow-launch');await page.waitForSelector('.wf-step');
  await page.$$eval('.wf-step',cards=>[...cards[2].querySelectorAll('button')].find(n=>n.textContent==='Review').click());
  await page.$$eval('.wf-menu button',buttons=>buttons.find(n=>n.textContent==='文本处理').click());
  assert.equal(await page.evaluate(()=>lingerWorkflows.state.definition.steps[2].repairTarget),null,'changing Review to text must clear the hidden repair edge');
  page.once('dialog',dialog=>dialog.dismiss());await page.$$eval('.wf-nav-item',buttons=>buttons[0].click());assert.equal(await page.evaluate(()=>lingerWorkflows.state.definition.steps[2].role),'text','cancelled navigation retains unsaved edits');
  page.once('dialog',dialog=>dialog.accept());await page.$$eval('.wf-nav-item',buttons=>buttons[0].click());await page.waitForFunction(()=>lingerWorkflows.state.definition.steps[2].role==='review');
  await page.evaluate(()=>{const original=__TAURI_INTERNALS__.invoke;__TAURI_INTERNALS__.invoke=async(cmd,args)=>{if(cmd==='workflow_save')await new Promise(resolve=>window.__releaseSave=resolve);return original(cmd,args);};});
  await page.$$eval('button',buttons=>buttons.find(n=>n.textContent==='保存模板').click());await page.waitForFunction(()=>typeof window.__releaseSave==='function');assert.equal(await page.$$eval('.wf-nav button',buttons=>buttons.every(b=>b.disabled)),true,'navigation must be locked during persistence');assert.equal(await page.$eval('.wf-body input',n=>n.disabled),true,'editing must be locked during persistence');await page.evaluate(()=>window.__releaseSave());await page.waitForFunction(()=>!lingerWorkflows.state.busy);
  await page.$eval('.wf-body',n=>n.scrollTop=0);await page.screenshot({path:path.join(out,'desktop-editor-top.png')});await page.evaluate(()=>document.documentElement.dataset.theme='light');await page.screenshot({path:path.join(out,'desktop-editor-light.png')});await page.evaluate(()=>delete document.documentElement.dataset.theme);
  await page.$$eval('.wf-step',cards=>[...cards[1].querySelectorAll('button')].find(n=>n.textContent.startsWith('模型：')).click());await page.waitForSelector('.wf-picker');assert.equal(await page.$eval('.wf-panel',n=>n.inert),true,'model selection must block background pointer and keyboard interaction');await page.keyboard.press('Escape');assert.equal(await page.$eval('.wf-panel',n=>n.inert),false,'closing picker restores background interaction');
  await page.evaluate(()=>{const input=[...document.querySelectorAll('.wf-field')].find(n=>n.querySelector('.wf-label')?.textContent==='工作流名称').querySelector('input');input.value='未保存的新名称';input.dispatchEvent(new Event('input',{bubbles:true}));});page.once('dialog',dialog=>dialog.accept());await page.$eval('[data-wf-close]',n=>n.click());await page.waitForFunction(()=>!lingerWorkflows.state.open);await page.click('#workflow-launch');await page.waitForFunction(()=>lingerWorkflows.state.open);assert.equal(await page.evaluate(()=>lingerWorkflows.state.definition.name),'计划与实现','confirmed discard must actually discard changes on close');
  // An external drag with no step payload must not be parsed as step zero.
  await page.evaluate(()=>{const dataTransfer=new DataTransfer();dataTransfer.setData('text/plain','external');document.querySelectorAll('.wf-step')[2].dispatchEvent(new DragEvent('drop',{dataTransfer,bubbles:true,cancelable:true}));});assert.equal(await page.evaluate(()=>lingerWorkflows.state.definition.steps[0].id),'plan');
  await page.evaluate(()=>{lingerWorkflows.state.run={...window.__runs[0],...{id:'stop-fixture',requirement:'验证投递期间的停止保护',definition:lingerWorkflows.state.definition,status:'stopping',attempts:[{stepIndex:0,status:'cancel_requested',outbox:'dispatching',prompt:'in progress'}]}};lingerWorkflows.state.mode='run';return lingerWorkflows.refresh();});assert.equal(await page.$$eval('button',buttons=>buttons.find(n=>n.textContent==='我已核对：确已停止').disabled),true,'in-progress sends cannot be manually released');
  await page.setViewport({width:720,height:640});assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),'compact desktop has no horizontal overflow');await page.screenshot({path:path.join(out,'desktop-compact.png')});await page.close();
  await checkWorkflowDraftPersistence(browser,origin);
  console.log('Workflow draft persistence passed: failed start, reload recovery, save/start/abandon, corrupt JSON, account isolation, and desktop reload.');
  console.log('workflow UI passed: desktop editor/save/start, client capability, role changes, unsaved drafts, busy navigation, external drag, handoff escaping, preserved results, nested keyboard focus, pause/resume, safe stop confirmation, phone auth/revision/control, single overview, responsive layout, repeated action sheets, null delete responses, portrait/landscape, visual viewport, browser-back draft protection, slow catalog cancellation/retry, long lists, validation focus, dependency-safe reorder, stable focus, cancellable preview, step limit, stale read rejection, non-overlapping polling, queued native events, question-scoped answer drafts and input-first run details');console.log('screenshots: '+out);
 }finally{await browser.close();await new Promise(r=>server.close(r));}
})().catch(error=>{console.error(error.stack);process.exitCode=1;server.close();});
