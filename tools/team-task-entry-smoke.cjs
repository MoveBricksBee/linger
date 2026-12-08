// Actual shared assets in independent Edge fixtures. No native client/model calls.
// --creation-only covers creation menus and read-only legacy workbench open/close.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path'),os=require('node:os'),http=require('node:http');
const {spawn}=require('node:child_process');
const puppeteer=require(path.join(os.tmpdir(),'linger-mobile-probe/node_modules/puppeteer-core'));
const root=path.resolve(__dirname,'..'),out=fs.mkdtempSync(path.join(os.tmpdir(),'linger-team-entry-'));
const creationOnly=process.argv.includes('--creation-only');
const assets=path.join(root,'frontend/assets');let browser,mock;
const watchdog=setTimeout(()=>{console.error('Team entry fixture exceeded 55 seconds');process.exitCode=1;browser?.close().catch(()=>{});mock?.kill();desktop.close();},55000);
const desktop=http.createServer((req,res)=>{
 const p=new URL(req.url,'http://localhost').pathname;
 if(p.startsWith('/assets/')){const file=path.join(assets,path.basename(p));res.setHeader('content-type',p.endsWith('.css')?'text/css':'text/javascript');res.end(fs.readFileSync(file));return;}
 res.setHeader('content-type','text/html');res.end(`<!doctype html><meta charset="utf-8"><link rel="stylesheet" href="/assets/linger-dev-teams.css"><style>body{margin:0;padding:24px;background:#141925;color:white}button{padding:12px;margin:8px}#outside{position:absolute;right:30px;top:30px}</style><button class="linger-ui-sidebar__new-session">新建会话</button><button class="linger-ui-sidebar__empty-create">新建会话</button><button class="group-add">项目＋</button><button id="outside">其他区域</button><script>window.__TAURI_INTERNALS__={};window.calls={conversation:0,project:0,workflow:0,team:0};document.querySelector('.linger-ui-sidebar__new-session').onclick=()=>calls.conversation++;document.querySelector('.linger-ui-sidebar__empty-create').onclick=()=>calls.conversation++;document.querySelector('.group-add').onclick=()=>calls.project++;window.lingerWorkflows={open:()=>calls.workflow++};window.lingerDevTeams={open:()=>calls.team++};</script><script src="/assets/linger-create-modes.js"></script>`);
});
const settle=page=>page.waitForSelector('#linger-dev-teams .dt-panel[aria-busy="false"]');
async function clickText(page,text,scope='#linger-dev-teams'){
 await page.$$eval(scope+' button',(buttons,text)=>{const b=buttons.find(b=>b.textContent===text);if(!b)throw Error('Missing button '+text+'; available='+buttons.map(n=>n.textContent).join('|'));if(b.disabled)throw Error('Disabled '+text);b.click();},text);
}
async function fill(page,label,value){await page.$eval(`[data-dt-focus="${label}"]`,(el,value)=>{el.value=value;el.dispatchEvent(new Event('input',{bubbles:true}));},value);}
async function startMock(){
 mock=spawn(process.execPath,[path.join(__dirname,'mobile-ui-mock.cjs')],{env:{...process.env,LINGER_MOBILE_MOCK_PORT:'0'},windowsHide:true,stdio:['ignore','pipe','pipe']});
 return new Promise((resolve,reject)=>{let text='';const timer=setTimeout(()=>reject(Error('Mock startup '+text)),10000);mock.once('error',reject);mock.stderr.on('data',b=>text+=b);mock.stdout.on('data',b=>{text+=b;const m=text.match(/http:\/\/127\.0\.0\.1:\d+/);if(m){clearTimeout(timer);resolve(m[0]);}});});
}
(async()=>{
 await new Promise(r=>desktop.listen(0,'127.0.0.1',r));const origin=await startMock();
 browser=await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true,args:['--no-first-run','--disable-gpu']});
 const page=await browser.newPage(),errors=[];page.setDefaultTimeout(10000);page.on('pageerror',e=>errors.push(e.message));
 await page.setViewport({width:1100,height:800});await page.goto('http://127.0.0.1:'+desktop.address().port);
 await page.hover('.linger-ui-sidebar__new-session');await new Promise(r=>setTimeout(r,35));
 assert.equal(await page.$('#linger-desktop-create-menu'),null,'Brief pointer passes do not open the creation menu');
 await page.mouse.move(750,500);await new Promise(r=>setTimeout(r,150));
 assert.equal(await page.$('#linger-desktop-create-menu'),null,'Leaving cancels a pending hover open');
 await page.hover('.linger-ui-sidebar__new-session');await page.waitForSelector('#linger-desktop-create-menu');
 assert.deepEqual(await page.$$eval('[role="menuitem"]',n=>n.map(n=>n.querySelector('strong').textContent)),['普通会话','工作流']);
 assert.equal(await page.$('[data-create-mode="team"]'),null,'team-task creation is removed even when the legacy module is loaded');
 const rect=await page.$eval('[data-create-mode="workflow"]',n=>{const r=n.getBoundingClientRect();return {x:r.x+r.width/2,y:r.y+r.height/2};});
 await page.mouse.move(rect.x,rect.y,{steps:10});await new Promise(r=>setTimeout(r,250));assert.ok(await page.$('#linger-desktop-create-menu'),'moving from trigger into menu keeps it open');
 await page.screenshot({path:path.join(out,'desktop-menu.png')});
 await page.click('[data-create-mode="workflow"]');assert.equal(await page.evaluate(()=>calls.workflow),1);
 await page.click('.linger-ui-sidebar__new-session');assert.ok(await page.$('#linger-desktop-create-menu'));await page.click('.linger-ui-sidebar__new-session');assert.equal(await page.$('#linger-desktop-create-menu'),null,'second click closes pinned menu');
 await page.focus('.linger-ui-sidebar__new-session');await page.keyboard.press('ArrowDown');await page.keyboard.press('ArrowDown');await page.keyboard.press('Enter');assert.equal(await page.evaluate(()=>calls.workflow),2);
 await page.focus('.linger-ui-sidebar__empty-create');await page.keyboard.press('ArrowUp');assert.equal(await page.evaluate(()=>document.activeElement.dataset.createMode),'workflow');await page.keyboard.press('Escape');assert.equal(await page.evaluate(()=>document.activeElement.className),'linger-ui-sidebar__empty-create');
 await page.click('.linger-ui-sidebar__empty-create');await page.click('[data-create-mode="conversation"]');assert.equal(await page.evaluate(()=>calls.conversation),1,'normal conversation callback fires exactly once');
 await page.click('.group-add');assert.equal(await page.evaluate(()=>calls.project),1);assert.equal(await page.$('#linger-desktop-create-menu'),null,'project plus preserves its direct context');
 await page.click('.linger-ui-sidebar__new-session');await page.click('#outside');assert.equal(await page.$('#linger-desktop-create-menu'),null);
 await page.evaluate(()=>document.querySelector('.linger-ui-sidebar__new-session').disabled=true);await page.hover('.linger-ui-sidebar__new-session');assert.equal(await page.$('#linger-desktop-create-menu'),null);
 assert.equal(await page.evaluate(()=>calls.team),0,'new-session interactions never open the legacy team workbench');
 await page.screenshot({path:path.join(out,'desktop.png')});await page.close();

 const phone=await browser.newPage();phone.setDefaultTimeout(10000);phone.on('pageerror',e=>errors.push(e.message));
 let enabled=false,goal=null,job=null,hang=null,held=[],run;
 const calls=[];
 const status=()=>({configurationEnabled:enabled,executionAvailable:true,executionEnabled:!!job,executionActive:job?.status==='running',executionDisabledReason:'首次开始时检查现有登录',executionProfile:'fixture'});
 const resetRun=()=>run={runId:'run-1',status:'running',deliveryStatus:'validating',revision:1,controlRevision:1,attemptsUsed:3,reworksUsed:0,pauseRequested:false,blockedReason:'needs_input',plan:{originalRequirement:'精确保留用户原文',maxAttempts:3,maxReworks:0,qualityPolicy:{manualAcceptanceIds:['AC-1']},requirements:[{id:'AC-1',text:'真实业务签收'}]},tasks:[{definition:{id:'implement',memberId:'dev'},status:'needsInput',attempts:[{memberId:'dev',summary:'请确认需求',nativeTerminal:true,writeSettled:true}]}],members:[{member:{memberId:'dev',name:'开发成员',acceptingTasks:true}}],evidence:['proof-1'],retiredMembers:[],pendingDelivery:null};resetRun();
 await phone.setRequestInterception(true);phone.on('request',request=>{
  const u=new URL(request.url());if(u.pathname==='/api/workflows')return request.respond({contentType:'application/json',body:JSON.stringify({templates:[],runs:[],catalog:{templates:[],executionEnabled:true}})});
  if(u.pathname!=='/api/dev-teams')return request.continue();
  assert.equal(u.searchParams.get('k'),'mock','team bridge carries phone authentication');
  const body=request.postData()?JSON.parse(request.postData()):{action:'status'},action=body.action==='request'?body.request.action:body.action;
  calls.push({action,body});
  const respond=()=>{
   let value;
   if(action==='status')value=status();else if(action==='setEnabled'){enabled=body.enabled;value=status();}
   else if(action==='list')value={roles:[],teams:[{teamId:'team-1',revision:1,name:'测试团队',archived:false,memberCount:3}]};
   else if(action==='listProjects')value={projects:[{projectId:'project-1',name:'桌面已有项目',fileCount:2}]};
   else if(action==='listGoals')value={goals:goal?[goal]:[]};else if(action==='getGoal')value=goal;
   else if(action==='saveGoal'){goal={...body.request.goal,revision:(goal?.revision||0)+1};value=goal;}
   else if(action==='startGoal'){job={goal,status:'running',phase:'candidate_checks',message:'正在检查封存候选',runId:'run-1',startedAtMs:Date.now()-65000};value=job;}
   else if(action==='getGoalExecution'||action==='getRunExecution')value=job;
   else if(action==='listRuns'||action==='listArchivedRuns')value={runs:job?[{runId:'run-1',title:'测试运行',status:run.status}]:[]};
   else if(action==='getRun')value=run;else if(action==='runEvents')value={events:[],nextAfterSeq:null};
   else if(action==='runDecisions')value={decisions:[]};else if(action==='runDefects')value={defects:[]};
   else if(action==='getRunEvidence')value={checks:[{executed:47,passed:47,failed:0,skipped:0}]};
   else if(action==='getDelivery')value={runId:'run-1',packageHash:'b'.repeat(64),instructions:'已验证成果包',desktopRequired:true};
   else throw Error('Unexpected mobile action '+action);
   return request.respond({contentType:'application/json',body:JSON.stringify(value)}).catch(()=>{});
  };
  if(hang===action){held.push(respond);return;}respond();
 });
 await phone.setViewport({width:390,height:844,isMobile:true,hasTouch:true});await phone.goto(origin+'/#k=mock',{waitUntil:'domcontentloaded'});await phone.waitForSelector('.session-item');await phone.waitForFunction(()=>!!window.lingerDevTeams&&!!window.lingerWorkflows);
 await phone.click('#compose-btn');await phone.waitForSelector('#create-mode-sheet:not([hidden])');
 assert.deepEqual(await phone.$$eval('.create-mode-option strong',n=>n.map(n=>n.textContent)),['普通会话','工作流']);
 assert.equal(await phone.$('#create-team'),null,'phone new-session menu has no team creation entry');
 await phone.screenshot({path:path.join(out,'phone-menu.png')});await phone.click('#create-mode-cancel');await phone.waitForFunction(()=>!lingerCreateModes.handlesHistory);
 // The legacy workbench remains available to existing callers/history, independently of creation menus.
 const showLegacyTeam=()=>phone.evaluate(()=>{document.getElementById('compose-btn').focus();lingerDevTeams.open();});
 const openTeam=async()=>{await showLegacyTeam();await phone.waitForSelector('#linger-dev-teams');await settle(phone);if(await phone.$('.dt-tabs')){await clickText(phone,'目标');await settle(phone);}};
 const closed=()=>phone.waitForFunction(()=>!document.getElementById('linger-dev-teams')&&!lingerDevTeams.handlesHistory);
 if(creationOnly){
  await openTeam();await clickText(phone,'关闭');await closed();
  assert.equal(await phone.evaluate(()=>document.activeElement.id),'compose-btn');
  assert.deepEqual(errors,[]);assert.ok(calls.every(call=>['status','listGoals','listRuns','listArchivedRuns'].includes(call.action)),'compatibility check only reads existing team state');
  console.log(JSON.stringify({passed:true,scope:'creation menus and legacy workbench open/close',modelCalls:0,out}));return;
 }
 await openTeam();assert.ok(await phone.$eval('#linger-dev-teams h1',n=>n.textContent==='团队任务'));await clickText(phone,'启用团队配置');await settle(phone);
 assert.deepEqual(await phone.$$eval('.dt-tabs button',n=>n.map(n=>n.textContent)),['目标','运行']);
 for(const width of [320,390,430]){await phone.setViewport({width,height:844,isMobile:true,hasTouch:true});assert.ok(await phone.evaluate(()=>document.documentElement.scrollWidth<=innerWidth));}
 await clickText(phone,'新建目标');await fill(phone,'目标名称','手机目标');await fill(phone,'原始需求','精确保留用户原文');await clickText(phone,'保存目标');await settle(phone);
 assert.equal(goal.requirement,'精确保留用户原文');assert.equal(calls.filter(c=>c.action==='startGoal').length,0,'saving is never an implicit model start');
 await clickText(phone,'检查并开始执行');await settle(phone);assert.equal(calls.filter(c=>c.action==='startGoal').length,1);assert.ok(await phone.$eval('.dt-body',n=>n.textContent.includes('检查封存候选')));
 assert.ok(await phone.$eval('.dt-body',n=>/已用.*1.*(?:分|m)/.test(n.textContent)),'active goal displays actual elapsed time');
 await clickText(phone,'打开运行看板');await settle(phone);assert.ok(await phone.$eval('.dt-body',n=>n.textContent.includes('请确认需求')));
 const forbidden=['暂停','停止运行','提交补充信息','打开成果目录','通过此项','此项未通过','重新检查执行环境'];
 assert.deepEqual(await phone.$$eval('#linger-dev-teams button',(n,forbidden)=>n.filter(b=>forbidden.includes(b.textContent)).map(b=>b.textContent),forbidden),[]);
 await clickText(phone,'查看证据 1');await settle(phone);assert.ok(await phone.$eval('.dt-body',n=>n.textContent.includes('"executed": 47')));
 run={...run,status:'completed',deliveryStatus:'needsUserValidation',pendingDelivery:{packageHash:'b'.repeat(64),candidateHash:'a'.repeat(64)}};
 await clickText(phone,'刷新');await settle(phone);await phone.click('[data-dt-focus="item:run-1"]');await settle(phone);
 assert.ok(await phone.$eval('.dt-body',n=>n.textContent.includes('请回到电脑查看文件')));assert.deepEqual(await phone.$$eval('#linger-dev-teams button',(n,forbidden)=>n.filter(b=>forbidden.includes(b.textContent)).map(b=>b.textContent),forbidden),[]);
 job={...job,status:'completed',phase:'completed'};run={...run,deliveryStatus:'accepted',blockedReason:null,tasks:run.tasks.map(task=>({...task,status:'passed'}))};await clickText(phone,'刷新');await settle(phone);await phone.click('[data-dt-focus="item:run-1"]');await settle(phone);assert.equal(await phone.$('[data-dt-elapsed]'),null,'completed execution stops the elapsed display');
 await phone.screenshot({path:path.join(out,'phone-run.png')});
 await phone.evaluate(()=>history.back());await closed();assert.equal(await phone.$eval('#app',n=>n.inert),false);
 await phone.evaluate(()=>history.forward());await settle(phone);assert.ok(await phone.evaluate(()=>history.state?.lingerTeamTasks));await clickText(phone,'关闭');await closed();assert.equal(await phone.evaluate(()=>document.activeElement.id),'compose-btn');
 await openTeam();await clickText(phone,'新建目标');await fill(phone,'目标名称','未保存');phone.once('dialog',dialog=>dialog.dismiss());await phone.evaluate(()=>history.back());await phone.waitForFunction(()=>!!document.getElementById('linger-dev-teams')&&history.state?.lingerTeamTasks);assert.equal(await phone.$eval('[data-dt-focus="目标名称"]',n=>n.value),'未保存');
 phone.once('dialog',dialog=>dialog.accept());await clickText(phone,'关闭');await closed();
 await openTeam();await phone.evaluate(()=>navigator.serviceWorker.dispatchEvent(new MessageEvent('message',{data:{type:'open-session',sessionId:'s3'}})));await phone.waitForFunction(()=>history.state?.view==='s3'&&!lingerDevTeams.handlesHistory);assert.equal(await phone.$eval('#app',n=>n.inert),false);
 await phone.evaluate(()=>history.back());await phone.waitForSelector('#list-screen:not([hidden])');
 // A stalled observation must not trap the background, discard navigation, or reuse stale data.
 hang='status';const before=calls.length;await showLegacyTeam();await phone.waitForSelector('#linger-dev-teams');await phone.waitForFunction(()=>document.querySelector('.dt-panel')?.getAttribute('aria-busy')==='true');
 await phone.evaluate(()=>history.back());await closed();assert.equal(await phone.$eval('#app',n=>n.inert),false);
 hang=null;for(const release of held.splice(0))await release();await openTeam();await settle(phone);assert.equal(calls.slice(before).filter(c=>c.action==='startGoal').length,0);
 await clickText(phone,'目标');await settle(phone);await clickText(phone,'新建目标');await fill(phone,'目标名称','挂起保存');await fill(phone,'原始需求','只发送一次保存');
 await phone.evaluate(()=>{const original=window.setTimeout;window.setTimeout=(fn,ms,...args)=>original(fn,ms===70000?350:ms,...args);});
 hang='saveGoal';const savesBefore=calls.filter(c=>c.action==='saveGoal').length;await clickText(phone,'保存目标');await phone.waitForFunction(()=>document.querySelector('.dt-panel')?.getAttribute('aria-busy')==='true');
 phone.once('dialog',dialog=>dialog.accept());await phone.evaluate(()=>navigator.serviceWorker.dispatchEvent(new MessageEvent('message',{data:{type:'open-session',sessionId:'s3'}})));await phone.waitForFunction(()=>history.state?.view==='s3'&&!lingerDevTeams.handlesHistory);assert.equal(await phone.$eval('#app',n=>n.inert),false);
 await new Promise(r=>setTimeout(r,450));assert.equal(calls.filter(c=>c.action==='saveGoal').length,savesBefore+1,'an unknown mutation is never automatically resent');
 hang=null;for(const release of held.splice(0))await release();await phone.evaluate(()=>history.back());await phone.waitForSelector('#list-screen:not([hidden])');await openTeam();await settle(phone);
 assert.ok(await phone.$eval('#linger-dev-teams',n=>n.textContent.includes('上一项保存或启动的结果尚未确认')));
 await clickText(phone,'关闭');await closed();
 // Unknown enable results must be recoverable after an explicit successful disabled-state refresh.
 enabled=false;goal=null;job=null;hang='setEnabled';held=[];await phone.reload({waitUntil:'domcontentloaded'});await phone.waitForSelector('.session-item');await phone.waitForFunction(()=>!!window.lingerDevTeams);
 await phone.evaluate(()=>{const original=window.setTimeout;window.setTimeout=(fn,ms,...args)=>original(fn,ms===70000?350:ms,...args);});
 await openTeam();const enablesBefore=calls.filter(c=>c.action==='setEnabled').length;await clickText(phone,'启用团队配置');await settle(phone);assert.ok(await phone.$eval('#linger-dev-teams',n=>n.textContent.includes('连接超时')));
 assert.equal(calls.filter(c=>c.action==='setEnabled').length,enablesBefore+1);hang=null;held=[];await clickText(phone,'刷新');await settle(phone);await clickText(phone,'启用团队配置');await settle(phone);
 assert.equal(enabled,true);assert.equal(calls.filter(c=>c.action==='setEnabled').length,enablesBefore+2,'only the explicit enable retry sends a second mutation');
 await clickText(phone,'关闭');await closed();assert.deepEqual(errors,[]);
 fs.writeFileSync(path.join(out,'api-calls.json'),JSON.stringify(calls,null,2));console.log(JSON.stringify({passed:true,desktopChecks:12,mobileChecks:18,modelCalls:0,out}));
})().catch(e=>{console.error(e);process.exitCode=1;}).finally(async()=>{clearTimeout(watchdog);if(browser)await browser.close();if(mock)mock.kill();desktop.close();});
