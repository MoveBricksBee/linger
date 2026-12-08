/* Shared team-task UI. Desktop configuration and a constrained authenticated phone view. */
(() => {
  'use strict';
  if (window.lingerDevTeams) return;
  const desktop=!!window.__TAURI_INTERNALS__?.invoke;
  const caps={analyze:'分析',editCandidate:'修改候选',verify:'验证',review:'独立审查',integrate:'集成',document:'文档'};
  const errors={team_revision_conflict:'内容已被另一窗口修改。当前草稿已保留，请刷新后核对并重新保存。',team_configuration_disabled:'团队配置尚未启用。',team_role_inactive:'所选角色已归档或尚为草稿，请选择可用角色。',team_member_exceeds_role:'成员能力或负责路径超过了所引用角色的范围。',team_invalid_scope:'负责路径须为候选内的相对路径，每行一项；整个候选使用 .',team_invalid_field:'请填写名称、工作指引，并检查输入长度。',team_invalid_member:'请检查成员名称、角色和客户端配置。',team_invalid_role:'角色至少需要一种任务类型和一种能力。',team_configuration_limit:'角色或团队模板已达到 100 项上限。',team_host_timeout:'配置宿主响应超时。请刷新核对，保存不会自动重试。'};
  const state={open:false,busy:false,status:null,roles:[],teams:[],projects:[],goals:[],runs:[],events:[],eventCursor:null,defects:[],showArchived:false,decisions:[],evidenceView:null,deliveryInfo:null,deliveryError:'',tab:desktop?'overview':'goals',draft:null,baseline:'',search:'',error:'',errorDetail:'',loadFailed:false,notice:'',memberRoleChoice:''};
  const loadedTabs=new Set();
  Object.assign(errors,{team_project_absolute_path_required:'请输入项目目录的完整路径。',team_project_import_incomplete:'存在未完成的导入副本，已保留供核对。请刷新检查，系统不会覆盖它。',team_workspace_changed:'目录内容已变化，不能沿用先前的文件指纹。',team_workspace_overlapping_roots:'项目目录不能包含团队存储目录。',team_workspace_link_or_type:'项目中包含链接或不支持的文件类型，请使用普通文件副本。',team_template_archived:'所选团队已归档，请选择可用团队。',team_execution_unverified:'隔离环境和客户端尚未认证，目标可以保存，自动执行暂不可用。',team_acceptance_not_ready:'自动验收尚未完成，当前没有可确认的成果。',team_stale_acceptance:'成果或验收范围已变化，请刷新后重新核对。',team_delivery_missing:'成果包尚未发布，暂不能验收。',team_delivery_changed:'成果包内容已变化，请等待重新生成并验证。',team_stale_delivery:'成果包与当前需求或候选不匹配。',team_operation_reused:'该操作已经登记。请先刷新核对结果；导入参数变更需要新建导入。'});
  const runLabels={prepared:'待启动',running:'进行中',paused:'已暂停',stopping:'停止核对中',cancelled:'已停止',completed:'任务结束',blocked:'需要处理'};
  errors.team_control_conflict='另一项用户控制已经生效，请刷新运行后再操作。';
  errors.team_native_planning_timeout='设计回合超时，已停止并保留已用预算。请核对执行记录后重新执行。';
  Object.assign(errors,{team_execution_active:'团队正在执行，请先在运行看板暂停或停止。',team_independent_tester_missing:'团队需要一位独立测试成员，其能力应包含验证且不包含代码修改或集成。',team_quality_role_missing:'团队需要开发、验证和独立审查职责。',team_goal_execution_exists:'该目标已有运行，请打开原运行，或新建目标。',team_budget_exhausted:'执行轮次、返工次数或总时限已用尽，候选和证据已保留。',team_native_chatgpt_login_required:'当前原生客户端尚未登录 ChatGPT，请先在客户端完成登录。',team_native_shell_missing:'执行环境未找到 PowerShell 7，请检查当前程序的 PATH。',team_execution_stopped:'已停止并收束原生任务。',team_baseline_tests_invalid:'独立检查没有有效执行，成果不会通过验收。请核对执行记录。'});
  Object.assign(errors,{team_handover_not_settled:'当前任务尚未收束，暂停并等待当前任务结束后再接手。',team_member_retired:'该成员已退场，历史身份不能重新接单。',team_answer_not_ready:'当前任务尚不能接收补充信息，请刷新核对。',team_question_missing:'客户端没有返回有效问题，请先核对执行记录。',team_run_limit:'当前运行数量已到上限，请先归档已结束的运行。'});
  errors.team_mobile_desktop_required='这项操作请回到桌面端的团队任务完成。';
  errors.team_mobile_result_unconfirmed='上一项保存或启动的结果尚未确认，请先点击刷新并核对目标和运行记录。';
  errors.team_mobile_timeout='连接超时，操作结果可能尚未确认。请刷新核对后再操作；保存和启动不会自动重试，关闭界面不会停止后台团队任务。';
  const executionPhases={preflight:'执行环境检查',preflight_passed:'环境检查通过',planning:'制定独立检查',baseline:'核对原始输入',development:'开发中',task_checks:'检查任务输出',candidate_checks:'检查封存候选',candidate_review:'独立审查',clean_checks:'检查干净成果包',review:'最终检查与审查',acceptance:'等待桌面验收',completed:'运行结束',blocked:'需要处理',paused:'已暂停',cancelled:'已停止'};
  const deliveryLabels={unverified:'尚未验收',needsUserValidation:'待人工验收',rejected:'验收未通过',accepted:'已验收',validating:'验证中',integrating:'正在集成与复验',automated:'自动技术交付完成'};
  const historyRoles=new Map(),expandedMembers=new Set();let root,panel,body,nav,alert,gate,previousFocus,appWasInert=false,pollTimer,pollFailures=0,pollInFlight=false,pollEpoch=0,goalExecution=null,runExecution=null,phoneHistoryActive=false,phoneHistoryClosing=false,phoneHistoryReopen=false,phoneAfterClose=null,phoneExitQueued=false,openingEpoch=0,phoneUnconfirmedNotice='';
  const phoneRequests=new Map(),phoneReadActions=new Set(['list','getRole','getTeam','roleHistory','listProjects','getProject','listGoals','getGoal','getGoalExecution','listRuns','listArchivedRuns','getRun','runEvents','getRunEvidence','runDecisions','runDefects','getRunExecution','getDelivery']);
  const phoneHasMutation=()=>[...phoneRequests.values()].some(request=>request.mutation);
  const cancelled=()=>Object.assign(new Error('team_mobile_request_cancelled'),{teamCancelled:true});
  const id=prefix=>prefix+'-'+(crypto.randomUUID?.()||Array.from(crypto.getRandomValues(new Uint8Array(16)),n=>n.toString(16).padStart(2,'0')).join(''));
  const copy=value=>JSON.parse(JSON.stringify(value));
  const node=(tag,cls,text)=>{const n=document.createElement(tag);if(cls)n.className=cls;if(text!=null)n.textContent=text;return n;};
  const icons={overview:'M3 3h7v7H3z M14 3h7v7h-7z M3 14h7v7H3z M14 14h7v7h-7z',projects:'M3 7V5h6l2 2h10v12H3z',teams:'M16 21v-2a4 4 0 0 0-4-4H6a4 4 0 0 0-4 4v2 M9 11a4 4 0 1 0 0-8 4 4 0 0 0 0 8 M22 21v-2a4 4 0 0 0-3-3.87 M16 3.13a4 4 0 0 1 0 7.75',goals:'M12 22a10 10 0 1 0 0-20 10 10 0 0 0 0 20 M12 18a6 6 0 1 0 0-12 6 6 0 0 0 0 12 M12 14a2 2 0 1 0 0-4 2 2 0 0 0 0 4',runs:'M8 5v14l11-7z',roles:'M20 21v-2a7 7 0 0 0-14 0v2 M13 11a4 4 0 1 0 0-8 4 4 0 0 0 0 8'};
  function icon(key){const svg=document.createElementNS('http://www.w3.org/2000/svg','svg');svg.setAttribute('viewBox','0 0 24 24');svg.setAttribute('fill','none');svg.setAttribute('stroke','currentColor');svg.setAttribute('stroke-width','1.6');svg.setAttribute('stroke-linecap','round');svg.setAttribute('stroke-linejoin','round');svg.setAttribute('aria-hidden','true');svg.classList.add('dt-icon');const path=document.createElementNS(svg.namespaceURI,'path');path.setAttribute('d',icons[key]||icons.overview);svg.append(path);return svg;}
  async function invoke(name,args={}){
    if(desktop)return window.__TAURI_INTERNALS__.invoke('dev_team_'+name,args);
    const query=new URLSearchParams(location.search),hash=new URLSearchParams(location.hash.slice(1));
    let savedToken='',savedAccount='';try{savedToken=localStorage.getItem('linger.mobile.token')||'';savedAccount=localStorage.getItem('linger.mobile.accountSession')||'';}catch{}
    const token=hash.get('k')||query.get('k')||savedToken,account=hash.get('s')||query.get('s')||savedAccount;
    const auth=token?'k='+encodeURIComponent(token):'s='+encodeURIComponent(account);
    let payload;if(name==='request'){if(args.request.action==='answerRunTask'){const {action,...fields}=args.request;payload={action:'answerTask',...fields};}else payload={action:'request',request:args.request};}else if(name==='set_enabled')payload={action:'setEnabled',enabled:args.enabled};else if(name!=='status')throw Error('team_mobile_desktop_required');
    const epoch=openingEpoch,controller=new AbortController(),mutation=name==='set_enabled'||name==='request'&&!phoneReadActions.has(args.request?.action);
    if(mutation&&phoneUnconfirmedNotice)throw new Error('team_mobile_result_unconfirmed');
    let timeout,rejectInterrupted;const interrupted=new Promise((_,reject)=>{rejectInterrupted=reject;});
    const cancel=error=>{rejectInterrupted(error);controller.abort();};phoneRequests.set(controller,{mutation,cancel});
    timeout=setTimeout(()=>cancel(new Error('team_mobile_timeout')),70000);
    try{
      const result=(async()=>{if(window.lingerMobileApi)return window.lingerMobileApi('/api/dev-teams',payload,{signal:controller.signal});const response=await fetch('/api/dev-teams?'+auth,payload?{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(payload),signal:controller.signal}:{signal:controller.signal});
        const value=await response.json();if(!response.ok||value?.error)throw Object.assign(new Error(value?.error||'团队任务连接失败'),{teamServerResponse:true});return value;})();
      const value=await Promise.race([result,interrupted]);if(epoch!==openingEpoch)throw cancelled();return value;
    }catch(error){if(epoch!==openingEpoch)throw cancelled();if(mutation&&!error.teamServerResponse&&!error.teamCancelled)phoneUnconfirmedNotice=errors.team_mobile_result_unconfirmed+' 关闭界面不会停止后台团队任务。';throw error;}finally{clearTimeout(timeout);phoneRequests.delete(controller);}
  }
  const request=value=>invoke('request',{request:value});
  const executionMessage=value=>{const message=String(value||'');const question='team_planning_needs_input:';if(message.startsWith(question))return message.slice(question.length);if(/^team_host_(start|executable)/.test(message))return '无法启动本机配置服务。Linger 的程序文件可能已被移动或替换，请重新启动 Linger 后重试。';return errors[message]||message;};
  const dirty=()=>state.draft&&JSON.stringify(state.draft)!==state.baseline;
  const canLeave=()=>!dirty()||window.confirm('当前修改尚未保存，放弃这些修改？');
  let actionOpener=null,busyFocus=null;
  const button=(text,fn,primary=false)=>{const b=node('button','dt-button'+(primary?' dt-primary':''),text);b.type='button';b.dataset.dtFocus='button:'+text;b.disabled=state.busy;b.addEventListener('click',event=>{actionOpener=b;try{return fn(event);}finally{actionOpener=null;}});return b;};
  function focusToken(active=document.activeElement){if(!root?.contains(active)||!active.dataset.dtFocus)return null;return{key:active.dataset.dtFocus,member:active.closest('[data-member-id]')?.dataset.memberId,start:active.selectionStart,end:active.selectionEnd};}
  function restoreFocus(token){if(!token||!state.open)return;const target=[...root.querySelectorAll('[data-dt-focus]')].find(n=>n.dataset.dtFocus===token.key&&n.closest('[data-member-id]')?.dataset.memberId===token.member&&!n.disabled&&n.getClientRects().length)||body.querySelector('.dt-footer button:not(:disabled)')||root.querySelector('[data-dt-close]');target?.focus({preventScroll:true});if(typeof token.start==='number'&&target?.setSelectionRange)target.setSelectionRange(token.start,token.end);}
  function field(parent,label,value,change,{area=false,wide=false,required=false,placeholder=''}={}){
    const wrap=node('label','dt-field'+(wide?' dt-wide':''),label),input=node(area?'textarea':'input');
    input.value=value||'';input.dataset.dtFocus=label;input.required=required;input.placeholder=placeholder;input.disabled=state.busy;
    input.addEventListener('input',()=>{change(input.value);state.notice='';});wrap.append(input);parent.append(wrap);return input;
  }
  function select(parent,label,options,value,change){
    const wrap=node('label','dt-field',label),input=node('select');input.dataset.dtFocus=label;input.disabled=state.busy;
    for(const [v,t]of options){const o=node('option','',t);o.value=v;input.append(o);}input.value=value;
    input.addEventListener('change',()=>change(input.value));wrap.append(input);parent.append(wrap);return input;
  }
  function capabilities(parent,values,available,change){
    const group=node('fieldset','dt-caps');group.append(node('legend','','可申请能力（实际执行仍受环境与任务授权限制）'));
    for(const cap of available){const label=node('label','dt-check'),input=node('input');input.type='checkbox';input.checked=values.includes(cap);input.disabled=state.busy;
      input.addEventListener('change',()=>change([...group.querySelectorAll('input:checked')].map(n=>n.value)));input.value=cap;input.dataset.dtFocus='cap:'+cap;label.append(input,document.createTextNode(caps[cap]));group.append(label);}
    parent.append(group);
  }
  function setDraft(value){state.draft=copy(value);state.baseline=JSON.stringify(state.draft);state.notice='';render();}
  let pendingConfirmation='';
  function confirmSuccess(message){state.notice='';pendingConfirmation=message;}
  async function busy(action){
    if(state.busy)return;const focus=focusToken(actionOpener||document.activeElement),epoch=openingEpoch;busyFocus=focus;pendingConfirmation='';state.busy=true;state.error='';state.errorDetail='';render();
    try{await action();}catch(e){pendingConfirmation='';if(!e.teamCancelled&&(desktop||epoch===openingEpoch)){const message=String(e?.message||e);state.error=executionMessage(message);state.errorDetail=message;}}
    finally{if(desktop||epoch===openingEpoch){state.busy=false;render();restoreFocus(focus);if(state.error)window.lingerInteractions?.notify(state.error,'error',{surface:panel});if(!desktop&&(phoneExitQueued||phoneAfterClose)){phoneExitQueued=false;close({approved:true});}}}
  }
  async function refresh(){
    try{
      if(state.tab==='overview'){const [config,projects,goals,runs]=await Promise.all([request({action:'list'}),request({action:'listProjects'}),request({action:'listGoals'}),request({action:'listRuns'})]);Object.assign(state,{roles:config.roles,teams:config.teams,projects:projects.projects,goals:goals.goals,runs:runs.runs});for(const tab of ['roles','teams','projects','goals','runs'])loadedTabs.add(tab);}
      else if(state.tab==='projects')state.projects=(await request({action:'listProjects'})).projects;
      else if(state.tab==='runs')state.runs=(await request({action:state.showArchived?'listArchivedRuns':'listRuns'})).runs;
      else if(state.tab==='goals'){const results=await Promise.all([request({action:'listGoals'}),request({action:'listProjects'}),request({action:'list'})]);state.goals=results[0].goals;state.projects=results[1].projects;state.roles=results[2].roles;state.teams=results[2].teams;}
      else {const data=await request({action:'list'});state.roles=data.roles;state.teams=data.teams;}
      loadedTabs.add(state.tab);state.loadFailed=false;
    }catch(error){if(!error.teamCancelled)state.loadFailed=true;throw error;}
  }
  async function loadRole(roleId,revision){const key=roleId+'@'+revision;if(!historyRoles.has(key))historyRoles.set(key,await request({action:'getRole',roleId,revision}));return historyRoles.get(key);}
  async function reload(){if(!canLeave())return;await busy(async()=>{state.status=await invoke('status');if(state.status.configurationEnabled)await refresh();if(!desktop)phoneUnconfirmedNotice='';state.draft=null;state.baseline='';});}
  async function choose(value){if(!canLeave())return;await busy(async()=>{
    if(state.tab==='projects'){setDraft(await request({action:'getProject',projectId:value.projectId}));return;}
    if(state.tab==='goals'){goalExecution=await request({action:'getGoalExecution',goalId:value.goalId});setDraft(await request({action:'getGoal',goalId:value.goalId}));return;}
    if(state.tab==='runs'){await loadRun(value.runId);return;}
    const detail=state.tab==='roles'?await loadRole(value.roleId,value.revision):await request({action:'getTeam',teamId:value.teamId,revision:value.revision});
    if(state.tab==='teams')for(const m of detail.members)await loadRole(m.roleRef.roleId,m.roleRef.revision);
    setDraft(detail);
  });}
  function switchTab(tab,create=false){if(!canLeave()||state.busy)return;clearTimeout(pollTimer);pollEpoch++;state.tab=tab;state.draft=null;state.baseline='';state.search='';state.error='';state.evidenceView=null;return busy(async()=>{await refresh();if(create)({projects:newProject,teams:newTeam,roles:newRole,goals:newGoal})[tab]?.();});}
  function newProject(){if(!canLeave())return;setDraft({projectId:id('project'),operationId:id('import'),name:'',sourcePath:''});}
  function newGoal(projectId){if(!canLeave())return;const team=state.teams.find(t=>!t.archived);setDraft({goalId:id('goal'),revision:0,title:'',requirement:'',projectId:projectId||state.projects[0]?.projectId||'',teamId:team?.teamId||'',teamRevision:team?.revision||0,maxAttempts:24,maxReworks:2,maxDurationMs:7200000});}
  async function loadRun(runId){pollEpoch++;clearTimeout(pollTimer);const [run,events,decisions,defects,job,status]=await Promise.all([request({action:'getRun',runId}),request({action:'runEvents',runId,afterSeq:0}),request({action:'runDecisions',runId}),request({action:'runDefects',runId}),request({action:'getRunExecution',runId}),invoke('status')]);runExecution=job;state.status=status;state.defects=defects.defects;state.events=events.events;state.eventCursor=events.nextAfterSeq;state.decisions=decisions.decisions;state.evidenceView=null;await verifyDelivery(run);setDraft(decorateRun(run));}
  function decorateRun(run){return {...run,uiAcceptanceNote:'',uiTaskAnswers:{},uiDefect:{summary:'',reproduction:'',expected:'',actual:''}};}
  async function verifyDelivery(run){state.deliveryInfo=null;state.deliveryError='';if(!run.pendingDelivery)return;try{state.deliveryInfo=await request({action:'getDelivery',runId:run.runId,packageHash:run.pendingDelivery.packageHash});}catch(e){if(e.teamCancelled)throw e;const message=String(e?.message||e);state.deliveryError=errors[message]||message;}}
  async function controlRun(control){const d=state.draft;if(control==='stop'&&d.status!=='prepared'&&!window.confirm('停止本次运行？已有内容会保留，当前任务将等待写入收束。'))return;await busy(async()=>{await request({action:'controlRunIntent',operationId:id('control'),runId:d.runId,expectedControlRevision:d.controlRevision,control});await refresh();await loadRun(d.runId);});}
  async function startGoal(){if(!panel.reportValidity())return;await busy(async()=>{
    let d=state.draft;
    if(!d.revision||dirty()){d=await request({action:'saveGoal',operationId:id('goal-save'),goal:copy(d)});setDraft(d);}
    goalExecution=await request({action:'startGoal',operationId:id('goal-start'),goalId:d.goalId,expectedGoalRevision:d.revision});
    state.notice='正在检查并启动团队。成员在独立后台会话执行，普通聊天控制可继续使用。';
  });}
  async function openGoalRun(){if(!goalExecution?.runId)return;await busy(async()=>{const runId=goalExecution.runId;state.status=await invoke('status');state.tab='runs';await refresh();await loadRun(runId);});}
  async function stopGoal(){await busy(async()=>{goalExecution=await request({action:'stopGoal',operationId:id('goal-stop'),goalId:state.draft.goalId,expectedGoalRevision:goalExecution.goal.revision});});}
  async function stopFinalization(){await busy(async()=>{await request({action:'stopGoal',operationId:id('final-stop'),goalId:runExecution.goal.goalId,expectedGoalRevision:runExecution.goal.revision});state.notice='正在停止后续执行，等待原生任务收束。';await loadRun(state.draft.runId);});}
  async function retryExecution(){await busy(async()=>{await request({action:'startGoal',operationId:id('execution-retry'),goalId:runExecution.goal.goalId,expectedGoalRevision:runExecution.goal.revision});state.notice='正在重新检查环境并核对上一轮状态。';await loadRun(state.draft.runId);});}
  function scheduleGoalRefresh(){
    clearTimeout(pollTimer);if(pollInFlight||!state.open||state.tab!=='goals'||document.hidden||!state.draft?.revision||!goalExecution||['completed','blocked','cancelled'].includes(goalExecution.status))return;
    const goalId=state.draft.goalId,epoch=pollEpoch;
    pollTimer=setTimeout(async()=>{if(state.busy||dirty()){scheduleGoalRefresh();return;}pollInFlight=true;
      try{const job=await request({action:'getGoalExecution',goalId});if(epoch!==pollEpoch||state.tab!=='goals'||state.draft?.goalId!==goalId)return;goalExecution=job;state.status=await invoke('status');render();}catch(e){if(epoch===pollEpoch&&state.open&&!e.teamCancelled)state.error=String(e?.message||e);}finally{pollInFlight=false;scheduleGoalRefresh();}
    },1500);
  }
  function scheduleRunRefresh(){
    clearTimeout(pollTimer);if(pollInFlight||!state.open||state.tab!=='runs'||document.hidden||!state.draft||!(['running','paused','stopping','blocked'].includes(state.draft.status)||(state.draft.status==='completed'&&!['accepted','rejected'].includes(state.draft.deliveryStatus))))return;
    pollTimer=setTimeout(async()=>{if(state.busy||dirty()){scheduleRunRefresh();return;}pollInFlight=true;const epoch=pollEpoch,runId=state.draft.runId,afterSeq=state.events.at(-1)?.seq||0;
      try{const [run,page,decisions,job,status]=await Promise.all([request({action:'getRun',runId}),request({action:'runEvents',runId,afterSeq}),request({action:'runDecisions',runId}),request({action:'getRunExecution',runId}),invoke('status')]);if(epoch!==pollEpoch||!state.open||state.tab!=='runs'||state.draft?.runId!==runId||run.revision<state.draft.revision||state.busy||dirty())return;runExecution=job;state.status=status;if(state.deliveryInfo?.packageHash!==run.pendingDelivery?.packageHash){state.deliveryInfo=null;state.deliveryError='';}state.draft=decorateRun(run);state.baseline=JSON.stringify(state.draft);state.decisions=decisions.decisions;state.events.push(...page.events);state.events=state.events.slice(-200);state.eventCursor=page.nextAfterSeq;pollFailures=0;render();}
      catch(e){pollFailures++;}finally{pollInFlight=false;scheduleRunRefresh();}
    },Math.min(8000,1000*2**Math.min(pollFailures,3)));
  }
  async function recordAcceptance(requirementId,accepted){const d=state.draft,p=d.pendingDelivery;await busy(async()=>{await request({action:'recordAcceptance',operationId:id('acceptance'),runId:d.runId,expectedRevision:d.revision,requirementId,candidateHash:p.candidateHash,packageHash:p.packageHash,accepted,note:d.uiAcceptanceNote});await loadRun(d.runId);await refresh();confirmSuccess('已记录你的验收结果，交付通过仍需系统最终复核。');});}
  async function setAdmission(memberId,acceptingTasks){const d=state.draft;await busy(async()=>{await request({action:'setRunMemberAdmission',operationId:id('admission'),runId:d.runId,expectedControlRevision:d.controlRevision,memberId,acceptingTasks});await loadRun(d.runId);confirmSuccess('已更新接单状态，当前任务继续使用原有分配。');});}
  async function answerTask(task){const d=state.draft;await busy(async()=>{await request({action:'answerRunTask',operationId:id('answer'),runId:d.runId,expectedControlRevision:d.controlRevision,taskId:task.definition.id,dispatchId:task.attempts.at(-1).dispatchId,answer:d.uiTaskAnswers[task.definition.id]||''});await loadRun(d.runId);confirmSuccess('补充信息已记录，将随下一轮交接传给成员。');});}
  async function replaceMember(entry){const d=state.draft,name=window.prompt('接替成员称呼',entry.member.name+' 接替');if(name===null)return;await busy(async()=>{await request({action:'replaceRunMember',operationId:id('replace'),runId:d.runId,expectedControlRevision:d.controlRevision,previousMemberId:entry.member.memberId,member:{...copy(entry.member),memberId:id('member'),name,acceptingTasks:true}});await loadRun(d.runId);confirmSuccess('新成员已接手后续任务，原成员与历史结果保留。');});}
  async function archiveRun(restore){const d=state.draft;await busy(async()=>{await request({action:restore?'restoreRun':'archiveRun',operationId:id('archive-run'),runId:d.runId,expectedControlRevision:d.controlRevision});state.draft=null;state.baseline='';await refresh();confirmSuccess(restore?'运行已恢复到列表。':'运行已归档，历史记录和文件保留。');});}
  async function createDefectGoal(defect){await busy(async()=>{const goal=await request({action:'createDefectGoal',operationId:id('defect-goal'),defectId:defect.defectId});confirmSuccess('修复目标已创建，输入来自该交付版本。');pollEpoch++;clearTimeout(pollTimer);state.tab='goals';await refresh();setDraft(goal);});}
  async function reportDefect(){const d=state.draft;await busy(async()=>{await request({action:'reportRunDefect',operationId:id('defect'),runId:d.runId,packageHash:state.deliveryInfo.packageHash,...d.uiDefect});await loadRun(d.runId);confirmSuccess('缺陷已绑定到该交付版本。');});}
  function newRole(source){if(!canLeave())return;state.tab='roles';setDraft(source?{...copy(source),roleId:id('role'),revision:0,builtin:false,lifecycle:'active',name:source.name+' 副本'}:{roleId:id('role'),revision:0,builtin:false,name:'',description:'',instructions:'',taskKinds:['分析'],inputs:'原始需求与有效候选证据',deliverables:'',capabilities:['analyze'],ownedPaths:['.'],lifecycle:'active'});}
  async function addMember(summary){await busy(async()=>{const role=await loadRole(summary.roleId,summary.revision),memberId=id('member');expandedMembers.add(memberId);state.draft.members.push({memberId,name:role.name+' '+(state.draft.members.filter(m=>m.roleRef.roleId===role.roleId).length+1),roleRef:{roleId:role.roleId,revision:role.revision},client:'chatgpt',modelPreference:'',capabilities:[...role.capabilities],ownedPaths:[...role.ownedPaths],acceptingTasks:true});});}
  async function changeMemberRole(member,value){await busy(async()=>{
    const [roleId,revision]=value.split('@'),role=await loadRole(roleId,Number(revision));
    const contains=(parent,path)=>parent==='.'||path===parent||path.startsWith(parent+'/');
    const paths=[...new Set(member.ownedPaths.flatMap(path=>role.ownedPaths.flatMap(parent=>contains(parent,path)?[path]:contains(path,parent)?[parent]:[])))];
    member.roleRef={roleId:role.roleId,revision:role.revision};
    member.capabilities=member.capabilities.filter(cap=>role.capabilities.includes(cap));member.ownedPaths=paths;
    if(member.capabilities.length&&paths.length)confirmSuccess('已切换角色版本，能力与路径保留原分工和新角色的交集。');else state.notice='新角色与原分工没有完整交集，请明确选择能力并填写负责路径后保存。';
  });}
  function newTeam(source){if(!canLeave())return;state.tab='teams';setDraft(source?{...copy(source),teamId:id('team'),revision:0,archived:false,name:source.name+' 副本',members:source.members.map(m=>({...copy(m),memberId:id('member')}))}:{teamId:id('team'),revision:0,name:'',brief:'',members:[],archived:false});}
  async function save(){
    if(!panel.reportValidity())return;
    if(state.tab==='projects'){await busy(async()=>{const d=state.draft,saved=await request({action:'importProject',operationId:d.operationId,projectId:d.projectId,name:d.name,sourcePath:d.sourcePath});await refresh();setDraft(saved);confirmSuccess('项目副本已保存并校验，原目录保持原样。');});return;}
    if(state.tab==='goals'){await busy(async()=>{const saved=await request({action:'saveGoal',operationId:id('goal-save'),goal:copy(state.draft)});await refresh();setDraft(saved);confirmSuccess('目标已保存，可检查并开始执行。');});return;}
    await busy(async()=>{const draft=copy(state.draft);if(state.tab==='roles'&&draft.lifecycle==='archived')draft.lifecycle='active';if(state.tab==='teams')draft.archived=false;const saved=await request({action:state.tab==='roles'?'saveRole':'saveTeam',operationId:id('save'),[state.tab==='roles'?'role':'team']:draft});await refresh();setDraft(saved);confirmSuccess('已保存；已有版本和历史引用保持不变。');});
  }
  async function archive(){
    if(!canLeave())return;
    await busy(async()=>{const d=state.draft;await request(state.tab==='roles'?{action:'archiveRole',operationId:id('archive'),roleId:d.roleId,expectedRevision:d.revision}:{action:'archiveTeam',operationId:id('archive'),teamId:d.teamId,expectedRevision:d.revision});await refresh();state.draft=null;state.baseline='';confirmSuccess('已归档，历史版本仍保留。');});
  }
  async function recommendedTeam(){
    if(!canLeave())return;
    await busy(async()=>{
      const active=state.roles.filter(r=>r.lifecycle==='active');
      const choices=[['builtin-backend','开发成员',r=>r.capabilities.includes('editCandidate')],['builtin-test','独立测试',r=>r.capabilities.includes('verify')&&!r.capabilities.some(c=>['editCandidate','integrate'].includes(c))],['builtin-review','独立审查',r=>r.capabilities.includes('review')&&!r.capabilities.some(c=>['editCandidate','integrate'].includes(c))]];
      const members=await Promise.all(choices.map(async([preferred,name,eligible])=>{const summary=active.find(r=>r.roleId===preferred&&eligible(r))||active.find(eligible);if(!summary)throw Error('请先在角色库准备开发、独立测试和独立审查角色。');const role=await loadRole(summary.roleId,summary.revision);return{memberId:id('member'),name,roleRef:{roleId:role.roleId,revision:role.revision},client:'chatgpt',modelPreference:'',capabilities:[...role.capabilities],ownedPaths:[...role.ownedPaths],acceptingTasks:true};}));
      state.tab='teams';setDraft({teamId:id('team'),revision:0,name:'标准开发团队',brief:'围绕原始目标完成开发、独立测试和独立审查，交付后由用户验收。',members,archived:false});state.baseline='';confirmSuccess('推荐配置已填入。核对成员后点击“保存团队模板”，再创建项目目标。');
    });
  }
  function disableConfiguration(){if(canLeave())busy(async()=>{state.status=await invoke('set_enabled',{enabled:false});state.draft=null;state.baseline='';state.roles=[];state.teams=[];loadedTabs.clear();state.loadFailed=false;});}
  function navFooter(){if(!desktop)return;const foot=node('div','dt-nav-foot');foot.append(node('strong','','本机团队执行'),node('p','','Windows · 自包含 Node 项目'));const off=button('关闭配置',disableConfiguration);off.classList.add('dt-link-button');off.title='关闭本次配置入口，已保存的项目和模板会保留';foot.append(off);nav.append(foot);}
  function renderOverview(){
    const teams=state.teams.filter(t=>!t.archived),activeRuns=state.runs.filter(r=>['running','paused','stopping','blocked'].includes(r.status));
    const ready=[!!state.projects.length,!!teams.length,!!state.goals.length],completed=ready.filter(Boolean).length;
    const hero=node('section','dt-hero');hero.append(node('p','dt-eyebrow','团队协作 / 工作台'),node('h2','',state.goals.length?'项目有目标，协作有进度':'开始你的第一个团队任务'),node('p','dt-lead','导入项目副本，配置团队并写下目标。执行后跟踪每个阶段，检查成果并完成验收。'));
    const actions=node('div','dt-actions');if(!ready[0])actions.append(button('导入第一个项目',()=>switchTab('projects',true),true));else if(!ready[1])actions.append(button('使用推荐团队',recommendedTeam,true));else if(!ready[2])actions.append(button('创建项目目标',()=>switchTab('goals',true),true));else actions.append(button(activeRuns.length?'查看当前运行':'查看项目目标',()=>switchTab(activeRuns.length?'runs':'goals'),true));actions.append(node('span','dt-meta','保存配置和目标后，点击开始才会执行任务。'));hero.append(actions);body.append(hero);
    const stats=node('div','dt-overview-stats');for(const [tab,label,value]of [['projects','项目副本',state.projects.length],['teams','可用团队',teams.length],['goals','项目目标',state.goals.length],['runs','待关注运行',activeRuns.length]]){const b=button('',()=>switchTab(tab));b.dataset.dtFocus='stat:'+tab;b.classList.add('dt-stat');b.append(icon(tab),node('strong','',String(value)),node('span','',label));stats.append(b);}body.append(stats);
    const section=node('section','dt-setup');const head=node('div','dt-section-heading');head.append(node('h3','','从准备到交付'),node('span','dt-meta','准备进度 '+completed+' / 3'));section.append(head);
    const steps=node('ol','dt-steps');const definitions=[['projects','导入项目','选择本机文件夹，生成独立开发副本。',ready[0],false],['teams','配置团队','开发、独立测试、独立审查各司其职。',ready[1],false],['goals','创建目标','写清需求与验收标准，再检查并开始执行。',ready[2],!ready[0]||!ready[1]],['runs','跟踪与验收','查看执行进度、检查证据并验收成果。',false,!state.runs.length]];
    definitions.forEach(([tab,title,description,done,blocked],index)=>{const li=node('li','dt-step'+(done?' dt-step-done':''));const b=button('',()=>tab==='teams'&&!done?recommendedTeam():switchTab(tab,!done&&tab!=='runs'));b.dataset.dtFocus='step:'+tab;b.classList.add('dt-step-action');b.disabled=state.busy||blocked;b.title=blocked?(tab==='goals'?'先导入项目并保存团队模板':'开始执行后可查看运行'):title;const text=node('span','dt-step-copy');text.append(node('strong','',title),node('span','',description));b.append(node('span','dt-step-number',done?'✓':String(index+1).padStart(2,'0')),text,node('span','dt-step-state',done?'已准备':blocked?'待前序完成':'去准备'));li.append(b);steps.append(li);});section.append(steps);body.append(section);
    const bottom=node('div','dt-overview-bottom'),team=node('section','dt-guide-card');team.append(node('p','dt-eyebrow','推荐配置'),node('h3','','三种职责，一个交付目标'),node('p','dt-meta','开发实现 → 独立测试 → 独立审查。先使用标准配置，再按项目调整成员和负责范围。'));team.append(button('使用推荐团队',recommendedTeam));const info=node('section','dt-guide-card dt-howto');info.append(node('h3','','开始前，你需要知道'));const list=node('ul');for(const text of ['当前支持 Windows 上的自包含 Node 项目。','任务使用现有 ChatGPT 登录，在本机后台执行。','源项目保留；交付成果需在电脑上检查与验收。'])list.append(node('li','',text));info.append(list);bottom.append(team,info);body.append(bottom);
  }
  function renderNav(){
    nav.replaceChildren();if(desktop)nav.append(node('p','dt-nav-heading','工作台'));const tabs=node('div','dt-tabs');for(const [key,label]of (desktop?[['overview','总览'],['projects','项目'],['teams','团队模板'],['goals','目标'],['runs','运行'],['roles','角色库']]:[['goals','目标'],['runs','运行']])){const b=button(label,()=>switchTab(key));b.setAttribute('aria-pressed',String(state.tab===key));if(desktop){b.prepend(icon(key));if(key!=='overview'&&loadedTabs.has(key))b.dataset.count=String(state[key].length);}tabs.append(b);}nav.append(tabs);
    if(state.tab==='overview'){navFooter();return;}
    nav.append(node('div','dt-nav-caption',({teams:'团队模板',roles:'角色列表',projects:'项目副本',goals:'项目目标',runs:state.showArchived?'已归档运行':'当前运行'})[state.tab]));
    if(state.loadFailed){nav.append(node('p','dt-meta','列表未加载，请重试连接。'));navFooter();return;}
    if(state.busy&&!loadedTabs.has(state.tab)){nav.append(node('p','dt-meta','正在读取列表…'));navFooter();return;}
    if(['projects','goals','runs'].includes(state.tab)){renderWorkNav();navFooter();return;}
    const search=node('input','dt-search');search.dataset.dtFocus='search';search.placeholder='搜索名称或职责';search.setAttribute('aria-label','搜索角色或团队');search.value=state.search;search.disabled=state.busy;nav.append(search);
    nav.append(button(state.tab==='roles'?'+ 新增角色':'+ 创建团队',()=>state.tab==='roles'?newRole():newTeam()));
    const list=node('div');nav.append(list);
    const items=()=>{list.replaceChildren();const source=state.tab==='roles'?state.roles:state.teams;for(const item of source.filter(x=>(x.name+' '+(x.description||'')).toLowerCase().includes(state.search.toLowerCase()))){
      const key=state.tab==='roles'?'roleId':'teamId',b=node('button','dt-nav-item',item.name);b.type='button';b.dataset.dtFocus='item:'+item[key];b.disabled=state.busy;b.setAttribute('aria-current',state.draft?.[key]===item[key]?'page':'false');
      b.append(node('div','dt-meta',state.tab==='roles'?(item.lifecycle==='archived'?'已归档':item.lifecycle==='draft'?'草稿':item.builtin?'内置':'自定义')+' · 第 '+item.revision+' 版':(item.archived?'已归档 · ':'')+item.memberCount+' 名成员'));b.addEventListener('click',()=>choose(item));list.append(b);
    }if(!list.children.length)list.append(node('p','dt-meta',state.search?'没有匹配的配置':state.tab==='teams'?'尚未创建团队模板':'尚未添加角色'));};items();search.addEventListener('input',()=>{state.search=search.value;items();});navFooter();
  }
  function renderWorkNav(){
    if(state.tab==='runs')nav.append(button(state.showArchived?'查看当前运行':'查看归档运行',()=>{if(!canLeave())return;state.showArchived=!state.showArchived;state.draft=null;state.baseline='';busy(refresh);}));
    const source=state[state.tab],key={projects:'projectId',goals:'goalId',runs:'runId'}[state.tab];
    if(state.tab!=='runs')nav.append(button(state.tab==='projects'?'+ 导入项目':'+ 新建目标',()=>state.tab==='projects'?newProject():newGoal()));
    for(const item of source){const label=item.name||item.title||'项目运行',b=button(label,()=>choose(item));b.classList.add('dt-nav-item');b.dataset.dtFocus='item:'+item[key];b.setAttribute('aria-current',state.draft?.[key]===item[key]?'page':'false');b.append(node('div','dt-meta',state.tab==='projects'?item.fileCount+' 个文件':state.tab==='goals'?'待规划':runLabels[item.status]||'待核对'));nav.append(b);}
    if(!source.length)nav.append(node('p','dt-meta',state.tab==='runs'?'还没有运行。先导入项目并保存目标。':'尚未保存内容。'));
  }
  function renderProject(){
    const d=state.draft;body.append(node('h2','',d.manifest?d.name:'导入项目'));
    if(!d.manifest){body.append(node('p','dt-meta','复制项目输入并校验文件，保留原目录中的未提交内容。依赖缓存、.git 与 .env 等本地凭据不导入。'));field(body,'项目名称',d.name,v=>d.name=v,{required:true});field(body,'项目目录',d.sourcePath,v=>d.sourcePath=v,{required:true,placeholder:'项目文件夹的完整路径'});return;}
    body.append(node('p','dt-meta',d.manifest.files.length+' 个文件 · '+d.manifest.directories.length+' 个目录'));
    const details=node('details','dt-record');details.append(node('summary','','输入与副本位置'),node('p','',d.sourcePath),node('p','',d.baselinePath));body.append(details);
    if(d.manifest.excluded.length)body.append(node('p','dt-warning','未导入：'+d.manifest.excluded.slice(0,20).join('、')));
    body.append(button('为此项目新建目标',()=>{if(!canLeave())return;const project=d.projectId;state.tab='goals';state.draft=null;state.baseline='';busy(async()=>{await refresh();newGoal(project);});},true));
  }
  function appendElapsed(parent,job,tag='p'){
    if(!job||!['queued','running','stopping'].includes(job.status)||['completed','cancelled','blocked','paused'].includes(job.phase))return;
    const started=job.startedAtMs,now=Date.now();if(typeof started!=='number'||!Number.isFinite(started)||started<=0||started>now)return;
    const seconds=Math.floor((now-started)/1000),elapsed=node(tag,tag==='p'?'dt-meta':'','已用 '+Math.floor(seconds/60)+'m'+String(seconds%60).padStart(2,'0')+'s');elapsed.dataset.dtElapsed='';parent.append(elapsed);
  }
  function renderGoal(){
    const d=state.draft;body.append(node('h2','',d.revision?'项目目标':'新建目标'),node('p','dt-meta','保留需求原文、项目输入和团队配置。保存目标不会启动模型。'));
    if(!state.projects.length||!state.teams.some(t=>!t.archived))body.append(node('p','dt-warning',desktop?'先导入项目并保存一个团队模板，再创建目标。':'请先在桌面端导入项目并保存团队模板，再在这里选择并创建目标。'));
    field(body,'目标名称',d.title,v=>d.title=v,{required:true});field(body,'原始需求',d.requirement,v=>d.requirement=v,{required:true,area:true});
    select(body,'输入项目',state.projects.map(p=>[p.projectId,p.name]),d.projectId,v=>d.projectId=v).required=true;
    const options=state.teams.filter(t=>!t.archived).map(t=>[t.teamId+'@'+t.revision,t.name]);const current=d.teamId+'@'+d.teamRevision;if(d.teamId&&!options.some(o=>o[0]===current))options.unshift([current,'保留的团队配置']);
    select(body,'使用团队',options,current,v=>{const [teamId,revision]=v.split('@');d.teamId=teamId;d.teamRevision=Number(revision);}).required=true;
    const details=node('details','dt-record');details.append(node('summary','','执行限额'));const fields=node('div','dt-fields');details.append(fields);body.append(details);
    for(const [label,key,min,max]of [['最多执行轮次','maxAttempts',1,1000],['最多返工次数','maxReworks',0,10],['总时限（分钟）','maxDurationMs',1,1440]]){const input=field(fields,label,key==='maxDurationMs'?d[key]/60000:d[key],v=>d[key]=Number(v)*(key==='maxDurationMs'?60000:1),{required:true});input.type='number';input.min=min;input.max=max;input.step='1';}
    body.append(node('p','dt-meta',desktop?'本机执行：复用现有 ChatGPT 登录，成员使用独立会话，普通聊天可继续使用。当前执行配置支持自包含 Node 项目。':'任务在已连接的电脑上执行。手机可创建、启动目标并查看进度；暂停、停止、补充信息和最终验收请回桌面完成。'));
    const active=goalExecution?.goal?.goalId===d.goalId?goalExecution:null;
    if(active){body.append(node('p','dt-run-status',executionPhases[active.phase]||active.phase),node('p','dt-meta',executionMessage(active.message)));appendElapsed(body,active);if(active.runId)body.append(button('打开运行看板',openGoalRun,true));}
    if(desktop&&active&&!active.runId&&['queued','running'].includes(active.status))body.append(button('停止准备任务',stopGoal));
    if(active?.status==='blocked'&&!active.runId)body.append(node('p','dt-meta','如需补充信息，请修改原始需求并保存，再开始执行。'));
    if(!active||['blocked','completed','cancelled'].includes(active.status)){const start=button('检查并开始执行',startGoal,true);start.disabled=state.busy||state.status.executionActive||!state.projects.length||!state.teams.some(t=>!t.archived);body.append(start);}
  }
  function renderRun(){
    const d=state.draft;body.append(node('h2','',d.plan.originalRequirement.split('\n')[0].slice(0,80)),node('p','dt-run-status', (runLabels[d.status]||d.status)+' · '+(deliveryLabels[d.deliveryStatus]||d.deliveryStatus)));
    const metrics=node('div','dt-metrics');for(const text of ['任务 '+d.tasks.filter(t=>t.status==='passed').length+'/'+d.tasks.length,'执行轮次 '+d.attemptsUsed+'/'+d.plan.maxAttempts,'返工 '+d.reworksUsed+'/'+d.plan.maxReworks])metrics.append(node('span','',text));if(!['completed','cancelled'].includes(d.status))appendElapsed(metrics,runExecution,'span');body.append(metrics);
    const actions=node('div','dt-actions');
    if(!desktop)body.append(node('p','dt-warning','手机可查看执行进度和证据。运行控制、补充信息和最终成果签收请在桌面端完成。'));
    if(desktop&&runExecution?.status==='running'&&d.status==='completed'&&d.deliveryStatus!=='accepted')actions.append(button('停止后续执行',stopFinalization));
    if(runExecution?.status==='blocked'){body.append(node('p','dt-warning',executionMessage(runExecution.message)));if(desktop&&!state.status.executionActive)actions.append(button('重新检查执行环境',retryExecution));}
    const nativeRun=desktop&&runExecution?.runId===d.runId&&state.status.executionAvailable!==false;
    if(desktop&&d.status==='prepared'){const start=button('开始运行',()=>controlRun('start'),true);start.disabled=state.busy||!nativeRun;start.title=nativeRun?'开始前会重新核对本机执行环境':state.status.executionDisabledReason;actions.append(start);}
    if(desktop&&d.status==='running')actions.append(button('暂停',()=>controlRun('pause')));
    if(desktop&&d.pauseRequested&&d.blockedReason!=='finalization_stop_requested'&&!['cancelled','stopping'].includes(d.status)){const resume=button('恢复运行',()=>controlRun('resume'));resume.disabled=state.busy||!nativeRun;actions.append(resume);}
    if(desktop&&!['completed','cancelled'].includes(d.status)){const stop=button(d.status==='stopping'?'等待停止确认':'停止运行',()=>controlRun('stop'));stop.disabled=state.busy||d.status==='stopping';actions.append(stop);}body.append(actions);
    if(d.blockedReason)body.append(node('p','dt-warning',({run_timeout:'运行已超时，正在核对停止与写入状态。',needs_input:'需要补充信息，等待负责人核对。',execution_failed:'执行失败，等待修复。',verification_failed:'检查未通过，等待修复。'})[d.blockedReason]||'当前运行需要核对处理。'));
    const tasks=node('ol','dt-task-list');for(const [index,t]of d.tasks.entries()){const member=d.members.find(m=>m.member.memberId===(t.attempts.at(-1)?.memberId||d.assignmentOverrides?.[t.definition.id]||t.definition.memberId));const item=node('li','');item.append(node('strong','',member?.member.name||'任务 '+(index+1)),node('span','dt-meta',' · '+({pending:'等待依赖',dispatching:'派发中',running:'工作中',reconciling:'核对中',validating:'验证中',passed:'任务校验通过',needsInput:'等待信息',failed:'失败',cancelled:'已停止'})[t.status]));tasks.append(item);}body.append(tasks);
    for(const task of d.tasks.filter(t=>t.status==='needsInput')){const attempt=task.attempts.at(-1),card=node('section','dt-member');card.append(node('h3','','需要补充信息'),node('p','',attempt?.summary||'客户端未提供有效问题，请先核对执行记录。'));if(attempt?.summary){field(card,'补充信息 '+task.definition.id,d.uiTaskAnswers[task.definition.id]||'',v=>d.uiTaskAnswers[task.definition.id]=v,{area:true,required:true});const submit=button('提交补充信息',()=>answerTask(task),true);submit.disabled=state.busy||!attempt.nativeTerminal||!attempt.writeSettled;card.append(submit);}body.append(card);}
    const members=node('details','dt-record');members.append(node('summary','','运行成员'),node('p','dt-meta','暂停接单不会终止当前任务，也不会删除历史结果。职责与权限仍使用本次运行的冻结配置。'));
    for(const entry of d.members){const retired=d.retiredMembers?.includes(entry.member.memberId),accepting=d.memberAdmission?.[entry.member.memberId]??entry.member.acceptingTasks,row=node('div','dt-actions');row.append(node('span','',entry.member.name+' · '+(retired?'已退场':accepting?'接受后续任务':'暂停接单')));if(desktop&&!retired&&!['completed','cancelled','stopping'].includes(d.status))row.append(button(accepting?'暂停该成员接单':'恢复该成员接单',()=>setAdmission(entry.member.memberId,!accepting)));if(desktop&&!retired&&['prepared','paused','blocked'].includes(d.status)&&!d.tasks.some(t=>['dispatching','running','reconciling','validating'].includes(t.status)))row.append(button('同职责新成员接手',()=>replaceMember(entry)));members.append(row);}body.append(members);
    const packageVerified=state.deliveryInfo?.runId===d.runId&&state.deliveryInfo?.packageHash===d.pendingDelivery?.packageHash;
    if(d.pendingDelivery){body.append(node('h3','','成果包'));if(packageVerified){body.append(node('p','dt-meta',state.deliveryInfo.instructions));const open=button('打开成果目录',()=>busy(()=>invoke('open_delivery',{runId:d.runId,packageHash:d.pendingDelivery.packageHash})));if(desktop)body.append(open);else body.append(node('p','dt-meta','成果已在桌面端生成，请回到电脑查看文件并完成业务验收。'));}else{body.append(node('p','dt-warning',state.deliveryError||'请先校验当前成果包，再进行人工验收。'),button('校验成果包',()=>busy(()=>verifyDelivery(d))));}}
    if(desktop&&d.pendingDelivery&&d.plan.qualityPolicy.manualAcceptanceIds.length&&d.deliveryStatus!=='accepted'&&!['integrating','automated'].includes(d.deliveryStatus)){body.append(node('h3','','人工验收'),node('p','dt-meta','请核对当前成果。记录结果后，仍需系统进行最终复核。'));field(body,'验收说明',d.uiAcceptanceNote,v=>d.uiAcceptanceNote=v,{area:true});
      for(const requirementId of d.plan.qualityPolicy.manualAcceptanceIds){const card=node('section','dt-member');card.append(node('p','',d.plan.requirements.find(r=>r.id===requirementId)?.text||requirementId));const latest=state.decisions.filter(v=>v.record.requirementId===requirementId&&v.record.packageHash===d.pendingDelivery.packageHash&&v.record.candidateHash===d.pendingDelivery.candidateHash).at(-1);if(latest)card.append(node('p','dt-meta',latest.record.accepted?'已确认此项':'此项未通过'));const controls=node('div','dt-actions');controls.append(button('通过此项',()=>recordAcceptance(requirementId,true)),button('此项未通过',()=>recordAcceptance(requirementId,false)));for(const control of controls.children)control.disabled=state.busy||!packageVerified;card.append(controls);body.append(card);}
    }
    if(d.evidence.length){body.append(node('h3','','检查证据'));const controls=node('div','dt-actions');d.evidence.forEach((e,index)=>controls.append(button('查看证据 '+(index+1),()=>busy(async()=>{state.evidenceView=await request({action:'getRunEvidence',runId:d.runId,evidenceId:e});}))));body.append(controls);if(state.evidenceView){const details=node('details','dt-record');details.open=true;details.append(node('summary','','已保存的原始记录'),node('pre','',JSON.stringify(state.evidenceView,null,2)));body.append(details);}}
    if(desktop&&d.deliveryStatus==='accepted'&&packageVerified){const card=node('details','dt-record');card.append(node('summary','','报告此版本的缺陷'));for(const [label,key]of [['缺陷摘要','summary'],['复现步骤','reproduction'],['预期结果','expected'],['实际结果','actual']])field(card,label,d.uiDefect[key],v=>d.uiDefect[key]=v,{area:key!=='summary',required:true});card.append(button('记录缺陷',reportDefect));for(const defect of state.defects){const row=node('section','dt-member');row.append(node('p','dt-meta',defect.summary),button(defect.followupGoalId?'打开修复目标':'创建修复目标',()=>createDefectGoal(defect)));card.append(row);}body.append(card);}
    if(desktop&&(d.status==='cancelled'||(d.status==='completed'&&['accepted','rejected'].includes(d.deliveryStatus))))body.append(button(state.showArchived?'恢复此运行':'归档此运行',()=>archiveRun(state.showArchived)));
    const events=node('details','dt-record');events.append(node('summary','','进度记录'));for(const event of state.events)events.append(node('p','dt-meta',({prepared:'运行已准备',control:'用户控制已记录',claimed:'任务已领取',sending:'发送已登记',receipt:'原生回执已登记',terminal:'回合终态已登记',task_passed:'任务校验通过',deadline_expired:'运行已超时',cancel_requested:'已请求取消',cancel_result:'取消回执已登记',user_acceptance:'人工验收已记录',delivery_proposed:'成果待验收',delivery_accepted:'交付已通过'})[event.kind]||'运行记录已保存'));
    if(state.eventCursor!=null)events.append(button('加载后续记录',()=>busy(async()=>{const page=await request({action:'runEvents',runId:d.runId,afterSeq:state.eventCursor});state.events.push(...page.events);state.eventCursor=page.nextAfterSeq;})));body.append(events);
    if(state.notice)body.append(node('p','dt-meta',state.notice));
  }
  function renderRole(){
    const d=state.draft;body.append(node('h2','',d.revision?'编辑角色':'新增角色'),node('p','dt-meta','发布新版本供团队引用。工作指引不能扩大系统权限或改变验收要求。'));
    const fields=node('div','dt-fields');body.append(fields);
    field(fields,'角色名称',d.name,v=>d.name=v,{required:true});field(fields,'职责摘要',d.description,v=>d.description=v);
    field(fields,'工作指引',d.instructions,v=>d.instructions=v,{area:true,wide:true,required:true});
    field(fields,'可承担任务（逗号分隔）',d.taskKinds.join(', '),v=>d.taskKinds=v.split(/[,，]/).map(x=>x.trim()).filter(Boolean),{required:true});
    select(fields,'保存状态',[['active','可供团队使用'],['draft','草稿']],d.lifecycle==='archived'?'active':d.lifecycle,v=>d.lifecycle=v);
    if(d.lifecycle==='archived')body.append(node('p','dt-warning','此角色已归档。发布将恢复为新的可用版本。'));
    field(fields,'需要的输入',d.inputs,v=>d.inputs=v,{area:true});field(fields,'应交付的产物',d.deliverables,v=>d.deliverables=v,{area:true});
    field(fields,'候选项目内负责路径（每行一项，. 表示整个候选）',d.ownedPaths.join('\n'),v=>d.ownedPaths=v.split('\n').map(x=>x.trim()).filter(Boolean),{area:true,wide:true,required:true});
    capabilities(body,d.capabilities,Object.keys(caps),v=>d.capabilities=v);
    const actions=node('div','dt-actions');actions.append(button('复制为新角色',()=>newRole(d)));if(d.revision&&state.roles.find(r=>r.roleId===d.roleId)?.lifecycle!=='archived')actions.append(button('归档角色',archive));body.append(actions);
  }
  function renderTeam(){
    const d=state.draft;body.append(node('h2','',d.revision?'团队设置':'创建团队'),node('p','dt-meta','配置职责和分工。每名成员有独立身份；这里保存模板，不启动模型任务。'));
    field(body,'团队名称',d.name,v=>d.name=v,{required:true});field(body,'任务目标与说明',d.brief,v=>d.brief=v,{area:true});
    if(d.archived)body.append(node('p','dt-warning','此模板已归档。保存将恢复为新的可用版本。'));
    const effective=d.members.filter(m=>m.acceptingTasks).flatMap(m=>m.capabilities),missing=['editCandidate','verify','review'].filter(c=>!effective.includes(c));
    if(missing.length)body.append(node('p','dt-warning','当前缺少 '+missing.map(c=>caps[c]).join('、')+' 职责。执行前需补齐，验收要求不会随成员移除而降低。'));
    const available=state.roles.filter(r=>r.lifecycle==='active');
    const row=node('div','dt-actions'),picker=node('select','dt-button');picker.dataset.dtFocus='add-role';picker.setAttribute('aria-label','选择添加的角色');picker.disabled=state.busy;
    for(const r of available){const o=node('option','',r.name);o.value=r.roleId;picker.append(o);}if(available.some(r=>r.roleId===state.memberRoleChoice))picker.value=state.memberRoleChoice;picker.addEventListener('change',()=>{state.memberRoleChoice=picker.value;});row.append(picker,button('添加成员',()=>{const r=available.find(x=>x.roleId===picker.value);if(r)addMember(r);}),button('新增自定义角色',()=>newRole()));body.append(row);
    if(!d.members.length)body.append(node('p','dt-meta','尚未添加成员。可多次添加同一个角色，再分别设置负责范围。'));
    for(const [index,m]of d.members.entries()){
      const pinned=historyRoles.get(m.roleRef.roleId+'@'+m.roleRef.revision),latest=state.roles.find(r=>r.roleId===m.roleRef.roleId);
      const card=node('details','dt-member');card.dataset.memberId=m.memberId;card.open=expandedMembers.has(m.memberId)||d.members.length===1;card.addEventListener('toggle',()=>{if(card.isConnected){if(card.open)expandedMembers.add(m.memberId);else expandedMembers.delete(m.memberId);}});const head=node('summary','dt-member-head'),identity=node('span','dt-member-identity');identity.append(node('strong','',m.name||'团队成员'),node('span','dt-meta',(pinned?.name||latest?.name||'历史角色')+' · '+m.capabilities.map(c=>caps[c]).join(' / ')));head.append(identity,button('移除',event=>{event.preventDefault();d.members.splice(index,1);expandedMembers.delete(m.memberId);render();}));card.append(head);
      const fields=node('div','dt-fields');card.append(fields);field(fields,'成员称呼',m.name,v=>m.name=v,{required:true});
      const current=m.roleRef.roleId+'@'+m.roleRef.revision;
      const options=available.map(r=>[r.roleId+'@'+r.revision,r.name+' · 第 '+r.revision+' 版']);
      if(!options.some(o=>o[0]===current))options.unshift([current,(pinned?.name||latest?.name||'历史角色')+' · 第 '+m.roleRef.revision+' 版（保留引用）']);
      select(fields,'引用角色版本',options,current,value=>changeMemberRole(m,value));
      field(fields,'模型偏好（待环境验证）',m.modelPreference,v=>m.modelPreference=v,{placeholder:'继承 ChatGPT 默认模型'});
      field(fields,'负责路径（候选内，每行一项）',m.ownedPaths.join('\n'),v=>m.ownedPaths=v.split('\n').map(x=>x.trim()).filter(Boolean),{area:true,required:true});
      card.append(node('p','dt-meta','客户端：ChatGPT 桌面 · 配置已分开保存，执行能力待验证'));
      if(latest?.lifecycle==='archived')card.append(node('p','dt-warning','该角色已归档，历史引用仍保留；新成员请选可用角色。'));
      capabilities(card,m.capabilities,pinned?.capabilities||m.capabilities,v=>m.capabilities=v);
      const label=node('label','dt-check'),check=node('input');check.type='checkbox';check.dataset.dtFocus='accepting';check.checked=m.acceptingTasks;check.disabled=state.busy;check.addEventListener('change',()=>{m.acceptingTasks=check.checked;});label.append(check,document.createTextNode('接受后续任务'));card.append(label);body.append(card);
    }
    const actions=node('div','dt-actions');actions.append(button('复制团队模板',()=>newTeam(d)));if(d.revision&&!state.teams.find(t=>t.teamId===d.teamId)?.archived)actions.append(button('归档模板',archive));body.append(actions);
  }
  function render(){
    root?.querySelectorAll('.linger-action-busy').forEach(n=>window.lingerInteractions?.busy(n,false));
    const focus=state.busy?null:focusToken();renderContent();
    const draft=state.draft;
    const identityKey=({roles:'roleId',teams:'teamId',projects:'projectId',goals:'goalId',runs:'runId'})[state.tab];
    window.lingerInteractions?.view?.(body,state.tab+':'+(draft?.[identityKey]||'list'),{initial:false});
    if(state.busy&&busyFocus){const target=[...root.querySelectorAll('button[data-dt-focus]')].find(n=>n.dataset.dtFocus===busyFocus.key&&n.closest('[data-member-id]')?.dataset.memberId===busyFocus.member)||body.querySelector('.dt-footer button');window.lingerInteractions?.busy(target,true);}
    if(state.busy&&state.open)panel.focus({preventScroll:true});else restoreFocus(focus);if(state.tab==='goals')scheduleGoalRefresh();else scheduleRunRefresh();
    if(!state.busy&&pendingConfirmation){
      const message=pendingConfirmation;pendingConfirmation='';
      const target=busyFocus&&[...root.querySelectorAll('button[data-dt-focus]')].find(n=>n.dataset.dtFocus===busyFocus.key&&n.closest('[data-member-id]')?.dataset.memberId===busyFocus.member);
      if(state.open)window.lingerInteractions?.notify(message,'success',{surface:panel,target,confirmed:true});
    }
  }
  function renderContent(){
    if(!root)return;panel.setAttribute('aria-busy',String(state.busy));root.querySelectorAll('.dt-header button').forEach(b=>b.disabled=state.busy&&(desktop||!b.dataset.dtClose));alert.hidden=(!state.error&&!phoneUnconfirmedNotice)||(state.loadFailed&&!state.draft);alert.textContent=state.error||phoneUnconfirmedNotice;
    const enabled=state.status?.configurationEnabled;gate.dataset.tone=state.loadFailed?'error':state.status?.executionActive?'active':'ready';gate.replaceChildren();gate.append(node('span','dt-status-dot'),node('strong','',!enabled?'团队任务默认关闭':state.loadFailed?'配置服务未连接':state.status.executionActive?'团队正在执行':state.status.executionEnabled?'执行环境已就绪':'配置已启用'),node('span','dt-gate-description',!enabled?'启用后准备项目、团队和目标。':state.loadFailed?'读取失败，请重试或重新启动 Linger。':state.status.executionActive?'打开运行看板查看进度。':state.status.executionAvailable===false?'当前执行环境不可用：'+executionMessage(state.status.executionDisabledReason||'请在桌面端检查客户端。'):'开始执行时检查本机登录与执行权限。'));
    body.replaceChildren();nav.replaceChildren();nav.hidden=!state.status?.configurationEnabled;root.querySelector('.dt-columns').classList.toggle('dt-single',nav.hidden);
    if(!state.status&&state.busy){renderLoading();return;}
    if(!enabled){const box=node('div','dt-empty dt-welcome');box.append(icon('teams'),node('p','dt-eyebrow','本机协作工作台'),node('h2','','从项目到交付，让团队分工完成'),node('p','',desktop?'准备一个项目副本，配置开发、独立测试和审查成员，再把明确的目标交给团队。':'使用桌面端已准备的项目和团队模板，在手机创建目标、启动任务并查看进度。首次使用请先在桌面端准备项目和模板。'));const intro=node('div','dt-intro-steps');for(const [index,text]of ['准备项目与团队','写下需求并开始执行','跟踪进度、检查与验收'].entries())intro.append(node('span','',String(index+1).padStart(2,'0')+'  '+text));box.append(intro,button('启用团队配置',()=>busy(async()=>{state.status=await invoke('set_enabled',{enabled:true});await refresh();}),true),node('p','dt-meta','当前支持 Windows · 自包含 Node 项目。启用和保存配置不会启动模型任务。'));body.append(box);return;}
    renderNav();
    if(state.busy&&!state.draft&&(!loadedTabs.has(state.tab)||state.loadFailed)){renderLoading();return;}
    if(state.loadFailed&&!state.draft){const box=node('div','dt-empty dt-recovery');box.setAttribute('role','alert');box.append(node('span','dt-recovery-symbol','!'),node('p','dt-eyebrow','连接需要处理'),node('h2','','暂时无法读取团队配置'),node('p','',state.error||'本机配置服务没有返回有效数据，请重试连接。'),node('p','dt-meta','当前列表尚未读取成功。重新启动 Linger 后，可继续使用已保存的项目、角色和团队。'),button('重试连接',reload,true));if(state.errorDetail){const details=node('details','dt-record');details.append(node('summary','','查看技术详情'),node('pre','',state.errorDetail));box.append(details);}body.append(box);return;}
    if(state.tab==='overview'){renderOverview();return;}
    if(!state.draft){const box=node('div','dt-empty');const title={roles:'为团队定义清晰的职责',teams:'组建你的协作团队',projects:'先准备一个项目副本',goals:'把需求变成可执行的目标',runs:'在这里跟踪每一次交付'}[state.tab];box.append(icon(state.tab),node('p','dt-eyebrow',({roles:'角色库',teams:'团队模板',projects:'步骤 01 / 项目输入',goals:'步骤 03 / 项目目标',runs:'步骤 04 / 运行看板'})[state.tab]),node('h2','',title),node('p','',state.notice||({roles:'角色定义工作指引、能力与负责范围。可直接使用内置角色，也可以编辑为新版本供团队引用。',teams:'一个可执行团队至少包含开发、独立测试与独立审查。使用推荐配置快速开始，或创建自定义团队。',projects:'选择本机项目文件夹，导入一个独立副本作为开发输入。团队在副本中工作，源项目会保留。',goals:desktop?'选择已导入的项目和团队，写清需求、验收标准及执行预算。保存后，点击“检查并开始执行”。':'选择桌面已准备的项目和团队，写清需求与执行预算。保存后，点击“检查并开始执行”。',runs:desktop?'执行后，这里会显示阶段、成员任务、检查证据和待验收成果。先保存项目目标，再从目标页开始执行。':'执行后可查看阶段、任务进度和检查证据。运行控制和最终验收请回桌面完成。'})[state.tab]));const actions=node('div','dt-actions');if(state.tab==='teams')actions.append(button('使用推荐团队',recommendedTeam,true));if(state.tab!=='runs')actions.append(button({roles:'新增角色',teams:'创建团队',projects:'导入项目',goals:'新建目标'}[state.tab],()=>({roles:newRole,teams:newTeam,projects:newProject,goals:newGoal})[state.tab](),state.tab!=='teams'));else actions.append(button('查看项目目标',()=>switchTab('goals'),true));box.append(actions);if(state.tab==='teams'){const flow=node('div','dt-role-flow');for(const text of ['开发实现','独立测试','独立审查'])flow.append(node('span','',text));box.append(flow);}body.append(box);}else{
      ({roles:renderRole,teams:renderTeam,projects:renderProject,goals:renderGoal,runs:renderRun})[state.tab]();
      if(state.tab!=='runs'){const footer=node('div','dt-footer');footer.append(node('span','dt-meta',state.notice||'保存不会启动模型任务'));if(!(state.tab==='projects'&&state.draft.manifest))footer.append(button(state.busy?'保存中…':({roles:'发布角色版本',teams:'保存团队模板',projects:'导入并校验',goals:'保存目标'})[state.tab],save,true));body.append(footer);}
    }
  }
  function renderLoading(){const box=node('div','dt-loading');box.setAttribute('role','status');box.append(node('span','dt-spinner'),node('h2','','正在读取工作台'),node('p','dt-meta','正在连接本机配置服务…'));body.append(box);}
  async function open(fromHistory=false){
    if(state.open)return;if(phoneHistoryClosing){phoneHistoryReopen=true;return;}const epoch=++openingEpoch;phoneExitQueued=false;previousFocus=document.activeElement;if(!desktop&&(!previousFocus?.getClientRects().length||previousFocus.closest('#create-mode-sheet')))previousFocus=document.getElementById('compose-btn');if(!root)mount();state.open=true;root.hidden=false;if(!desktop){if(fromHistory!==true)history.pushState({...history.state,lingerTeamTasks:true},'',location.href);phoneHistoryActive=true;syncPhoneViewport();}const app=document.getElementById('app');appWasInert=!!app?.inert;if(app)app.inert=true;
    window.lingerInteractions?.reveal?.(panel);
    await busy(async()=>{state.status=await invoke('status');if(state.status.configurationEnabled)await refresh();});if(state.open&&epoch===openingEpoch)root?.querySelector('[data-dt-close]')?.focus();
  }
  function close(options={}){
    if(!state.open||(desktop&&state.busy)||(!options?.approved&&!canLeave()))return false;
    if(!desktop&&state.busy&&phoneHasMutation()){phoneExitQueued=true;state.notice='正在核对请求结果，完成或超时后退出。关闭界面不会停止后台团队任务。';render();return true;}
    clearTimeout(pollTimer);pollEpoch++;openingEpoch++;phoneExitQueued=false;state.open=false;state.busy=false;
    for(const request of phoneRequests.values())request.cancel(cancelled());phoneRequests.clear();
    state.draft=null;state.baseline='';state.error='';if(phoneHistoryActive){phoneHistoryActive=false;phoneHistoryClosing=true;history.back();}root.remove();root=panel=body=nav=alert=gate=null;const app=document.getElementById('app');if(app)app.inert=appWasInert;previousFocus?.focus();if(!phoneHistoryClosing){const next=phoneAfterClose;phoneAfterClose=null;next?.();}return true;
  }
  function closeForNavigation(action){if(typeof action!=='function')return false;if(phoneHistoryClosing){phoneAfterClose=action;return true;}if(!state.open){action();return true;}if(!canLeave())return false;phoneAfterClose=action;return close({approved:true});}
  function mount(){
    root=node('section','dt-overlay');root.id='linger-dev-teams';root.dataset.dtClient=desktop?'desktop':'phone';root.hidden=true;root.setAttribute('role','dialog');root.setAttribute('aria-modal','true');root.setAttribute('aria-label','团队任务');panel=node('form','dt-panel');panel.tabIndex=-1;panel.addEventListener('submit',e=>e.preventDefault());
    const header=node('header','dt-header'),heading=node('div','dt-header-heading');heading.append(icon('teams'),node('h1','','团队任务'),node('span','dt-header-subtitle','项目 · 分工 · 交付'));header.append(heading,button('刷新',reload),button('关闭',close));header.lastChild.dataset.dtClose='';panel.append(header);
    alert=node('div','dt-error');alert.setAttribute('role','alert');alert.hidden=true;gate=node('div','dt-gate');gate.setAttribute('role','status');const columns=node('div','dt-columns');nav=node('nav','dt-nav');nav.setAttribute('aria-label',desktop?'团队工作台导航':'目标和运行记录');body=node('main','dt-body');columns.append(nav,body);panel.append(alert,gate,columns);root.append(panel);document.body.append(root);
    root.addEventListener('keydown',e=>{if(e.key==='Escape'){e.preventDefault();e.stopPropagation();close();}if(e.key==='Tab'){const all=[...root.querySelectorAll('button:not(:disabled),input:not(:disabled),textarea:not(:disabled),select:not(:disabled)')].filter(n=>n.getClientRects().length);const first=all[0],last=all.at(-1);if(!all.length){e.preventDefault();return;}if(e.shiftKey&&document.activeElement===first){e.preventDefault();last?.focus();}else if(!e.shiftKey&&(document.activeElement===last||!root.contains(document.activeElement))){e.preventDefault();first?.focus();}}});
  }
  window.addEventListener('beforeunload',event=>{if(state.open&&dirty()){event.preventDefault();event.returnValue='';}});
  document.addEventListener('visibilitychange',scheduleRunRefresh);
  function syncPhoneViewport(){if(desktop||!root)return;const viewport=window.visualViewport;root.style.height=Math.round(viewport?.height||window.innerHeight)+'px';root.style.top=Math.round(viewport?.offsetTop||0)+'px';}
  if(!desktop){
    window.visualViewport?.addEventListener('resize',syncPhoneViewport);window.visualViewport?.addEventListener('scroll',syncPhoneViewport);window.addEventListener('resize',syncPhoneViewport);
    window.addEventListener('popstate',event=>{if(phoneHistoryClosing){phoneHistoryClosing=false;event.stopImmediatePropagation();const next=phoneAfterClose;phoneAfterClose=null;if(next)next();else if(phoneHistoryReopen){phoneHistoryReopen=false;open();}return;}if(!state.open&&event.state?.lingerTeamTasks){event.stopImmediatePropagation();open(true);return;}if(!phoneHistoryActive||!state.open)return;event.stopImmediatePropagation();phoneHistoryActive=false;if(!canLeave()){history.pushState({...history.state,lingerTeamTasks:true},'',location.href);phoneHistoryActive=true;return;}if(state.busy&&phoneHasMutation()){history.pushState({...history.state,lingerTeamTasks:true},'',location.href);phoneHistoryActive=true;phoneExitQueued=true;state.notice='正在核对请求结果，完成或超时后返回。关闭界面不会停止后台团队任务。';render();return;}close({approved:true});},true);
  }
  window.lingerDevTeams={open,close,closeForNavigation,
    prepareAccountSwitch:()=>!state.busy&&!pollInFlight&&canLeave(),
    resetAccount(){if(desktop)return;openingEpoch++;pollEpoch++;clearTimeout(pollTimer);for(const pending of phoneRequests.values())pending.cancel(cancelled());phoneRequests.clear();loadedTabs.clear();historyRoles.clear();expandedMembers.clear();state.open=false;state.busy=false;for(const key of ['roles','teams','projects','goals','runs','events','defects','decisions'])state[key]=[];Object.assign(state,{status:null,draft:null,baseline:'',error:'',notice:'',evidenceView:null,deliveryInfo:null});goalExecution=null;runExecution=null;phoneHistoryActive=false;phoneHistoryClosing=false;phoneHistoryReopen=false;phoneAfterClose=null;phoneUnconfirmedNotice='';root?.remove();root=panel=body=nav=alert=gate=null;},
get handlesHistory(){return phoneHistoryActive||phoneHistoryClosing;}};
})();
