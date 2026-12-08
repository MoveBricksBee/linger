// Separate Edge fixture + real team host/database. Never connects a native WebView.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path'),os=require('node:os'),http=require('node:http');
const {execFile,execFileSync}=require('node:child_process');
const puppeteer=require(path.join(os.tmpdir(),'linger-mobile-probe/node_modules/puppeteer-core'));
const root=path.resolve(__dirname,'..');
const binary=path.resolve(process.argv[2]||path.join(root,'src-tauri/target/debug/linger.exe'));
const out=fs.mkdtempSync(path.join(os.tmpdir(),'linger-team-configuration-'));
const db=path.join(out,'data','teams.db');
let enabled=false,sequence=0,hostCalls=0,browser,failRequests=false;const openedPackages=[];
function host(request){
  const requestId='fixture-'+(++sequence);hostCalls++;
  return new Promise((resolve,reject)=>{
    const child=execFile(binary,['--dev-team-host',db],{windowsHide:true,timeout:20000,maxBuffer:9*1024*1024},(error,stdout,stderr)=>{
      if(error)return reject(Error('Team host failed: '+error.message+' '+stderr));
      try{const response=JSON.parse(stdout);assert.equal(response.protocol,1);assert.equal(response.requestId,requestId);if(response.error)throw Error(response.error);resolve(response.value);}catch(e){reject(e);}
    });
    child.stdin.end(JSON.stringify({protocol:1,requestId,request}));
  });
}
async function firstTeam(){const summary=(await host({action:'list'})).teams[0];return host({action:'getTeam',teamId:summary.teamId,revision:summary.revision});}
const server=http.createServer(async(req,res)=>{
  try{
    const url=new URL(req.url,'http://localhost');
    if(url.pathname==='/ipc'){
      let raw='';for await(const chunk of req)raw+=chunk;const {name,args}=JSON.parse(raw);
      const status=()=>({configurationEnabled:enabled,executionEnabled:false,executionProfile:'unverified',executionDisabledReason:'隔离与客户端尚未认证'});
      let value;if(name==='dev_team_status')value=status();
      else if(name==='dev_team_set_enabled'){enabled=args.enabled;value=status();}
      else if(name==='dev_team_open_delivery'){const pkg=await host({action:'getDelivery',runId:args.runId,packageHash:args.packageHash});openedPackages.push(pkg.path);value=null;}
      else if(name==='dev_team_request'){if(!enabled)throw Error('team_configuration_disabled');if(failRequests)throw Error('team_host_start: C:\\missing\\linger.exe: 系统找不到指定的文件。 (os error 2)');value=await host(args.request);}
      else throw Error('Unexpected IPC '+name);
      res.setHeader('content-type','application/json');res.end(JSON.stringify({value}));return;
    }
    if(url.pathname==='/'){
      res.setHeader('content-type','text/html; charset=utf-8');return res.end(`<!doctype html><meta charset="utf-8"><link rel="stylesheet" href="/assets/linger-dev-teams.css"><link rel="stylesheet" href="/assets/linger-interactions.css"><div id="app"><button id="open" onclick="lingerDevTeams.open()">团队任务</button><button id="chat">原聊天控件</button></div><script>window.__TAURI_INTERNALS__={invoke:async(name,args)=>{const data=await fetch('/ipc',{method:'POST',body:JSON.stringify({name,args})}).then(r=>r.json());if(data.error)throw Error(data.error);return data.value;}};</script><script src="/assets/linger-interactions.js"></script><script src="/assets/linger-dev-teams.js"></script>`);
    }
    const allowed=['/assets/linger-dev-teams.js','/assets/linger-dev-teams.css','/assets/linger-interactions.js','/assets/linger-interactions.css'];
    if(!allowed.includes(url.pathname)){res.statusCode=404;return res.end();}
    res.setHeader('content-type',url.pathname.endsWith('.js')?'text/javascript':'text/css');res.end(fs.readFileSync(path.join(root,'frontend',url.pathname)));
  }catch(error){res.setHeader('content-type','application/json');res.end(JSON.stringify({error:error.message}));}
});
(async()=>{
  try{
    assert.ok(fs.statSync(binary).isFile(),'Build the current debug binary first');
    await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
    browser=await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true,args:['--no-first-run','--disable-gpu']});
    const page=await browser.newPage(),errors=[];page.setDefaultTimeout(12000);page.on('pageerror',e=>errors.push(e.message));
    await page.setViewport({width:1180,height:900});await page.goto('http://127.0.0.1:'+server.address().port,{waitUntil:'networkidle0'});assert.equal(await page.$('#linger-dev-teams'),null,'Closed teams add no dialog controls to other features');
    const click=async text=>{if(await page.$('.linger-notice')){await page.$eval('.linger-notice-close',n=>n.click());await page.waitForFunction(()=>!document.querySelector('.linger-notice'));}await page.waitForFunction(text=>[...document.querySelectorAll('#linger-dev-teams button')].some(b=>b.textContent===text&&!b.disabled),{},text);await page.evaluate(text=>{const b=[...document.querySelectorAll('#linger-dev-teams button')].find(b=>b.textContent===text&&!b.disabled);b.focus();b.click();},text);await page.waitForFunction(()=>!document.querySelector('.dt-panel')||document.querySelector('.dt-panel').getAttribute('aria-busy')==='false');};
    const fill=(label,value)=>page.evaluate((label,value)=>{const field=[...document.querySelectorAll('#linger-dev-teams label')].find(n=>n.firstChild.textContent===label);const input=field?.querySelector('input,textarea');if(!input)throw Error('Missing field '+label);input.value=value;input.dispatchEvent(new Event('input',{bubbles:true}));},label,value);
    const idle=()=>page.waitForFunction(()=>document.querySelector('.dt-panel').getAttribute('aria-busy')==='false');
    await page.click('#open');await idle();assert.equal(hostCalls,0);assert.equal(fs.existsSync(db),false);assert.equal(await page.$eval('#app',n=>n.inert),true);
    await click('启用团队配置');await idle();assert.equal((await host({action:'list'})).roles.length,8);
    assert.equal(await page.$eval('.dt-tabs [aria-pressed="true"]',n=>n.textContent),'总览');
    assert.equal(await page.$$eval('.dt-step',n=>n.length),4,'Overview explains the complete workflow');
    assert.equal(await page.$eval('[data-dt-focus="step:goals"]',n=>n.disabled),true,'Goal setup waits for a project and a team');
    await (await page.$('.dt-panel')).screenshot({path:path.join(out,'workbench-desktop.png')});
    failRequests=true;await click('刷新');await idle();
    assert.ok(await page.$('.dt-recovery'),'A failed host is rendered as a recoverable connection failure');
    assert.ok(await page.$eval('.dt-recovery',n=>n.textContent.includes('重新启动 Linger')));
    assert.equal(await page.$eval('.dt-nav',n=>n.textContent.includes('没有匹配的配置')),false,'Failure is never reported as an empty configuration');
    assert.ok(await page.$eval('.dt-recovery pre',n=>n.textContent.includes('os error 2')),'Diagnostic details remain available');
    await (await page.$('.dt-panel')).screenshot({path:path.join(out,'workbench-recovery.png')});
    failRequests=false;await click('重试连接');await idle();assert.ok(await page.$('.dt-hero'));
    await click('使用推荐团队');await idle();
    assert.equal(await page.$$eval('.dt-member',n=>n.length),3);
    assert.equal((await host({action:'list'})).teams.length,0,'Recommended configuration creates a draft, never a saved team or model run');
    const draft=await page.$$eval('.dt-member',cards=>cards.map(card=>({name:card.querySelector('[data-dt-focus="成员称呼"]').value,caps:[...card.querySelectorAll('.dt-caps input:checked')].map(n=>n.value)})));
    assert.ok(draft[0].caps.includes('editCandidate'));assert.ok(draft[1].caps.includes('verify')&&!draft[1].caps.includes('editCandidate'));assert.ok(draft[2].caps.includes('review')&&!draft[2].caps.includes('editCandidate'));
    await (await page.$('.dt-panel')).screenshot({path:path.join(out,'workbench-recommended-team.png')});
    page.once('dialog',dialog=>dialog.accept());
    await click('角色库');await click('+ 新增角色');await fill('角色名称','交互验收员');await fill('工作指引','检查筛选、刷新和错误状态，提交复现。');await fill('可承担任务（逗号分隔）','交互检查, 边界验证');
    await page.evaluate(()=>{const box=[...document.querySelectorAll('.dt-caps input')].find(n=>n.value==='verify');box.click();});
    await click('发布角色版本');await idle();assert.equal(await page.$eval('.dt-error',n=>n.hidden),true);
    assert.equal(await page.evaluate(()=>document.activeElement.textContent),'发布角色版本','Saving preserves keyboard focus');
    let roles=(await host({action:'list'})).roles;const role=roles.find(r=>r.name==='交互验收员');assert.ok(role);assert.equal(role.revision,1);assert.ok(role.capabilities.includes('verify'));
    await click('团队模板');await click('+ 创建团队');await fill('团队名称','任务看板小组');await fill('任务目标与说明','按明确职责完成任务看板');
    await page.select('.dt-actions > select',role.roleId);await click('添加成员');await idle();assert.equal(await page.$eval('.dt-actions > select',n=>n.value),role.roleId,'Adding a member retains the chosen role');await click('添加成员');await idle();assert.equal(await page.$$eval('.dt-member',n=>n.length),2);
    await click('保存团队模板');await idle();let team=await firstTeam();assert.equal(team.members.length,2);assert.equal(await page.$('.linger-notice'),null,'Confirmed team save has no exception popup');assert.equal(await page.$eval('.dt-panel',n=>n.textContent.includes('已保存；已有版本')),false,'No team success banner');assert.ok(await page.$('#linger-dev-teams [data-linger-feedback=success],#linger-dev-teams .linger-feedback-signal'),'Confirmed team save uses a graphic cue');assert.notEqual(team.members[0].memberId,team.members[1].memberId);
    await click('角色库');await page.evaluate(id=>[...document.querySelectorAll('.dt-nav-item')].find(b=>b.firstChild.textContent==='交互验收员').click(),role.roleId);await idle();await fill('工作指引','第二版：追加键盘验收。');await click('发布角色版本');await idle();
    assert.equal((await host({action:'roleHistory',roleId:role.roleId})).roles.length,2);assert.equal((await firstTeam()).members[0].roleRef.revision,1);
    await click('团队模板');await page.evaluate(()=>[...document.querySelectorAll('.dt-nav-item')].find(b=>b.firstChild.textContent==='任务看板小组').click());await idle();
    await page.$eval('.dt-member button',n=>{n.focus();n.click();});assert.equal(await page.evaluate(()=>document.activeElement.textContent),'保存团队模板','Removing a member retains focus inside the form');await click('保存团队模板');await idle();team=await firstTeam();assert.equal(team.members.length,1);assert.equal(team.revision,2);
    await page.setViewport({width:390,height:844});await page.screenshot({path:path.join(out,'team-390.png'),fullPage:true});
    assert.ok(await page.$eval('.dt-panel',n=>n.getBoundingClientRect().right<=innerWidth));assert.ok(await page.$eval('.dt-body',n=>n.scrollWidth<=n.clientWidth+1));
    await page.setViewport({width:1180,height:900});await page.screenshot({path:path.join(out,'team-desktop.png')});
    await click('角色库');await page.evaluate(()=>[...document.querySelectorAll('.dt-nav-item')].find(b=>b.firstChild.textContent==='交互验收员').click());await idle();
    await fill('职责摘要','归档前未保存的草稿');page.once('dialog',dialog=>dialog.dismiss());await click('归档角色');await idle();
    assert.equal((await host({action:'list'})).roles.find(r=>r.roleId===role.roleId).lifecycle,'active','Cancelling archive keeps the role active');
    assert.equal(await page.evaluate(()=>[...document.querySelectorAll('.dt-field')].find(n=>n.firstChild.textContent==='职责摘要').querySelector('input').value),'归档前未保存的草稿');
    page.once('dialog',dialog=>dialog.accept());await click('归档角色');await idle();
    assert.equal((await host({action:'list'})).roles.find(r=>r.roleId===role.roleId).lifecycle,'archived');
    await click('团队模板');await page.evaluate(()=>[...document.querySelectorAll('.dt-nav-item')].find(b=>b.firstChild.textContent==='任务看板小组').click());await idle();
    await page.$eval('.dt-member input[data-dt-focus="accepting"]',n=>n.click());await click('保存团队模板');await idle();team=await firstTeam();assert.equal(team.members[0].acceptingTasks,false,'Existing members can pause after role archival');
    await click('角色库');
    await page.evaluate(()=>[...document.querySelectorAll('.dt-nav-item')].find(b=>b.firstChild.textContent==='交互验收员').click());await idle();await click('发布角色版本');await idle();
    const restored=(await host({action:'list'})).roles.find(r=>r.roleId===role.roleId);assert.equal(restored.revision,4);assert.equal(restored.lifecycle,'active');
    await click('团队模板');await page.evaluate(()=>[...document.querySelectorAll('.dt-nav-item')].find(b=>b.firstChild.textContent==='任务看板小组').click());await idle();
    await host({action:'saveTeam',operationId:'outside-window-edit',team:{...team,brief:'另一个窗口的修改'}});
    await fill('任务目标与说明','保留当前窗口的草稿');await click('保存团队模板');await idle();
    assert.ok(await page.$eval('.dt-error',n=>!n.hidden&&n.textContent.includes('另一窗口')));
    assert.equal(await page.evaluate(()=>[...document.querySelectorAll('.dt-field')].find(n=>n.firstChild.textContent==='任务目标与说明').querySelector('textarea').value),'保留当前窗口的草稿');
    // Role-version changes must not silently expand a member's configured authority.
    page.once('dialog',dialog=>dialog.accept());await click('刷新');await idle();
    let scopedRole=await host({action:'saveRole',operationId:'scope-role-v1',role:{roleId:'scope-role',revision:0,name:'范围升级检查',description:'',instructions:'保持成员已有分工',taskKinds:['check'],inputs:'',deliverables:'',capabilities:['analyze','verify'],ownedPaths:['frontend'],lifecycle:'active',builtin:false}});
    let scopedTeam=await host({action:'saveTeam',operationId:'scope-team-v1',team:{teamId:'scope-team',revision:0,name:'角色升级范围回归',brief:'',members:[{memberId:'scoped-member',name:'局部检查员',roleRef:{roleId:scopedRole.roleId,revision:1},client:'chatgpt',modelPreference:'keep-choice',capabilities:['verify'],ownedPaths:['frontend/components'],acceptingTasks:false}],archived:false}});
    scopedRole=await host({action:'saveRole',operationId:'scope-role-v2',role:{...scopedRole,capabilities:['analyze','verify','review'],ownedPaths:['.']}});
    const openScopedTeam=async()=>{await click('刷新');await idle();await page.evaluate(()=>[...document.querySelectorAll('.dt-nav-item')].find(b=>b.firstChild.textContent==='角色升级范围回归').click());await idle();};
    const changeScopedVersion=async revision=>{await page.select('.dt-member select',scopedRole.roleId+'@'+revision);await idle();};
    const memberForm=()=>page.$eval('.dt-member',n=>({capabilities:[...n.querySelectorAll('.dt-caps input:checked')].map(n=>n.value),ownedPaths:n.querySelector('textarea').value,acceptingTasks:n.querySelector('[data-dt-focus="accepting"]').checked,modelPreference:n.querySelector('[data-dt-focus="模型偏好（待环境验证）"]').value}));
    await openScopedTeam();await changeScopedVersion(2);
    assert.deepEqual(await memberForm(),{capabilities:['verify'],ownedPaths:'frontend/components',acceptingTasks:false,modelPreference:'keep-choice'},'A broader role version retains the member subset and preferences');
    assert.equal((await host({action:'getTeam',teamId:'scope-team',revision:1})).members[0].roleRef.revision,1,'Changing the form does not mutate an existing saved revision');
    await click('保存团队模板');await idle();scopedTeam=await host({action:'getTeam',teamId:'scope-team',revision:2});assert.deepEqual(scopedTeam.members[0].ownedPaths,['frontend/components']);assert.deepEqual(scopedTeam.members[0].capabilities,['verify']);
    scopedRole=await host({action:'saveRole',operationId:'scope-role-v3',role:{...scopedRole,capabilities:['verify'],ownedPaths:['frontend/components/buttons']}});
    await openScopedTeam();await changeScopedVersion(3);assert.deepEqual((await memberForm()).capabilities,['verify']);assert.equal((await memberForm()).ownedPaths,'frontend/components/buttons','A narrower role takes the narrower intersection');await click('保存团队模板');await idle();
    scopedRole=await host({action:'saveRole',operationId:'scope-role-v4',role:{...scopedRole,capabilities:['review'],ownedPaths:['backend']}});
    await openScopedTeam();await changeScopedVersion(4);assert.deepEqual((await memberForm()).capabilities,[]);assert.equal((await memberForm()).ownedPaths,'','Disjoint scopes require an explicit new assignment');
    await click('保存团队模板');await idle();assert.equal((await host({action:'list'})).teams.find(t=>t.teamId==='scope-team').revision,3,'An empty intersection cannot be saved');
    await fill('负责路径（候选内，每行一项）','backend');await page.$eval('.dt-member .dt-caps input[value="review"]',n=>n.click());await click('保存团队模板');await idle();scopedTeam=await host({action:'getTeam',teamId:'scope-team',revision:4});assert.deepEqual(scopedTeam.members[0].capabilities,['review']);assert.deepEqual(scopedTeam.members[0].ownedPaths,['backend']);
    // New work pages use real private-pipe host calls and a disposable local project.
    const input=path.join(out,'input-project');fs.mkdirSync(input);fs.mkdirSync(path.join(input,'empty'));fs.writeFileSync(path.join(input,'server.cjs'),'exports.fixture = true;\n');fs.writeFileSync(path.join(input,'.env'),'KNOWN_FIXTURE_SECRET=do-not-copy\n');
    await click('项目');await idle();await click('+ 导入项目');await fill('项目名称','看板输入');await fill('项目目录',input);await click('导入并校验');await idle();
    const projectSummary=(await host({action:'listProjects'})).projects[0];const project=await host({action:'getProject',projectId:projectSummary.projectId});assert.equal(project.manifest.files.length,1);assert.ok(fs.existsSync(path.join(project.baselinePath,'empty')));assert.equal(fs.existsSync(path.join(project.baselinePath,'.env')),false);assert.equal(fs.readFileSync(path.join(input,'.env'),'utf8'),'KNOWN_FIXTURE_SECRET=do-not-copy\n');
    await click('为此项目新建目标');await idle();const goalTitle='看板优先级 <img src=x onerror="window.__unsafe=1">';const requirement='保留原行为。\n增加优先级并完成业务验收。';await fill('目标名称',goalTitle);await fill('原始需求',requirement);await click('保存目标');await idle();
    const goal=(await host({action:'listGoals'})).goals[0];assert.equal((await host({action:'getGoal',goalId:goal.goalId})).requirement,requirement);assert.equal(await page.evaluate(()=>window.__unsafe),undefined);assert.deepEqual((await host({action:'listRuns'})).runs,[],'Saving a goal cannot dispatch a model');
    await page.setViewport({width:390,height:844});await page.screenshot({path:path.join(out,'goal-390.png'),fullPage:true});assert.ok(await page.$eval('.dt-body',n=>n.scrollWidth<=n.clientWidth+1));await page.setViewport({width:1180,height:900});await page.screenshot({path:path.join(out,'goal-desktop.png')});
    await fill('原始需求','保留目标草稿');page.once('dialog',d=>d.dismiss());await click('运行');assert.equal(await page.$eval('[data-dt-focus="原始需求"]',n=>n.value),'保留目标草稿');page.once('dialog',d=>d.accept());await click('运行');await idle();
    const runtimeRoles=(await host({action:'list'})).roles;const runtimeTeam=await host({action:'saveTeam',operationId:'ui-runtime-team',team:{teamId:'ui-runtime-team',revision:0,name:'运行看板夹具',brief:'',archived:false,members:['backend','test','review'].map(key=>{const r=runtimeRoles.find(r=>r.roleId==='builtin-'+key);return{memberId:key,name:r.name,roleRef:{roleId:r.roleId,revision:r.revision},client:'chatgpt',modelPreference:'',capabilities:r.capabilities,ownedPaths:['.'],acceptingTasks:true};})}});
    // Entry/queue/stop wiring only: this HTTP fixture never starts the native service.
    const executableGoal=await host({action:'saveGoal',operationId:'ui-execution-goal',goal:{goalId:'ui-execution-goal',revision:0,title:'执行入口夹具',requirement:'验证执行队列入口和停止准备任务。',projectId:project.projectId,teamId:runtimeTeam.teamId,teamRevision:runtimeTeam.revision,maxAttempts:8,maxReworks:1,maxDurationMs:600000}});
    await click('目标');await idle();await page.evaluate(()=>[...document.querySelectorAll('.dt-nav-item')].find(b=>b.firstChild.textContent==='执行入口夹具').click());await idle();
    await click('检查并开始执行');await idle();let queued=await host({action:'getGoalExecution',goalId:executableGoal.goalId});assert.equal(queued.status,'queued');assert.equal(queued.modelCalls,0);assert.equal(queued.goal.requirement,executableGoal.requirement);
    await click('停止准备任务');await idle();assert.equal((await host({action:'getGoalExecution',goalId:executableGoal.goalId})).status,'stopping');
    await click('运行');await idle();
    const run=await host({action:'prepareRun',operationId:'ui-run',plan:{runId:'ui-run',teamId:runtimeTeam.teamId,teamRevision:1,originalRequirement:'运行看板检查目标',requirements:[{id:'AC-01',text:'显示并保护运行状态'}],tasks:[{id:'implement',taskKind:'implement',memberId:'backend',requiredCapabilities:['editCandidate'],ownedPaths:['.'],dependsOn:[],requirementIds:['AC-01'],validationCheckIds:['check']}],qualityPolicy:{revision:1,checks:[{id:'check',requirementIds:['AC-01'],verifierHash:'b'.repeat(64),minExecuted:1}],manualAcceptanceIds:[]},baselineHash:project.manifest.treeHash,maxAttempts:5,maxReworks:1,maxDurationMs:600000}});
    await click('刷新');await idle();await page.evaluate(()=>[...document.querySelectorAll('.dt-nav-item')].find(b=>b.firstChild.textContent==='运行看板检查目标').click());await idle();assert.equal(await page.evaluate(()=>[...document.querySelectorAll('#linger-dev-teams button')].find(b=>b.textContent==='开始运行').disabled),true);
    // Synthetic persisted native binding: a fresh page goes directly to Runs, never Goal.
    // The HTTP fixture queues control in SQLite only; it cannot launch the native service.
    const resumeGoal=await host({action:'saveGoal',operationId:'ui-native-resume-goal',goal:{...executableGoal,goalId:'ui-native-resume-goal',revision:0,title:'重启恢复入口夹具',requirement:'验证重启后直接打开暂停运行的恢复入口。'}});
    await host({action:'startGoal',operationId:'ui-native-resume-queue',goalId:resumeGoal.goalId,expectedGoalRevision:resumeGoal.revision});
    const resumeRun=await host({action:'prepareRun',operationId:'ui-native-resume-run',plan:{...run.plan,runId:'ui-native-resume-run',originalRequirement:'重启后直接恢复夹具'}});
    execFileSync('python',['-c','import sqlite3,json,sys; c=sqlite3.connect(sys.argv[1]); r=json.loads(c.execute("SELECT body FROM dev_team_runs WHERE id=?",("ui-native-resume-run",)).fetchone()[0]); r["status"]="paused"; r["pauseRequested"]=True; r["blockedReason"]=None; r["revision"]+=1; c.execute("UPDATE dev_team_runs SET body=?,revision=? WHERE id=?",(json.dumps(r),r["revision"],r["runId"])); j=json.loads(c.execute("SELECT body FROM dev_team_goal_execution WHERE goal_id=?",("ui-native-resume-goal",)).fetchone()[0]); j["runId"]=r["runId"]; j["status"]="running"; j["phase"]="paused"; j["message"]="Synthetic UI binding only; no native execution."; c.execute("UPDATE dev_team_goal_execution SET body=? WHERE goal_id=?",(json.dumps(j),"ui-native-resume-goal")); c.commit()',db],{windowsHide:true});
    const resumePage=await browser.newPage(),resumeRequests=[];resumePage.setDefaultTimeout(12000);resumePage.on('pageerror',e=>errors.push(e.message));resumePage.on('request',request=>{if(request.url().endsWith('/ipc'))resumeRequests.push(JSON.parse(request.postData()));});
    try{
      const resumeIdle=()=>resumePage.waitForFunction(()=>document.querySelector('.dt-panel')?.getAttribute('aria-busy')==='false');
      const resumeClick=async text=>{await resumePage.waitForFunction(text=>[...document.querySelectorAll('#linger-dev-teams button')].some(b=>b.textContent===text&&!b.disabled),{},text);await resumePage.evaluate(text=>[...document.querySelectorAll('#linger-dev-teams button')].find(b=>b.textContent===text&&!b.disabled).click(),text);await resumeIdle();};
      const openPersistedRun=async()=>{await resumePage.goto('http://127.0.0.1:'+server.address().port,{waitUntil:'networkidle0'});await resumePage.click('#open');await resumeIdle();await resumeClick('运行');await resumePage.evaluate(()=>[...document.querySelectorAll('.dt-nav-item')].find(b=>b.firstChild.textContent==='重启后直接恢复夹具').click());await resumeIdle();};
      await resumePage.setViewport({width:1180,height:900});await openPersistedRun();
      assert.equal((await resumePage.evaluate(()=>window.__TAURI_INTERNALS__.invoke('dev_team_status',{}))).executionEnabled,false,'Fresh app state has no volatile execution certification');
      assert.equal(resumeRequests.some(entry=>['getGoal','getGoalExecution'].includes(entry.args?.request?.action)),false,'Resume must work without first visiting a Goal');
      assert.ok(resumeRequests.some(entry=>entry.args?.request?.action==='getRunExecution'&&entry.args.request.runId===resumeRun.runId),'Opening the run board reloads its persisted native job');
      assert.equal((await host({action:'getRunExecution',runId:resumeRun.runId})).runId,resumeRun.runId,'The paused run has a persisted native job binding');
      assert.equal(await resumePage.evaluate(()=>[...document.querySelectorAll('#linger-dev-teams button')].find(b=>b.textContent==='恢复运行')?.disabled),false,'Persisted native runs can request a fresh resume preflight while executionEnabled is false');
      await resumePage.screenshot({path:path.join(out,'resume-desktop.png')});await resumePage.setViewport({width:390,height:844});await resumePage.screenshot({path:path.join(out,'resume-390.png'),fullPage:true});assert.ok(await resumePage.$eval('.dt-body',n=>n.scrollWidth<=n.clientWidth+1));
      await resumeClick('恢复运行');
      const intent=JSON.parse(execFileSync('python',['-c','import sqlite3,json,sys; c=sqlite3.connect(sys.argv[1]); print(c.execute("SELECT body FROM dev_team_native_controls WHERE run_id=?",("ui-native-resume-run",)).fetchone()[0])',db],{windowsHide:true,encoding:'utf8'}));assert.equal(intent.control,'resume');assert.equal(intent.controlRevision,resumeRun.controlRevision);
      assert.equal((await host({action:'getRun',runId:resumeRun.runId})).status,'paused','HTTP fixture only queues the intent and never starts execution');assert.equal((await host({action:'getGoalExecution',goalId:resumeGoal.goalId})).modelCalls,0);
      execFileSync('python',['-c','import sqlite3,json,sys; c=sqlite3.connect(sys.argv[1]); r=json.loads(c.execute("SELECT body FROM dev_team_runs WHERE id=?",("ui-native-resume-run",)).fetchone()[0]); r["status"]="cancelled"; r["pauseRequested"]=True; r["revision"]+=1; c.execute("UPDATE dev_team_runs SET body=?,revision=? WHERE id=?",(json.dumps(r),r["revision"],r["runId"])); j=json.loads(c.execute("SELECT body FROM dev_team_goal_execution WHERE goal_id=?",("ui-native-resume-goal",)).fetchone()[0]); j["status"]="cancelled"; c.execute("UPDATE dev_team_goal_execution SET body=? WHERE goal_id=?",(json.dumps(j),"ui-native-resume-goal")); c.commit()',db],{windowsHide:true});
      await openPersistedRun();assert.equal(await resumePage.evaluate(()=>[...document.querySelectorAll('#linger-dev-teams button')].some(b=>b.textContent==='恢复运行')),false,'Cancelled runs with a stale pause flag must not offer Resume');
      assert.equal(resumeRequests.some(entry=>['getGoal','getGoalExecution'].includes(entry.args?.request?.action)),false,'Neither direct run opening depends on the Goal page');
    }finally{await resumePage.close();}
    await page.evaluate(()=>[...document.querySelectorAll('.dt-record')].find(d=>d.querySelector('summary')?.textContent==='运行成员').open=true);await click('暂停该成员接单');await idle();assert.equal((await host({action:'getRun',runId:run.runId})).memberAdmission.backend,false);
    await page.evaluate(()=>[...document.querySelectorAll('.dt-record')].find(d=>d.querySelector('summary')?.textContent==='运行成员').open=true);await click('恢复该成员接单');await idle();assert.equal((await host({action:'getRun',runId:run.runId})).memberAdmission.backend,true);
    await page.setViewport({width:390,height:844});await page.screenshot({path:path.join(out,'run-390.png'),fullPage:true});assert.ok(await page.$eval('.dt-body',n=>n.scrollWidth<=n.clientWidth+1));await page.setViewport({width:1180,height:900});
    await click('停止运行');await idle();assert.equal((await host({action:'getRun',runId:run.runId})).status,'cancelled');
    // A separate synthetic run exercises collaboration controls without native/model execution.
    const collaborationRun=await host({action:'prepareRun',operationId:'ui-collaboration-run',plan:{...run.plan,runId:'ui-collaboration-run',originalRequirement:'成员协作夹具'}});
    await click('刷新');await idle();await page.evaluate(()=>[...document.querySelectorAll('.dt-nav-item')].find(b=>b.firstChild.textContent==='成员协作夹具').click());await idle();
    await page.evaluate(()=>[...document.querySelectorAll('.dt-record')].find(d=>d.querySelector('summary')?.textContent==='运行成员').open=true);page.once('dialog',dialog=>dialog.accept('接手开发'));await click('同职责新成员接手');await idle();
    let handedOver=await host({action:'getRun',runId:collaborationRun.runId});const successor=handedOver.assignmentOverrides.implement;assert.notEqual(successor,'backend');assert.ok(handedOver.retiredMembers.includes('backend'));assert.equal(handedOver.teamSnapshot.members[0].memberId,'backend');assert.equal(handedOver.members.find(entry=>entry.member.memberId===successor).member.name,'接手开发');
    await page.evaluate(()=>[...document.querySelectorAll('.dt-record')].find(d=>d.querySelector('summary')?.textContent==='运行成员').open=true);await page.screenshot({path:path.join(out,'handover-desktop.png')});
    execFileSync('python',['-c','import sqlite3,json,sys; c=sqlite3.connect(sys.argv[1]); r=json.loads(c.execute("SELECT body FROM dev_team_runs WHERE id=?",("ui-collaboration-run",)).fetchone()[0]); r["status"]="blocked"; r["blockedReason"]="needs_input"; r["tasks"][0]["status"]="needsInput"; r["tasks"][0]["attempts"]=[{"dispatchId":"ui-question-dispatch","memberId":r["assignmentOverrides"]["implement"],"hostEpoch":1,"inputHash":"d"*64,"sendStatus":"accepted","nativeSessionId":"ui-question-session","nativeTurnId":"ui-question-turn","nativeTerminal":True,"nativeOutcome":"needs_input","writeSettled":True,"candidateHash":r["candidateHash"],"summary":"历史数据应保留还是迁移？"}]; r["revision"]+=1; c.execute("UPDATE dev_team_runs SET body=?,revision=? WHERE id=?",(json.dumps(r),r["revision"],"ui-collaboration-run")); c.commit()',db],{windowsHide:true});
    await click('刷新');await idle();await page.evaluate(()=>[...document.querySelectorAll('.dt-nav-item')].find(b=>b.firstChild.textContent==='成员协作夹具').click());await idle();await fill('补充信息 implement','保留原有历史数据。');
    await page.setViewport({width:390,height:844});await page.screenshot({path:path.join(out,'question-390.png'),fullPage:true});assert.ok(await page.$eval('.dt-body',n=>n.scrollWidth<=n.clientWidth+1));await page.setViewport({width:1180,height:900});await click('提交补充信息');await idle();
    const answered=await host({action:'getRun',runId:collaborationRun.runId});assert.equal(answered.taskAnswers.at(-1).actor,'desktop-user');assert.equal(answered.taskAnswers.at(-1).dispatchId,'ui-question-dispatch');assert.equal(answered.taskAnswers.at(-1).answer,'保留原有历史数据。');assert.equal(answered.tasks[0].status,'pending');assert.equal(answered.status,'running');
    page.once('dialog',dialog=>dialog.accept());await click('停止运行');await idle();assert.equal((await host({action:'getRun',runId:collaborationRun.runId})).status,'cancelled');
    await page.evaluate(()=>[...document.querySelectorAll('.dt-nav-item')].find(b=>b.firstChild.textContent==='运行看板检查目标').click());await idle();await click('归档此运行');await idle();assert.equal((await host({action:'listRuns'})).runs.some(item=>item.runId===run.runId),false);
    await click('查看归档运行');await idle();await page.evaluate(()=>[...document.querySelectorAll('.dt-nav-item')].find(b=>b.firstChild.textContent==='运行看板检查目标').click());await idle();assert.ok((await host({action:'listArchivedRuns'})).runs.some(item=>item.runId===run.runId));await click('恢复此运行');await idle();
    await click('查看当前运行');await idle();await page.evaluate(()=>[...document.querySelectorAll('.dt-nav-item')].find(b=>b.firstChild.textContent==='运行看板检查目标').click());await idle();assert.ok((await host({action:'listRuns'})).runs.some(item=>item.runId===run.runId));
    // Inject a completed proposal only for UI acceptance testing; no native/model work is claimed.
    const fixturePackage=path.join(path.dirname(db),'files','deliveries','ui-fixture');fs.mkdirSync(path.dirname(fixturePackage),{recursive:true});fs.cpSync(project.baselinePath,fixturePackage,{recursive:true});
    execFileSync('python',['-c','import sqlite3,json,sys,hashlib; c=sqlite3.connect(sys.argv[1]); r=json.loads(c.execute("SELECT body FROM dev_team_runs WHERE id=?",("ui-run",)).fetchone()[0]); r["status"]="completed"; r["deliveryStatus"]="needsUserValidation"; r["plan"]["qualityPolicy"]["manualAcceptanceIds"]=["AC-01"]; h=hashlib.sha256(json.dumps(r["plan"],ensure_ascii=False,separators=(",",":")).encode()).hexdigest(); r["pendingDelivery"]={"candidateHash":r["candidateHash"],"packageHash":sys.argv[3],"planHash":h,"evidenceId":"fixture-only"}; r["tasks"][0]["status"]="passed"; r["revision"]+=1; c.execute("UPDATE dev_team_runs SET body=?,revision=? WHERE id=?",(json.dumps(r),r["revision"],"ui-run")); package={"runId":"ui-run","candidateHash":r["candidateHash"],"planHash":h,"packageHash":sys.argv[3],"path":sys.argv[2],"instructions":"UI fixture only; no native execution or delivery certification."}; c.execute("INSERT INTO dev_team_deliveries(run_id,package_hash,body) VALUES(?,?,?)",("ui-run",sys.argv[3],json.dumps(package))); c.commit()',db,fixturePackage,project.manifest.treeHash],{windowsHide:true});
    await click('刷新');await idle();await page.evaluate(()=>[...document.querySelectorAll('.dt-nav-item')].find(b=>b.firstChild.textContent==='运行看板检查目标').click());await idle();await click('打开成果目录');await idle();assert.deepEqual(openedPackages,[fixturePackage]);await fill('验收说明','已核对当前成果');await click('通过此项');await idle();
    let decisions=(await host({action:'runDecisions',runId:run.runId})).decisions;assert.equal(decisions.at(-1).record.actor,'desktop-user');assert.equal(decisions.at(-1).record.note,'已核对当前成果');assert.equal((await host({action:'getRun',runId:run.runId})).deliveryStatus,'needsUserValidation','Recording a user decision never directly accepts delivery');
    await fill('验收说明','仍有待修复的交互');await click('此项未通过');await idle();assert.equal((await host({action:'getRun',runId:run.runId})).deliveryStatus,'rejected');
    await page.setViewport({width:390,height:844});await page.screenshot({path:path.join(out,'acceptance-390.png'),fullPage:true});assert.ok(await page.$eval('.dt-body',n=>n.scrollWidth<=n.clientWidth+1));await page.setViewport({width:1180,height:900});
    const tamper=path.join(fixturePackage,'server.cjs');fs.appendFileSync(tamper,'// changed after validation\n');
    const beforeTamper=await host({action:'getRun',runId:run.runId});await assert.rejects(host({action:'recordAcceptance',operationId:'tampered-package',runId:run.runId,expectedRevision:beforeTamper.revision,requirementId:'AC-01',candidateHash:beforeTamper.candidateHash,packageHash:project.manifest.treeHash,accepted:true,note:'must fail'}),/team_workspace_changed/);
    assert.equal((await host({action:'runDecisions',runId:run.runId})).decisions.length,2);
    await click('刷新');await idle();await page.evaluate(()=>[...document.querySelectorAll('.dt-nav-item')].find(b=>b.firstChild.textContent==='运行看板检查目标').click());await idle();assert.equal(await page.evaluate(()=>[...document.querySelectorAll('#linger-dev-teams button')].find(b=>b.textContent==='通过此项').disabled),true);
    fs.writeFileSync(tamper,'exports.fixture = true;\n');await click('校验成果包');await idle();assert.equal(await page.evaluate(()=>[...document.querySelectorAll('#linger-dev-teams button')].find(b=>b.textContent==='通过此项').disabled),false);
    // UI-only injected active state tests observation; it does not create a native job.
    execFileSync('python',['-c','import sqlite3,json,sys; c=sqlite3.connect(sys.argv[1]); raw=c.execute("SELECT body FROM dev_team_runs WHERE id=?",("ui-run",)).fetchone()[0]; r=json.loads(raw); r["status"]="running"; r["pendingDelivery"]=None; r["deliveryStatus"]="unverified"; r["tasks"][0]["status"]="pending"; r["revision"]+=1; c.execute("UPDATE dev_team_runs SET body=?,revision=? WHERE id=?",(json.dumps(r),r["revision"],"ui-run")); c.commit()',db],{windowsHide:true});
    await click('刷新');await idle();await page.evaluate(()=>[...document.querySelectorAll('.dt-nav-item')].find(b=>b.firstChild.textContent==='运行看板检查目标').click());await idle();
    await page.evaluate(()=>{const original=window.__TAURI_INTERNALS__.invoke;window.__pollActive=0;window.__pollMax=0;window.__TAURI_INTERNALS__.invoke=async(name,args)=>{if(name==='dev_team_request'&&args.request.action==='getRun'){window.__pollActive++;window.__pollMax=Math.max(window.__pollMax,window.__pollActive);const value=await original(name,args);return new Promise(resolve=>{window.__releasePoll=()=>{window.__pollActive--;resolve(value);};});}return original(name,args);};});
    await page.waitForFunction(()=>typeof window.__releasePoll==='function');await new Promise(resolve=>setTimeout(resolve,2200));assert.equal(await page.evaluate(()=>window.__pollMax),1,'Only one active-run poll may be in flight');
    await click('关闭');await page.evaluate(()=>window.__releasePoll());await new Promise(resolve=>setTimeout(resolve,100));const closedCalls=hostCalls;await new Promise(resolve=>setTimeout(resolve,1200));assert.equal(hostCalls,closedCalls,'Closing stops polling and discards a late response');assert.equal(await page.$('#linger-dev-teams'),null,'Closing removes dialog controls');assert.equal(await page.$eval('#app',n=>n.inert),false);assert.equal(await page.$eval('#open',n=>n===document.activeElement),true);
    await page.click('#open');await idle();await click('关闭配置');await idle();const calls=hostCalls;await click('关闭');await page.click('#open');await idle();assert.equal(hostCalls,calls);assert.equal(await page.$eval('.dt-gate',n=>n.textContent.includes('默认关闭')),true);
    assert.deepEqual(errors,[]);console.log(JSON.stringify({passed:true,hostCalls,evidence:out,executionEnabled:false,nativeClientTouched:false}));
  }finally{if(browser)await browser.close();server.closeAllConnections();await new Promise(resolve=>server.close(resolve));}
})().catch(error=>{console.error(error);process.exitCode=1;});
