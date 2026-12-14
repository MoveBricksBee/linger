/* Shared template editor and workflow controls for desktop and phone. */
(function () {
  'use strict';
  if (window.lingerWorkflows) return;
  const desktop = !!window.__TAURI_INTERNALS__;
  const names = {running:'运行中',paused:'已暂停',needs_input:'等你处理',needs_reconcile:'待核对',stopping:'停止中',stopped:'已停止',failed:'失败',succeeded:'已完成',queued:'待执行',dispatching:'投递中',cancel_requested:'停止中',cancelled:'已撤销',pending:'未开始',rerun:'待重跑'};
  const roles = [['plan','计划'],['execute','执行代码'],['review','Review'],['text','文本处理']];
  const defaultRepairRounds=2;
  const repairRoundsLabel='评审与修复最多几轮';
  const invalidRepairRounds='评审与修复轮数应为 0–10 的整数。';
  const state = {templates:[],runs:[],sessions:[],catalog:null,definition:null,run:null,mode:'edit',requirement:'',taskTitle:'',answer:'',busy:false,loading:false,error:'',ticket:0,open:false,phoneScreen:'list',phoneTab:'templates'};
  let openGeneration=0;
  let openingRun=null;
  let draftBaseline='';
  let selectedEditorStep=null;
  let validationTarget=null;
  let refreshPending=false;
  let refreshFeedback='idle',refreshSuccessTimer,refreshControl,refreshAnnouncement;
  const refreshStates={
    idle:{label:'刷新',name:'刷新工作流'},
    loading:{label:'刷新中',name:'正在刷新工作流',announcement:'正在刷新工作流'},
    success:{label:'已刷新',name:'已刷新，再次刷新工作流',announcement:'工作流已刷新'},
    error:{label:'重试',name:'重试刷新工作流'},
  };
  let eventRefreshQueued=false;
  let runSyncLost=false,runAnnouncement;
  const answerDrafts=new Map();
  const pendingRunExports=new Set();
  const localStartScope={};
  const startRequestsByScope=new WeakMap();
  const startScope=()=>desktop?localStartScope:window.lingerMobileApi||localStartScope;
  const startBinding=scope=>desktop?'desktop':scope.workflowReceiptScope?.()||null;
  function startRequests(scope){
    if(!startRequestsByScope.has(scope))startRequestsByScope.set(scope,new Map());
    return startRequestsByScope.get(scope);
  }
  async function startStorageKey(binding,key){
    if(!binding||!crypto.subtle)return '';
    try{
      const bytes=new TextEncoder().encode(JSON.stringify(['linger-workflow-start-v1',binding,key]));
      const digest=await crypto.subtle.digest('SHA-256',bytes);
      return 'linger.workflow.start.'+Array.from(new Uint8Array(digest),v=>v.toString(16).padStart(2,'0')).join('');
    }catch{return '';}
  }
  function readStartReceipt(key){
    if(!key)return null;
    try{
      const id=sessionStorage.getItem(key);
      return /^workflow-[a-f0-9-]{32,36}$/.test(id||'')?id:null;
    }catch{return null;}
  }
  function saveStartReceipt(key,id){
    if(key)try{sessionStorage.setItem(key,id);}catch{}
  }
  function clearStartReceipt(key,id){
    if(key&&readStartReceipt(key)===id)try{sessionStorage.removeItem(key);}catch{}
  }
  let repairChoice=null;
  const storedProjectGroups=new WeakMap();
  const modelCatalogs=new Map();
  let phoneHistoryActive=false,phoneHistoryClosing=false,phoneHistoryReopen=false,phoneAfterClose=null;
  let openedFromConversation=false;
  let root,body,notice,nav,refreshTimer,eventId,launcher,previousFocus;
  const newId = () => 'workflow-'+(crypto.randomUUID?.()||Array.from(crypto.getRandomValues(new Uint8Array(16)),v=>v.toString(16).padStart(2,'0')).join(''));
  const clone = v => JSON.parse(JSON.stringify(v));
  const node = (tag,cls,text) => {const n=document.createElement(tag);if(cls)n.className=cls;if(text!==undefined)n.textContent=text;return n;};
  let actionOpener=null, popupSequence=0;
  function button(text,fn,cls='wf-btn'){
    const control=node('button',cls,text);
    control.type='button';
    control.addEventListener('click',()=>Promise.resolve().then(()=>{
      if(control.disabled||control.getAttribute('aria-disabled')==='true')return;
      actionOpener=control;
      try{return fn();}finally{actionOpener=null;}
    }).catch(showError));
    return control;
  }
  function buttonProgress(control){
    if(!control?.matches('button'))return ()=>{};
    window.lingerInteractions?.busy(control,true);
    let finished=false;
    return ()=>{
      if(finished)return;
      finished=true;
      window.lingerInteractions?.busy(control,false);
    };
  }
  function pendingButton(text,fn,cls){
    const control=button(text,async()=>{
      const finish=buttonProgress(control);
      control.setAttribute('aria-disabled','true');
      try{return await fn(control);}
      finally{finish();control.removeAttribute('aria-disabled');}
    },cls);
    return control;
  }
  function loadingStatus(text,cls='wf-sub'){
    const status=node('p',cls,text);
    const icon=node('span','wf-loading-indicator linger-action-busy');
    icon.setAttribute('aria-hidden','true');
    status.prepend(icon);
    status.setAttribute('role','status');
    return status;
  }
  function popupProgress(dialog,area,text){
    const control=actionOpener;
    const retry=area.contains(control);
    if(retry)control.setAttribute('aria-disabled','true');
    else area.replaceChildren(loadingStatus(text));
    const finish=buttonProgress(control);
    return dialog._wfStopLoading=()=>{
      finish();
      if(retry)control.removeAttribute('aria-disabled');
      delete dialog._wfStopLoading;
    };
  }
  const field = (label,value,onchange,multi) => {const box=node('label','wf-field');box.append(node('span','wf-label',label));const input=node(multi?'textarea':'input');input.value=value||'';input.addEventListener('input',()=>{input.removeAttribute('aria-invalid');onchange(input.value);});box.append(input);return box;};
  const taskLabels = new Set([
    '本次任务', '任务', '任务名称', '任务目标', '需求', '需求描述', '目标', '背景', '说明',
    'task', 'goal', 'requirement', 'requirements', 'objective', 'request',
  ]);
  const compactTitle = text => text.trim().replace(/\s+/g, ' ');
  const validTitle = text => [...text].length <= 60 && !/\p{Cc}/u.test(text);
  const titleError = '请输入 60 个字以内的任务名。';
  function suggestTaskTitle(requirement) {
    // Mirror the fallback for runs created by an older client.
    const isLabel = value => taskLabels.has(value.replace(/^[\s`*_]+|[\s`*_]+$/g, '').toLowerCase());
    for (const source of requirement.split(/\r?\n/)) {
      const line = source.replace(/^[\s#>*+\-]+/, '').replace(/^\[[ xX]\]/, '').trim();
      if (line.startsWith('```')) continue;
      const colon = line.search(/[:：]/);
      const text = colon >= 0 && isLabel(line.slice(0, colon)) ? line.slice(colon + 1).trim() : line;
      if (text === line && isLabel(line)) continue;
      const sentence = text.replace(/^(请帮我|帮我|请)/, '').split(/[。！？；!?;]|\. /, 1)[0];
      const title = compactTitle(sentence.replace(/^[\s`*_]+|[\s`*_]+$/g, ''));
      if (!title || /\p{Cc}/u.test(title)) continue;
      const characters = [...title];
      return characters.length > 40 ? characters.slice(0, 40).join('').trimEnd() + '…' : title;
    }
    return '';
  }
  function runTaskTitle(run) {
    return run.taskTitle || suggestTaskTitle(run.requirement || '') || run.definition.name;
  }
  const transportLabel=value=>value==='silent'?'静默后台':'桌面兼容';
  function sessionTransport(session){const value=session&&(session.chatgptTransport||session.transport||session.extra?.chatgptTransport);return ['desktop','silent'].includes(value)?value:null;}
  const supportsSilentTransport=()=>Array.isArray(state.catalog?.chatgptTransports)&&state.catalog.chatgptTransports.includes('silent');
  function silentTransportSteps(definition){return (definition?.steps||[]).filter(step=>step.target?.engine==='chatgpt'&&(step.target.transport==='silent'||step.target.sessionId&&sessionTransport(state.sessions.find(s=>s.id===step.target.sessionId))==='silent'));}
  function requireTransportSupport(definition){if(!supportsSilentTransport()&&silentTransportSteps(definition).length)throw Error('电脑端尚未确认支持工作流静默后台，本次操作未提交。草稿已保留，请更新电脑端后重试。');}
  async function checkedDefinition(source,forRun=false){
    const definition=clone(source);
    const generation=openGeneration,scope=startScope(),binding=startBinding(scope);
    const existing=(definition.steps||[]).filter(step=>step.target?.engine==='chatgpt'&&step.target.sessionId);
    const {catalog,sessions}=await boundedWorkflowRequest(async signal=>{
      const options={signal};
      const catalog=await api('catalog',undefined,options);
      const sessions=existing.length&&!signal.aborted?await api('sessions',undefined,options):null;
      return {catalog,sessions};
    },15000,'读取电脑端工作流配置超时，本次操作未提交。草稿已保留，请重试。');
    if(generation!==openGeneration||scope!==startScope()||binding!==startBinding(scope)){
      throw Error('工作流视图或连接已变化，本次操作未提交。草稿已保留。');
    }
    state.catalog=catalog;
    if(sessions)state.sessions=sessions;
    requireTransportSupport(definition);
    for(const step of existing){
      const transport=sessionTransport(state.sessions.find(s=>s.id===step.target.sessionId));
      if(!transport)continue;
      if(step.target.transport&&step.target.transport!==transport){
        throw Error('所选 ChatGPT 会话的运行通道已变化，请重新选择会话。草稿已保留，本次操作未提交。');
      }
      // Only resolve a legacy unspecified channel in the outgoing copy.
      if(!step.target.transport)step.target.transport=transport;
    }
    requireTransportSupport(definition);
    if(!state.catalog.projectBranchExecution&&(definition.branch||forRun&&definition.steps.some(s=>s.role==='execute'))){
      throw Error('请先更新电脑端 Linger，再使用项目分支开发。');
    }
    for(const step of definition.steps){
      const cap=workflowClients().find(client=>client.engine===step.target.engine);
      if(!cap||step.role&&!cap.supportedRoles.includes(step.role))throw Error('当前电脑不支持「'+engineName(step.target.engine)+'」承担这个职责，请重新选择客户端。');
      if(step.role==='execute'&&cap.executionTransport&&step.target.transport!==cap.executionTransport)throw Error('ChatGPT 执行代码需要使用静默后台会话。');
    }
    if(definition.limits&&!state.catalog.optionalTimeouts){
      const limits=definition.limits;
      if(limits.stepTimeoutMs==null||limits.runTimeoutMs==null||limits.runTimeoutMs>86400000)
        throw Error('当前电脑端仍要求固定时限。请先更新 Linger，再保存或运行这个不限时或长时限模板。');
      delete limits.customTimeouts;
    }
    if(!supportsSilentTransport())definition.steps.forEach(step=>delete step.target.transport);
    return definition;
  }
  function requireSavedTransports(sent,saved){
    const lost=silentTransportSteps(sent).some(step=>{const target=saved?.steps?.find(s=>s.id===step.id)?.target;return target?.engine!=='chatgpt'||target.transport!=='silent'||(target.sessionId||null)!==(step.target.sessionId||null);});
    if(lost)throw Error('电脑端没有保留静默通道选择，当前草稿已保留。请更新电脑端后重新保存。');
  }
  function transportPicker(target,changed){
    const box=node('div','wf-field wf-transport');box.append(node('span','wf-label','运行通道'));
    const choices=node('div','wf-transport-choices');choices.setAttribute('role','group');choices.setAttribute('aria-label','ChatGPT 运行通道');
    const note=node('p','wf-sub');const paint=()=>{choices.querySelectorAll('button').forEach(b=>{const selected=b.dataset.transport===(target.transport||'desktop');b.classList.toggle('is-selected',selected);b.setAttribute('aria-pressed',String(selected));b.disabled=state.busy;});note.textContent=target.transport==='silent'?'在后台运行，不操作原客户端输入框。':'沿用原客户端的发送方式。';};
    [['desktop','桌面兼容'],['silent','静默后台']].forEach(([id,label])=>{
      const b=button(label,()=>{
        if(state.busy||(target.transport||'desktop')===id)return;
        setStepTransport(target,id);
        changed();
      });
      b.dataset.transport=id;b.dataset.wfFocus='transport:'+id;choices.append(b);
    });box.append(choices,note);paint();return box;
  }
  function showError(error,action){if(error?.wfRefreshTicket!=null&&error.wfRefreshTicket!==state.ticket)return;const raw=String(error&&error.message||error);const messages={workflow_revision_conflict:action==='retarget'?'步骤已被另一端更新。可先复制当前草稿，关闭后重新打开此步骤。':state.mode==='edit'?'模板已被另一端修改。可先复制保留当前草稿，再重新选择原模板合并修改。':'状态已被另一端更新，已刷新记录，请检查后重新操作。',delivery_still_in_progress:'任务仍在投递中，请等投递完成后再核对停止。',run_timeout:'本次运行已超过总时限，请停止并新建运行。',execution_requires_workspace:'执行代码前，请选择 Git 仓库根目录对应的项目分组。',invalid_workflow_limits:'自定义时限须为正数，两项都填写时总时限应不少于单步时限。'};state.error=messages[raw]||projectError(raw,action);if(notice){notice.textContent=state.error;notice.hidden=false;notice.setAttribute('role','alert');}}
  function clearError(){
    state.error='';
    if(notice)notice.hidden=true;
    if(refreshFeedback==='error'){
      refreshFeedback='idle';
      updateStatus();
    }
  }
  function projectError(raw,action){
    const reason=raw.replace(/^runtime_error:\s*/,'');
    const writerConflicts={
      autonomy_resource_busy:'运行所需资源仍被占用。',
      'workflow_writer_busy:team':'团队任务仍占用写入资源，请查看原任务的运行记录。会话里的独立开发任务可在「自动执行」的「管理已有独立开发任务」中查看。',
      'workflow_writer_busy:autonomy':'自动执行任务仍占用写入资源，可在「自动执行」的「按目标执行」中查看任务。'
    };
    if(Object.hasOwn(writerConflicts,reason)){
      const detail=writerConflicts[reason];
      return action==='start'?'工作流未启动。'+detail+'可先保存模板，待资源释放后再点「开始运行」。':detail;
    }
    if(reason==='workflow_start_request_conflict')return '这次启动编号已用于其他内容，请核对运行记录后再操作。';
    if(reason.startsWith('chatgpt_execution_requires_silent'))return 'ChatGPT 执行代码需要使用静默后台会话。';
    if(reason==='review_requires_separate_session')return 'Review 和执行代码需要使用不同的会话，请为其中一步另选会话。';
    if(reason==='review_development_workspace_changed')return '评审期间项目工作区发生了变化。请核对改动后重新执行和评审。';
    if(reason==='repair_source_changed')return '返工前发现开发分支已有新改动。';
    if(reason==='review_has_no_repair_target')return '评审已完成，需要选择一个代码执行步骤处理修改。';
    if(reason==='rework_limit_reached')return '这一步的修复轮数已用完。可查看评审意见后停止并接管。';
    if(reason.startsWith('invalid_review_rework_limit:'))return invalidRepairRounds;
    if(reason==='workflow_not_awaiting_repair_target')return '本次运行已经离开返工选择步骤。请刷新查看最新进度。';
    if(reason==='workflow_not_awaiting_repair_target')return '此评审的返工状态已变化，请刷新运行记录。';
    if(reason==='invalid_repair_target'||reason==='repair_target_output_missing')return '所选步骤已没有可用于返工的执行结果，请刷新后重新选择。';
    if(reason==='settled_review_receipt_mismatch'||reason==='review_snapshot_stale'||reason==='review_artifact_hash_mismatch')return '评审记录与代码快照无法核对。请刷新并查看本次运行的评审产物。';
    if(reason.startsWith('invalid_workflow_model_options:'))return '步骤的模型设置与所选客户端不匹配，请重新选择。';
    if(reason.startsWith('chatgpt_execution_project_unconfirmed'))return 'ChatGPT 原生线程的目录与所选项目不一致，请新建专用静默会话。';
    if(reason.startsWith('antigravity_execution_project_unconfirmed'))return 'Antigravity 会话的项目目录与开发目录未能核对，请确认原生项目和会话后重试。';
    if(reason.startsWith('antigravity_project_not_open_in_native_client'))return '请先在电脑的 Antigravity 中打开所选项目。';
    if(reason==='workflow_branch_detached')return '项目当前处于分离 HEAD 状态，请选择一个本地开发分支。';
    if(reason==='select_git_repository_root')return '请选择 Git 仓库根目录对应的项目分组。';
    if(reason.startsWith('workflow_branch_missing:'))return '项目中找不到本地分支 '+reason.slice('workflow_branch_missing:'.length)+'，请重新选择。';
    if(reason.startsWith('workflow_checkout_changed:'))return '项目已切换分支。切回本次开发分支 '+reason.slice('workflow_checkout_changed:'.length)+' 后再继续。';
    if(reason==='workflow_writers_not_confirmed')return '请先确认后台任务已停止，再提交复审。';
    if(reason==='workflow_manual_review_writer_busy')return '本次运行的会话仍在执行。请等修复结束后再提交复审。';
    if(reason==='workflow_manual_review_workspace_changed')return '无法核对本次运行的开发目录，请检查原项目目录。';
    if(reason==='selected_session_missing'&&action==='start')return '有步骤使用的会话已不可用。请回到对应步骤重新选择会话。';
    if(reason==='selected_session_engine_mismatch'||reason==='selected_session_transport_mismatch')return '所选会话的客户端或运行通道已变化。请回到对应步骤重新选择会话。';
    if(reason==='workflow_manual_review_session_changed'||reason==='selected_session_missing')return '本次运行的评审会话暂时无法核对，请在关联会话中检查。';
    if(reason==='workflow_session_in_trash')return '关联会话在回收站，恢复后即可继续。';
    if(reason==='workflow_review_evidence_required')return '请先补充本轮评审所需的证据。';
    if(reason==='workflow_not_awaiting_review_evidence'||reason==='workflow_not_awaiting_input')return '本轮等待已结束，请核对最新的评审状态。';
    if(reason==='workflow_review_followup_unavailable')return '当前阶段无法结束评审跟进，请查看最新进度。';
    if(reason==='workflow_manual_review_preparation_stopping')return '正在结束复审前的验证，请稍候。';
    if(reason==='workflow_manual_review_requires_takeover')return '请刷新运行详情，查看是否可以提交复审。';
    if(reason==='workflow_session_already_owned'||reason.startsWith('workflow_resource_busy:session:'))return '原会话被另一个工作流占用，请等它结束后重试。';
    if(reason==='verification_changed_snapshot_requires_reconciliation')return '验证期间工作区发生了改动。请核对代码后重试。';
    if(reason==='review_workspace_missing')return '找不到本次运行的评审目录，请检查原项目。';
    if(reason==='selected_session_busy')return '所选会话仍在执行，请等它结束后重试。';
    if(reason.startsWith('workflow_resource_busy:workspace:'))return '另一个工作流正在此项目中开发，请等它结束后再启动。';
    if(reason.startsWith('workflow_branch_switch_failed:'))return 'Git 无法切换开发分支。'+reason.slice('workflow_branch_switch_failed:'.length).replace(/^git_failed:/,'');
    return raw;
  }
  const runReasonLabels={
    client_disconnected_requires_reconciliation:'客户端已断开，请核对原会话。',
    restart_requires_delivery_reconciliation:'Linger 已重启，请到原会话核对上次投递。',
    empty_accepted_turn_id:'客户端未返回可核对的回合编号，请核对原会话。',
    client_permission_required:'客户端正在等待授权，请到原会话处理。',
    client_user_intervention:'原会话已有人介入，工作流已暂停。',
    client_busy_timeout:'客户端持续忙碌，请确认原会话空闲后重试。',
    client_turn_failed:'客户端未完成当前步骤，请查看原会话的错误信息。',
    correcting_result_format:'正在请客户端修正结果格式。',
    result_format_requires_input:'步骤结果的格式仍有问题，请查看原文后重试。',
    execution_snapshot_missing:'缺少本次执行的代码快照，请核对执行结果。',
    delivery_confirmed_not_sent:'已核实上次交接没有发出。',
    delivery_found_observing:'已找到原会话的交接，正在等待执行结果。',
    run_timeout:'已达到本次运行的总时限。',
    workflow_timeout:'已达到运行或步骤时限，请核对当前进度。',
    manual_review_preparing:'正在准备修复后的评审证据。',
    manual_review_cancelled:'本次复审准备已停止。'
  };
  const manualReviewLabels={manual_review_passed:'复审通过',manual_review_changes_requested:'复审要求修改',manual_review_blocked:'复审受阻'};
  function runReasonText(raw){
    const translated=projectError(raw);
    if(translated!==raw)return translated;
    const reason=raw.replace(/^runtime_error:\s*/,'');
    const code=reason.split(/[:\r\n]/,1)[0];
    if(Object.hasOwn(runReasonLabels,code))return runReasonLabels[code];
    return /^[a-z][a-z0-9]*(_[a-z0-9]+)+$/.test(code)?'当前步骤返回了技术信息，请查看技术详情。':reason;
  }
  function runReasonNotice(run){
    const message=runReasonText(run.reason),notice=node('div','wf-reason');
    notice.append(node('span','',message));
    if(message!==run.reason){
      const detail=node('details','wf-reason-details'),summary=node('summary','','技术详情');
      detail.dataset.wfDisclosure='run-reason';
      summary.dataset.wfFocus='run-reason';
      detail.append(summary,node('pre','',run.reason));
      notice.append(detail);
    }
    return notice;
  }
  function repairRoundLimit(definition,step){
    return step?.maxReworks??definition.limits?.maxReworks??defaultRepairRounds;
  }
  function setDefinition(definition){
    if(definition.id!==state.definition?.id)selectedEditorStep=null;
    state.definition=clone(definition);
    const limits=state.definition.limits||(state.definition.limits={maxReworks:defaultRepairRounds});
    for(const step of state.definition.steps){
      if(step.role==='review')step.maxReworks=repairRoundLimit(state.definition,step);
    }
    if(state.catalog?.optionalTimeouts&&!limits.customTimeouts&&limits.stepTimeoutMs===1800000&&limits.runTimeoutMs===7200000){
      delete limits.stepTimeoutMs;delete limits.runTimeoutMs;
    }
    state.invalidVerification=null;draftBaseline=JSON.stringify(state.definition);
  }
  function canLeaveDraft(){return !state.busy&&(!state.definition||state.mode!=='edit'||JSON.stringify(state.definition)===draftBaseline&&state.invalidVerification==null||window.confirm('模板有未保存的修改，确定放弃这些修改吗？'));}
  function focusIdentity(element){
    if(!element?.matches('button,summary[data-wf-focus],li[data-wf-focus],section[data-wf-focus]')||!root?.querySelector('.wf-panel').contains(element))return null;
    return {key:element.dataset.wfFocus||element.getAttribute('aria-label')||element.textContent,stepId:element.closest('.wf-step')?.dataset.stepId};
  }
  function restoreFocus(identity){
    const panel=root?.querySelector('.wf-panel');if(!identity||!panel||panel.inert)return;
    const scope=identity.stepId?[...body.querySelectorAll('.wf-step')].find(n=>n.dataset.stepId===identity.stepId):panel;
    const target=[...(scope?.querySelectorAll('button:not(:disabled),summary[data-wf-focus],li[data-wf-focus],section[data-wf-focus]')||[])].find(n=>n.offsetParent!==null&&(n.dataset.wfFocus||n.getAttribute('aria-label')||n.textContent)===identity.key);
    target?.focus({preventScroll:true});
    return target;
  }
  function present(dialog,initial,sheetHeading,opener=actionOpener||document.activeElement){
    popupSequence++;
    const parentDialog=opener?.closest('.wf-picker,.wf-reader');dialog.setAttribute('aria-modal','true');
    if(parentDialog)parentDialog.inert=true;
    const identity=focusIdentity(opener),sheet=!desktop&&sheetHeading?phoneSheet(dialog,sheetHeading):null;
    dialog._wfClose=(restore=true)=>{sheet?.remove();dialog.remove();if(parentDialog)parentDialog.inert=false;root.querySelector('.wf-panel').inert=!!root.querySelector('.wf-reader,.wf-picker');if(restore){if(opener?.isConnected)opener.focus({preventScroll:true});else if(identity)restoreFocus(identity);else root.querySelector('[data-wf-close]').focus();}};
    root.querySelector('.wf-panel').inert=true;
    if(sheet)root.append(sheet.shade);
    root.append(dialog);
    sheet?.enter();
    (initial||dialog.querySelector('button,input,textarea'))?.focus();return dialog;
  }
  function dismiss(dialog,restore=true){dialog._wfStopLoading?.();if(dialog._wfClose)dialog._wfClose(restore);else dialog.remove();}
  function requestDismiss(dialog){if(state.busy)return;if(dialog._wfDismiss)dialog._wfDismiss();else dismiss(dialog);}
  function dismissPopups(){
    const popups=[...root.querySelectorAll('.wf-reader,.wf-picker,.wf-menu')];
    for(const popup of popups.reverse())dismiss(popup,false);
  }
  function phoneSheet(dialog,heading){
    const shade=node('div','wf-sheet-backdrop');
    const handle=button('',()=>requestDismiss(dialog),'wf-sheet-handle');
    handle.setAttribute('aria-label','关闭'+dialog.getAttribute('aria-label'));
    dialog.classList.add('wf-bottom-sheet');
    heading.classList.add('wf-sheet-drag-region');
    dialog.prepend(handle);

    let drag=null,motion=null,fade=null,closing=false,suppressClick=false;
    const transform=offset=>'translateY('+offset+'px)';
    const currentOffset=()=>{
      const value=getComputedStyle(dialog).transform;
      return value==='none'?0:new DOMMatrixReadOnly(value).m42;
    };
    function paint(offset){
      dialog.style.transform=transform(offset);
      shade.style.opacity=String(1-Math.min(1,offset/(drag?.height||dialog.offsetHeight||1)));
    }
    function stopMotion(){motion?.cancel();fade?.cancel();motion=fade=null;}
    function settle(close,afterClose){
      const from=currentOffset(),opacity=getComputedStyle(shade).opacity;
      const to=close?dialog.offsetHeight+1:0;
      stopMotion();
      paint(to);
      const finish=()=>{if(close&&dialog.isConnected){dismiss(dialog);afterClose?.();}};
      if(reduceMotion()){finish();return;}
      const timing={duration:close?200:230,easing:close?'cubic-bezier(.32, 0, .55, 1)':'cubic-bezier(.2, .8, .25, 1)'};
      const animation=motion=dialog.animate([{transform:transform(from)},{transform:transform(to)}],timing);
      fade=shade.animate([{opacity},{opacity:shade.style.opacity}],timing);
      animation.finished.then(()=>{if(motion===animation)finish();},()=>{});
    }
    dialog._wfDismiss=afterClose=>{
      if(closing)return;
      closing=true;
      dialog.classList.add('is-dismissing');
      settle(true,afterClose);
    };
    dialog.addEventListener('pointerdown',event=>{
      if(closing||state.busy)return;
      if(!event.isPrimary){
        if(drag?.active){suppressClick=true;settle(false);}
        drag=null;return;
      }
      if(event.button!==0||!event.target.closest('.wf-sheet-handle,.wf-sheet-drag-region'))return;
      suppressClick=false;
      drag={id:event.pointerId,x:event.clientX,y:event.clientY,lastY:event.clientY,lastTime:event.timeStamp,velocity:0,active:false};
    });
    dialog.addEventListener('pointermove',event=>{
      if(closing||!drag||drag.id!==event.pointerId)return;
      const dx=Math.abs(event.clientX-drag.x),dy=event.clientY-drag.y;
      if(!drag.active){
        if(Math.max(dx,Math.abs(dy))<8)return;
        if(dy<=dx){drag=null;return;}
        drag.active=true;
        drag.height=dialog.offsetHeight;
        drag.startOffset=currentOffset();
        dialog.setPointerCapture(event.pointerId);
        stopMotion();
      }
      const elapsed=event.timeStamp-drag.lastTime;
      if(event.clientY!==drag.lastY&&elapsed>0){
        drag.velocity=(event.clientY-drag.lastY)/elapsed;
        drag.lastY=event.clientY;
        drag.lastTime=event.timeStamp;
      }
      drag.offset=Math.max(0,drag.startOffset+dy);
      paint(drag.offset);
    });
    function release(event){
      if(!drag||drag.id!==event.pointerId)return;
      const current=drag;drag=null;
      if(!current.active||closing)return;
      suppressClick=true;
      const distance=Math.min(96,Math.max(52,current.height*.25));
      const flick=current.offset>=28&&current.velocity>.55&&event.timeStamp-current.lastTime<95;
      if(event.type==='pointerup'&&(current.offset>=distance||flick))requestDismiss(dialog);
      else settle(false);
    }
    dialog.addEventListener('pointerup',release);
    dialog.addEventListener('pointercancel',release);
    dialog.addEventListener('lostpointercapture',event=>{if(event.target===dialog)release(event);});
    dialog.addEventListener('pointerleave',event=>{if(!drag?.active)release(event);});
    dialog.addEventListener('click',event=>{
      if(!closing&&(!suppressClick||event.detail===0||!handle.contains(event.target)))return;
      event.preventDefault();event.stopImmediatePropagation();
    },true);
    return {
      shade,
      enter(){
        if(reduceMotion())return;
        dialog.style.transform=transform(18);
        shade.style.opacity='0';
        settle(false);
      },
      remove(){stopMotion();shade.remove();},
    };
  }
  async function api(name,args,options){
    args=args||{};
    if(desktop)return window.__TAURI_INTERNALS__.invoke('workflow_'+name,args);
    const query=new URLSearchParams(location.search),hash=new URLSearchParams(location.hash.slice(1));
    const token=hash.get('k')||query.get('k')||localStorage.getItem('linger.mobile.token')||'';
    const account=hash.get('s')||localStorage.getItem('linger.mobile.accountSession')||'';
    const auth=token?'k='+encodeURIComponent(token):'s='+encodeURIComponent(account);
    let payload=null;
    if(name==='control')payload=Object.assign({},args,{action:args.action});
    if(['start','save','delete','sessions','models','preview','branches','rename_run'].includes(name))payload=Object.assign({},args,{action:name});
    if(name==='get_run')payload={action:'get',runId:args.runId,afterSeq:0};
    if(name==='events')payload={action:'events',runId:args.runId,afterSeq:args.afterSeq};
    if(name==='legacy_events')payload={action:'get',runId:args.runId,afterSeq:args.afterSeq};
    if(name==='export')payload={action:'export',runId:args.runId};
    const endpoint=name==='project_groups'
      ? '/api/workflows?'+new URLSearchParams({view:'project-groups',workspace:args.workspace||''})
      : '/api/workflows';
    let value;
    if(window.lingerMobileApi)value=await window.lingerMobileApi(endpoint,payload||undefined,{...options,showNetworkProgress:false});
    else{const response=await fetch(endpoint+(endpoint.includes('?')?'&':'?')+auth,{...(payload?{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(payload)}:{}),signal:options?.signal});value=await response.json();if(!response.ok){const error=Error(value?.error||'工作流连接失败');error.status=response.status;throw error;}}
    if(value?.error)throw Error(value.error);
    if(name==='get_run')return value.run;
    if(name==='legacy_events')return value.events;
    if(name==='list')return value.templates;if(name==='runs')return value.runs;if(name==='catalog')return value.catalog;return value;
  }
  function choice(label,value,options,change,loadOptions,loadingText='正在加载会话…',refreshSelection=render){
    const box=node('div','wf-field');box.append(node('span','wf-label',label));
    function displaySelection(rows){
      const selected=rows.find(row=>row[0]===value),title=selected?.[1]||value||'请选择';
      trigger.textContent=title;
      if(selected?.[3])trigger.append(node('small','wf-choice-detail',selected[3]));
      trigger.setAttribute('aria-label',label+'：'+title+(selected?.[3]?' '+selected[3]:''));
    }
    const trigger=button('',async()=>{
      const old=box.querySelector('.wf-menu');if(old){dismiss(old);return;}root.querySelectorAll('.wf-menu').forEach(menu=>dismiss(menu,false));
      const menu=node('div','wf-menu');menu.setAttribute('role','listbox');menu.setAttribute('aria-label',label);menu._wfClose=(restore=true)=>{menu.remove();trigger.setAttribute('aria-expanded','false');if(restore)trigger.focus();};
      box.append(menu);trigger.setAttribute('aria-expanded','true');
      let rows=options;
      if(loadOptions){
        try{
          rows=loadOptions(menu);
          if(!Array.isArray(rows)){
            const status=loadingStatus(loadingText);menu.append(status);
            const finish=menu._wfStopLoading=buttonProgress(trigger);
            try{rows=await rows;}finally{finish();}
            if(!menu.isConnected)return;
            status.remove();
          }
          displaySelection(rows);
        }catch(error){if(!menu.isConnected)return;dismiss(menu);throw error;}
      }
      rows.forEach(([id,title,disabled,description,data])=>{
        const item=button(title,()=>{change(id,description,data);dismiss(menu);refreshSelection();},'wf-option');
        if(description)item.append(node('small','wf-choice-detail',description));
        item.disabled=!!disabled;item.setAttribute('role','option');item.setAttribute('aria-selected',String(id===value));menu.append(item);
      });
      (menu.querySelector('[aria-selected="true"]:not(:disabled)')||menu.querySelector('button:not(:disabled)'))?.focus();
      menu.addEventListener('keydown',e=>{const items=[...menu.querySelectorAll('button:not(:disabled)')],i=items.indexOf(document.activeElement);if(e.key==='ArrowDown'||e.key==='ArrowUp'){e.preventDefault();items[(i+(e.key==='ArrowDown'?1:-1)+items.length)%items.length]?.focus();}if(e.key==='Escape'){e.stopPropagation();dismiss(menu);}});
    });
    displaySelection(options);trigger.dataset.wfFocus='choice:'+label;
    trigger.setAttribute('aria-haspopup','listbox');trigger.setAttribute('aria-expanded','false');box.append(trigger);return box;
  }
  async function readStoredProjectGroups(workspace){
    const data=await api('project_groups',{workspace});
    if(Array.isArray(data?.groups))return data;
    // Older phone hosts return the ordinary overview for an unknown GET view.
    if(!desktop&&data?.catalog&&window.lingerMobileApi&&window.lingerMobileCollectKnownWorkspacePaths){
      const frame=await window.lingerMobileApi('/api/state',undefined,{showNetworkProgress:false});
      if(Array.isArray(frame?.sessions)){
        const groups=window.lingerMobileCollectKnownWorkspacePaths(frame.sessions).map(path=>({
          key:window.lingerMobileNormalizeGroupKey(path),name:window.lingerMobileGroupDisplayName(path),path
        }));
        return {groups,selectedKey:window.lingerMobileNormalizeGroupKey(workspace)};
      }
    }
    throw Error('电脑端未返回项目分组，请更新 Linger 后重试。');
  }
  function projectGroupField(definition){
    const workspace=definition.workspace||'';
    function sidebar(){
      const detail={workspace,selectedKey:'',groups:[]};
      window.dispatchEvent(new CustomEvent('linger:workflow-project-groups',{detail}));
      return detail;
    }
    function options(side,stored){
      const useStored=!side.groups.length&&!!stored;
      const groups=useStored?stored.groups.filter(group=>!side.isDismissed?.(group.key)):side.groups;
      const selectedKey=side.selectedKey||(stored?.workspace===workspace?stored.selectedKey:'');
      const rows=groups.map(({key,name,path})=>[workspace&&key===selectedKey?workspace:path,name,false,path]);
      if(!rows.length)rows.push([null,'暂无项目分组',true]);
      if(workspace&&!rows.some(row=>row[0]===workspace))rows.unshift([workspace,'已保存目录',true,workspace]);
      return [['','暂不选择'],...rows];
    }
    function load(menu){
      if(state.error.startsWith('读取项目分组失败'))clearError();
      const side=sidebar();
      if(side.groups.length)return options(side);
      return readStoredProjectGroups(workspace).then(data=>{
        if(!menu.isConnected)return [];
        const stored={...data,workspace};
        storedProjectGroups.set(definition,stored);
        return options(sidebar(),stored);
      }).catch(error=>{
        if(!menu.isConnected)return [];
        const latest=sidebar();
        if(latest.groups.length)return options(latest);
        throw Error('读取项目分组失败，请重新展开重试。'+String(error?.message||error));
      });
    }
    const box=choice('项目分组',workspace,options(sidebar(),storedProjectGroups.get(definition)),(id,path)=>{
      if(id!==workspace)delete definition.branch;
      definition.workspace=id?path:null;
      clearError();
    },load,'正在读取项目分组…');
    box.classList.add('wf-project-field');
    return box;
  }
  function developmentBranchField(definition){
    const branch=definition.branch||'';
    const initial=[['','跟随当前分支']];
    if(branch)initial.push([branch,branch]);
    const box=choice('开发分支',branch,initial,value=>{
      if(value)definition.branch=value;else delete definition.branch;
      clearError();
    },async()=>{
      const {current,branches}=await api('branches',{workspace:definition.workspace});
      const rows=[['',current?'跟随当前分支（'+current+'）':'当前未检出分支，请选择本地分支',!current],
        ...branches.map(name=>[name,name])];
      if(branch&&!branches.includes(branch))rows.push([branch,branch+'（本地分支已不存在）',true]);
      return rows;
    },'正在读取本地分支…');
    box.classList.add('wf-branch-field');
    return box;
  }
  function clearModelOptions(target,model=null){
    target.model=model;
    delete target.effort;
    delete target.modelParams;
    delete target.maxMode;
  }
  function setStepTransport(target,transport){
    if((target.transport||'desktop')!==transport)clearModelOptions(target);
    target.transport=transport;
  }
  function stepCatalogArgs(target,workspace){
    return {engine:target.engine,transport:target.transport||null,sessionId:target.sessionId||null,workspace:workspace||null};
  }
  function catalogRows(catalog,key){
    const available=key==='models'?'availableModels':'availableModes';
    const rows=catalog[key]||catalog[available];
    return Array.isArray(rows)?rows:Array.isArray(rows?.[available])?rows[available]:[];
  }
  async function openStepModes(step,changed){
    clearError();
    const dialog=node('div','wf-picker');dialog.setAttribute('role','dialog');dialog.setAttribute('aria-label','选择模式');
    const options=node('div','wf-picker-options');let request=0;
    const select=id=>{step.target.mode=id||null;dismiss(dialog);changed();};
    dialog.append(node('h3','','选择模式'),button('沿用客户端默认',()=>select(null)),options,button('取消',()=>dismiss(dialog)));present(dialog);
    async function load(){
      const ticket=++request;
      const finish=popupProgress(dialog,options,'正在加载，可随时取消…');
      options.setAttribute('aria-busy','true');
      try{
        const catalog=await api('models',stepCatalogArgs(step.target));if(!dialog.isConnected||ticket!==request)return;
        const rows=catalogRows(catalog,'modes');
        options.replaceChildren();rows.map(m=>[m.id||m.modelId||m.name,m.label||m.name||m.id]).filter(m=>m[0]).forEach(([id,label])=>options.append(button(label,()=>select(id))));
        if(!rows.length)options.append(node('p','wf-sub','客户端暂未返回可选项，可先沿用默认。'));
      }catch(error){if(!dialog.isConnected||ticket!==request)return;const failure=node('p','wf-reason','加载失败：'+String(error?.message||error));failure.setAttribute('role','alert');options.replaceChildren(failure,button('重试',load));}
      finally{finish();if(dialog.isConnected&&ticket===request)options.setAttribute('aria-busy','false');}
    }
    await load();
  }
  const modelId=row=>row.id||row.modelId||row.name;
  const modelLabel=row=>row.label||row.name||modelId(row);
  const enabledOption=row=>!row.disabled&&row.available!==false;
  function modelOptionGroups(row,engine){
    const groups=[];
    const efforts=(row.efforts||[]).filter(choice=>choice.id&&enabledOption(choice));
    if(efforts.length&&['chatgpt','grok','claude','kiro'].includes(engine)){
      groups.push({id:'effort',isEffort:true,label:row.effortHeading||(engine==='chatgpt'?'推理强度':'推理档位'),
        values:efforts.map(choice=>({...choice,value:choice.id}))});
    }
    if(['chatgpt','cursor','claude','kiro'].includes(engine)){
      for(const def of row.params||[]){
        if(!def.id||(engine==='chatgpt'&&def.id!=='serviceTier'))continue;
        const values=(def.values||[]).filter(choice=>typeof choice.value==='string'&&enabledOption(choice));
        if(values.length)groups.push({id:def.id,label:def.name||def.label||def.id,values,tooltip:def.tooltip});
      }
    }
    return groups;
  }
  function modelCatalogKey(target,workspace){
    return JSON.stringify([target.engine,target.transport||'desktop',target.engine==='cursor'?(target.sessionId||workspace||''):'']);
  }
  function stepModelLabel(target,workspace){
    if(!target.model)return '';
    const row=modelCatalogs.get(modelCatalogKey(target,workspace))?.find(row=>modelId(row)===target.model);
    const groups=row?modelOptionGroups(row,target.engine):[];
    const labels=[row?modelLabel(row):target.model];
    if(target.effort)labels.push(groups.find(group=>group.isEffort)?.values.find(choice=>choice.value===target.effort)?.label||target.effort);
    for(const param of target.modelParams||[]){
      const label=groups.find(group=>!group.isEffort&&group.id===param.id)?.values.find(choice=>choice.value===param.value)?.label;
      labels.push(label||(param.id==='serviceTier'?({standard:'标准',priority:'快速'}[param.value]||param.value):param.value));
    }
    return labels.join(' · ');
  }
  function pickCursorVariant(row,draft,choice){
    let best=null,bestScore=-1,bestRank=-1;
    const preferMax=draft.maxMode===true;
    for(const variant of row.variants||[]){
      const values=variant.values||[];
      if(choice&&!values.some(value=>value.id===choice.id&&value.value===choice.value))continue;
      const score=values.filter(value=>draft.modelParams.some(param=>param.id===value.id&&param.value===value.value)).length;
      const rank=2*Number(!!variant.isMax===preferMax)+Number(preferMax?!!variant.isDefaultMax:!!variant.isDefaultNonMax);
      if(score>bestScore||score===bestScore&&rank>bestRank){
        best=variant;bestScore=score;bestRank=rank;
      }
    }
    if(best){
      draft.modelParams=best.values||[];
      draft.maxMode=!!best.isMax;
    }
  }
  function openStepModels(step,changed,workspace){
    clearError();
    const {target}=step,engine=target.engine;
    const draft={model:target.model||null,effort:target.effort,modelParams:target.modelParams||[],maxMode:target.maxMode};
    const dialog=node('div','wf-picker wf-client-picker wf-model-picker');
    dialog.setAttribute('role','dialog');dialog.setAttribute('aria-label','模型设置');
    const heading=node('header','wf-sheet-head');
    heading.append(node('h3','','模型设置'),node('span','wf-sub',engineName(engine)));
    const options=node('div','wf-picker-options wf-sheet-scroll');
    const list=node('div','wf-model-choices');
    list.setAttribute('role','group');list.setAttribute('aria-label','模型');
    const settings=node('div','wf-model-settings');
    const invalidSettings=node('p','wf-reason','已保存的模型设置不在当前目录中，请重新选择。');
    const status=node('div','wf-model-status');
    let rows=[],loaded=false;
    const footer=node('footer','wf-model-footer');
    const cancel=button('取消',()=>dismiss(dialog));
    const apply=button('完成',()=>{
      clearModelOptions(target,draft.model);
      if(draft.effort)target.effort=draft.effort;
      if(draft.modelParams.length)target.modelParams=draft.modelParams;
      if(draft.maxMode)target.maxMode=true;
      dismiss(dialog);
      changed();
    },'wf-btn wf-primary');
    footer.append(cancel,apply);
    options.append(list,settings,invalidSettings,status);
    dialog.append(heading,options,footer);
    present(dialog,cancel,heading);

    function modelChoice(id,label,disabled=false){
      const item=button('',()=>{
        if(draft.model!==id||apply.disabled){
          Object.assign(draft,{model:id,effort:undefined,modelParams:[],maxMode:undefined});
          setDefaults();
        }
        paint();
      },'wf-model-choice');
      item.dataset.model=id||'';
      item.disabled=disabled;
      item.append(node('span','',label),node('span','wf-client-check'));
      list.append(item);
    }
    function selectedModel(){return rows.find(row=>modelId(row)===draft.model&&enabledOption(row));}
    function setDefaults(){
      const row=selectedModel();
      if(!row)return;
      if(engine==='cursor'&&row.variants?.length){
        pickCursorVariant(row,draft);
        return;
      }
      for(const group of modelOptionGroups(row,engine)){
        const choice=group.values.find(choice=>choice.default)||group.values[0];
        if(group.isEffort)draft.effort=choice.value;
        else draft.modelParams.push({id:group.id,value:choice.value});
      }
    }
    function paint(){
      for(const item of list.children)item.setAttribute('aria-pressed',String(item.dataset.model===(draft.model||'')));
      const row=selectedModel(),groups=row?modelOptionGroups(row,engine):[];
      const paramValues=new Map(draft.modelParams.map(param=>[param.id,param.value]));
      function validPick(id,value,isEffort){
        return groups.some(group=>group.id===id&&!!group.isEffort===isEffort
          &&group.values.some(choice=>choice.value===value));
      }
      const incompatibleVariant=engine==='cursor'&&row?.variants?.length&&!row.variants.some(variant=>
        !!variant.isMax===!!draft.maxMode&&(variant.values||[]).length===paramValues.size
        &&(variant.values||[]).every(value=>paramValues.get(value.id)===value.value));
      const invalid=!!draft.model&&(!row||draft.effort&&!validPick('effort',draft.effort,true)
        ||incompatibleVariant||draft.modelParams.some(param=>!validPick(param.id,param.value,false)));
      apply.disabled=invalid;
      invalidSettings.hidden=!loaded||!invalid;
      settings.replaceChildren();
      if(!row)return;
      for(const group of groups){
        const section=node('section','wf-model-group');
        const chips=node('div','wf-model-chips');
        const current=group.isEffort?draft.effort:paramValues.get(group.id);
        chips.setAttribute('role','group');chips.setAttribute('aria-label',group.label);
        for(const choice of group.values){
          const chip=button(choice.label||choice.value,()=>{
            if(group.isEffort)draft.effort=choice.value;
            else if(engine==='cursor'&&row.variants?.length)pickCursorVariant(row,draft,{id:group.id,value:choice.value});
            else draft.modelParams=[...draft.modelParams.filter(param=>param.id!==group.id),{id:group.id,value:choice.value}];
            paint();
            settings.querySelectorAll('.wf-model-chips')[groups.indexOf(group)]?.querySelectorAll('button')[group.values.indexOf(choice)]?.focus({preventScroll:true});
          },'wf-btn wf-model-chip');
          chip.setAttribute('aria-pressed',String(choice.value===current));
          if(choice.description)chip.title=choice.description;
          if(engine==='cursor'&&row.variants?.length){
            chip.disabled=!row.variants.some(variant=>variant.values?.some(value=>value.id===group.id&&value.value===choice.value));
          }
          chips.append(chip);
        }
        section.append(node('h4','',group.label),chips);
        if(!group.isEffort){
          const description=group.values.find(choice=>choice.value===current)?.description||group.tooltip;
          if(description)section.append(node('p','wf-sub',description));
        }
        settings.append(section);
      }
    }
    async function load(){
      rows=[];loaded=false;
      list.replaceChildren();
      modelChoice(null,'沿用客户端默认');
      paint();
      options.setAttribute('aria-busy','true');
      const finish=popupProgress(dialog,status,'正在读取客户端的模型设置…');
      try{
        const catalog=await api('models',stepCatalogArgs(target,workspace));
        if(!dialog.isConnected)return;
        rows=catalogRows(catalog,'models').filter(row=>row&&modelId(row));
        loaded=true;
        modelCatalogs.set(modelCatalogKey(target,workspace),rows);
        for(const row of rows)modelChoice(modelId(row),modelLabel(row),!enabledOption(row));
        if(draft.model&&!draft.effort&&!draft.modelParams.length&&draft.maxMode==null)setDefaults();
        paint();
        status.replaceChildren();
        if(!rows.length||catalog.catalogError){
          status.append(node('p','wf-sub',catalog.reason||catalog.catalogError||'客户端暂未返回可用模型。'));
        }
        const selected=list.querySelector('[aria-pressed="true"]');
        if(selected)list.scrollTop=Math.max(0,selected.offsetTop-(list.clientHeight-selected.offsetHeight)/2);
      }catch(error){
        if(!dialog.isConnected)return;
        const failure=node('p','wf-reason','加载失败：'+String(error?.message||error));
        failure.setAttribute('role','alert');status.replaceChildren(failure,button('重试',load));
      }finally{
        finish();
        if(dialog.isConnected)options.setAttribute('aria-busy','false');
      }
    }
    load();
  }
  function normalizeSteps(){
    const d=state.definition;d.steps.forEach((step,index)=>{const earlier=d.steps.slice(0,index);step.inputs=(step.inputs||[]).filter(id=>earlier.some(s=>s.id===id));if(step.role!=='review'||step.repairTarget&&!earlier.some(s=>s.id===step.repairTarget&&s.role==='execute'))step.repairTarget=null;});
  }
  function move(index,to){
    if(to<0||to>=state.definition.steps.length)return;
    const steps=[...state.definition.steps],[step]=steps.splice(index,1);steps.splice(to,0,step);
    const blocked=steps.find((current,i)=>{const earlier=steps.slice(0,i);return (current.inputs||[]).some(id=>!earlier.some(s=>s.id===id))||current.role==='review'&&(!earlier.some(s=>s.role==='execute')||current.repairTarget&&!earlier.some(s=>s.id===current.repairTarget&&s.role==='execute'));});
    if(blocked){showError('无法移动：会破坏「'+blocked.name+'」的前序依赖，请先调整输入引用或返工目标。');return;}
    clearError();state.definition.steps=steps;render();
  }
  function addStep(){
    if(state.definition.steps.length>=64){showError('工作流最多支持 64 个步骤');return;}
    const d=state.definition,previous=d.steps.at(-1),id='step-'+newId().slice(9);
    const engine=sessionClientGroup('chatgpt')?.defaultEngine||'chatgpt';
    d.steps.push({id,name:'新步骤',role:'text',target:{engine,sessionId:null,model:null,mode:null,transport:engine==='chatgpt'?'desktop':null},instruction:'处理传入的内容并返回完整结果',inputs:previous?[previous.id]:[],repairTarget:null,confirmAfter:false});clearError();render();
    const card=[...body.querySelectorAll('.wf-step')].find(n=>n.dataset.stepId===id),fold=card?.closest('details');if(fold)fold.open=true;
    if(card)editStepName(card);
  }
  function newTemplate(preset,dialog){
    if(!canLeaveDraft())return;
    if(dialog)dismiss(dialog,false);
    const definition=preset||{
      schemaVersion:state.catalog.schemaVersion??1, name:'未命名模板', workspace:null,
      runtimeFiles:[], verificationCommands:[], steps:[],
      limits:state.catalog.templates?.[0]?.limits??{maxReworks:defaultRepairRounds}
    };
    setDefinition({...definition,id:newId(),revision:0});
    state.run=null;state.mode='edit';state.phoneScreen='detail';clearError();render();
    const field=body.querySelector(preset?'.wf-brief textarea':'[name="workflowName"]');
    const settings=field?.closest('details');
    if(settings)settings.open=true;
    field?.focus({preventScroll:true});
    if(!preset)field?.select();
  }
  const clientNames={chatgpt:'ChatGPT',antigravity:'Antigravity',grok:'Grok CLI',claude:'Claude Code',kiro:'Kiro CLI','kiro-ide':'Kiro IDE',cursor:'Cursor','grok-bot':'Grok Bot'};
  const engineName=value=>state.catalog?.capabilities?.find(c=>c?.engine===value)?.label||clientNames[value]||value;
  const roleName=value=>roles.find(role=>role[0]===value)?.[1]||value;
  const sessionClientGroup=engine=>window.lingerSessionList?.clientGroup?.(state.catalog?.sessionClients,engine);
  function preferredNewClients(clients){
    return clients.filter(client=>(sessionClientGroup(client.engine)?.defaultEngine||client.engine)===client.engine);
  }
  function workflowClients(){
    // Older hosts advertise workspaceExecution but have no per-role catalog.
    const advertised=state.catalog?.capabilities;
    const legacy=['chatgpt','antigravity','grok','claude'];
    const rows=Array.isArray(advertised)&&advertised.some(c=>c?.engine)?advertised:legacy.map(engine=>({engine,workspaceExecution:['grok','claude'].includes(engine)}));
    return rows.filter(c=>c?.engine&&c.workflowReady!==false).map(c=>{
      const legacyReview=['grok','claude'].includes(c.engine);
      return {...c,label:c.label||clientNames[c.engine]||c.engine,
        supportedRoles:c.supportedRoles||['plan','text',...(c.workspaceExecution?['execute']:[]),...(legacyReview&&c.workspaceExecution?['review']:[])],
        reviewAccess:c.reviewAccess??(legacyReview?'snapshot':null),
        sessionModes:c.sessionModes??legacyReview};
    });
  }
  function selectClient(target,role,client){
    const changed=target.engine!==client.engine;
    if(changed){
      clearModelOptions(target);
      Object.assign(target,{engine:client.engine,mode:null,sessionId:null,transport:client.engine==='chatgpt'?'desktop':null});
    }
    if(role==='execute'&&client.executionTransport&&target.transport!==client.executionTransport){
      setStepTransport(target,client.executionTransport);target.sessionId=null;
    }
    if(!client.sessionModes||role==='review')target.mode=null;
    if(client.sessionModels===false)clearModelOptions(target);
  }
  const roleInstructions={text:'处理传入的内容并返回完整结果',plan:'拆解任务，给出开发步骤和验收标准。',execute:'按照计划修改项目代码，运行验证并说明结果。',review:'独立检查代码变更和验证结果，指出需要修复的问题。'};
  function changeStepRole(step,role){
    if(step.instruction===roleInstructions[step.role])step.instruction=roleInstructions[role];
    if(role!=='review')delete step.maxReworks;
    else if(step.role!==role)step.maxReworks=defaultRepairRounds;
    step.role=role;
    const supported=workflowClients().filter(client=>client.supportedRoles.includes(role));
    const available=preferredNewClients(supported);
    const favored=role==='review'?'claude':'grok';
    const client=supported.find(c=>c.engine===step.target.engine)||available.find(c=>c.engine===(sessionClientGroup(favored)?.defaultEngine||favored))||available[0];
    if(client)selectClient(step.target,role,client);
    normalizeSteps();
  }
  function clientDetail(client,role){
    if(role==='review')return client.reviewAccess==='snapshot'?'独立评审目录 · 只读计划模式':'评审本次代码差异和验证结果';
    if(role==='execute'&&client.executionTransport==='silent')return '静默后台 · 在项目目录执行';
    if(client.engine==='antigravity')return '使用电脑中已打开的原生项目';
    if(client.engine==='chatgpt')return supportsSilentTransport()?'可选桌面或静默后台会话':'使用桌面会话';
    if(client.engine==='kiro')return '使用 Kiro CLI 的项目会话';
    if(client.engine==='kiro-ide')return '使用 Kiro IDE 的项目会话';
    if(client.engine==='cursor')return '使用已打开项目的 Cursor 桌面会话';
    if(client.engine==='grok-bot')return '使用所选 Grok Bot Agent 的会话';
    return role==='execute'?'在项目目录执行 · 可选模型与模式':'CLI · 独立工作流会话';
  }
  function clientMark(engine){
    const mark=node('span','wf-client-mark');mark.dataset.engine=engine;mark.setAttribute('aria-hidden','true');
    const icon={chatgpt:'openai',grok:'grok',claude:'claude-color',antigravity:'antigravity-color',kiro:'kiro-color','kiro-ide':'kiro-color',cursor:'cursor','grok-bot':'grok'}[engine];
    if(!desktop&&icon&&document.getElementById('client-icon-'+icon)&&window.lingerMobileClientIcon)mark.append(window.lingerMobileClientIcon(engine));
    else if(desktop&&icon){
      const logo=node('span','wf-client-logo');logo.style.setProperty('--client-icon','url("/assets/client-icons/'+icon+'.svg")');
      logo.classList.toggle('is-mono',['chatgpt','cursor','grok','grok-bot'].includes(engine));mark.append(logo);
    }else mark.dataset.initial=engineName(engine).slice(0,1);
    return mark;
  }
  function clientField(target,role,changed){
    const box=node('div','wf-field wf-client-field');box.append(node('span','wf-label','客户端'));
    const trigger=button(engineName(target.engine),()=>{
      const clients=preferredNewClients(workflowClients()),available=clients.filter(c=>c.supportedRoles.includes(role));
      const dialog=node('div','wf-picker wf-client-picker');dialog.setAttribute('role','dialog');dialog.setAttribute('aria-label','选择客户端');
      const head=node('header','wf-sheet-head'),titles=node('div');
      titles.append(node('h3','','选择客户端'),node('p','wf-sub',roleName(role)+' · '+available.length+' 个可选'));
      head.append(titles);
      if(desktop)head.append(button('关闭',()=>dismiss(dialog),'wf-btn wf-sheet-close'));
      const content=node('div','wf-sheet-scroll'),list=node('div','wf-client-options');
      list.setAttribute('role','group');list.setAttribute('aria-label',roleName(role)+'可用客户端');
      for(const client of available){
        const selected=client.engine===target.engine;
        const item=button('',()=>{
          selectClient(target,role,client);
          if(!dialog._wfDismiss){dismiss(dialog);changed();return;}
          list.querySelector('[aria-pressed="true"]')?.setAttribute('aria-pressed','false');
          item.setAttribute('aria-pressed','true');
          dialog._wfDismiss(changed);
        },'wf-client-option');
        item.dataset.engine=client.engine;item.setAttribute('aria-pressed',String(selected));
        const copy=node('span','wf-client-copy');copy.append(node('strong','',client.label),node('small','',clientDetail(client,role)));
        item.append(clientMark(client.engine),copy,node('span','wf-client-check'));list.append(item);
      }
      if(!available.length)list.append(node('p','wf-sub','当前电脑没有支持此职责的客户端。'));
      content.append(list);
      const other=clients.filter(c=>!c.supportedRoles.includes(role)).map(c=>({label:c.label,reason:'此电脑版本支持'+c.supportedRoles.map(roleName).join('、')+'。'}));
      other.push(...(state.catalog?.unavailableClients||[]));
      if(other.length){
        const more=node('details','wf-other-clients');more.append(node('summary','','其他客户端（'+other.length+'）'));
        for(const client of other){const line=node('p');line.append(node('strong','',client.label),node('span','',client.reason));more.append(line);}
        content.append(more);
      }
      dialog.append(head,content);present(dialog,list.querySelector('[aria-pressed="true"]')||list.querySelector('button'),head);
      dialog.addEventListener('keydown',event=>{
        if(!['ArrowDown','ArrowUp','Home','End'].includes(event.key)||!list.contains(event.target))return;
        event.preventDefault();const items=[...list.querySelectorAll('button')],i=items.indexOf(event.target);
        const next=event.key==='Home'?0:event.key==='End'?items.length-1:(i+(event.key==='ArrowDown'?1:-1)+items.length)%items.length;
        items[next]?.focus();
      });
    },'wf-btn wf-client-trigger');
    trigger.dataset.wfFocus='choice:客户端';trigger.setAttribute('aria-label','客户端：'+engineName(target.engine));trigger.setAttribute('aria-haspopup','dialog');
    trigger.prepend(clientMark(target.engine));box.append(trigger);return box;
  }
  const reduceMotion=()=>window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  function flowStrip(definition,interactive=false){
    const flow=node('ol','wf-flow');flow.setAttribute('aria-label','步骤交接顺序');
    definition.steps.forEach((step,index)=>{
      const item=node('li');item.dataset.role=step.role;
      const content=interactive?button('',()=>{
        const card=[...body.querySelectorAll('.wf-step')].find(card=>card.dataset.stepId===step.id);if(!card)return;
        const fold=card.closest('.wf-step-fold');if(fold)fold.open=true;
        if(selectedEditorStep!==step.id){
          flow.querySelector('[aria-current="step"]')?.removeAttribute('aria-current');
          body.querySelector('.wf-editor-step[data-wf-selected]')?.removeAttribute('data-wf-selected');
          selectedEditorStep=step.id;
          content.setAttribute('aria-current','step');
          card.dataset.wfSelected='';
        }
        card.scrollIntoView({behavior:reduceMotion()?'instant':'smooth',block:'start'});
        card.querySelector('input')?.focus({preventScroll:true});
      },'wf-flow-node'):node('div','wf-flow-node');
      if(interactive){
        content.dataset.wfStepLink=step.id;
        content.dataset.wfFocus='step-link:'+step.id;
        content.setAttribute('aria-label','编辑步骤 '+(index+1)+'：'+step.name);
        if(selectedEditorStep===step.id)content.setAttribute('aria-current','step');
      }
      const label=node('strong','',step.name);label.dataset.flowName=step.id;
      const client=node('small','wf-flow-client');
      client.append(clientMark(step.target.engine),node('span','',engineName(step.target.engine)));
      content.append(node('span','wf-flow-role',(index+1)+' / '+roleName(step.role)),label,client);
      item.append(content);flow.append(item);
    });return flow;
  }
  function templatePicker(){
    const available=state.catalog?.templates||[];
    if(!available.length){newTemplate();return;}
    let selected=available[0];
    const dialog=node('div','wf-picker wf-template-picker');dialog.setAttribute('role','dialog');dialog.setAttribute('aria-label','新建模板');
    const heading=node('header','wf-template-heading'),cancel=button('取消',()=>dismiss(dialog));
    heading.append(node('h2','','选择一个起点'),cancel);
    const intro=node('p','wf-template-intro','可以从空白开始添加步骤，也可以选用下面的流程。');
    const layout=node('div','wf-template-layout'),list=node('div','wf-template-choices'),preview=node('section','wf-template-preview');
    list.setAttribute('role','group');list.setAttribute('aria-label','起始模板');preview.setAttribute('aria-label','交接预览');
    const footer=node('footer','wf-template-footer');
    const blank=button('从空白新建',()=>newTemplate(null,dialog),'wf-btn wf-template-blank');
    const use=button('使用此模板',()=>newTemplate(selected,dialog),'wf-btn wf-primary wf-template-use');
    function select(definition,animate=false){
      selected=definition;list.querySelectorAll('button').forEach(button=>button.setAttribute('aria-pressed',String(button.dataset.templateId===definition.id)));
      preview.getAnimations().forEach(animation=>animation.cancel());preview.replaceChildren();
      preview.append(node('span','wf-template-caption','交接预览'),node('h3','',definition.name),flowStrip(definition));
      const checks=node('div','wf-template-facts');checks.append(node('span','',definition.steps.length+' 个步骤'),node('span','',definition.steps.some(step=>step.role==='execute')?'包含代码执行':'文本协作'),node('span','',definition.steps.some(step=>step.role==='review')?'独立审查':'按序交接'));preview.append(checks);
      preview.append(node('p','wf-template-note',definition.steps.some(step=>step.role==='execute')?'在所选项目的开发分支上实现需求，再按验收条件审查改动。':'适合方案、文案与代码文本的接力处理。文本步骤不会代替实际执行或测试。'));
      if(animate&&!reduceMotion())preview.animate([{opacity:.55,transform:'translateY(5px)'},{opacity:1,transform:'translateY(0)'}],{duration:180,easing:'cubic-bezier(.2,.7,.2,1)'});
    }
    available.forEach(definition=>{
      const item=button('',()=>select(definition,true),'wf-template-choice');item.dataset.templateId=definition.id;
      item.append(node('strong','',definition.name),node('small','',definition.steps.length+' 个步骤 · '+[...new Set(definition.steps.map(step=>engineName(step.target.engine)))].join(' / ')));list.append(item);
    });
    footer.append(blank,use);layout.append(list,preview);dialog.append(heading,intro,layout,footer);select(selected);present(dialog,list.querySelector('button'));
  }
  async function busy(fn,{action,success}={}){
    if(state.busy)return;
    const trigger=actionOpener||document.activeElement;
    const opener=focusIdentity(trigger);
    const dialog=trigger?.closest('.wf-reader,.wf-picker');
    dialog?.querySelector('.wf-action-error')?.remove();
    clearError();
    state.busy=true;
    syncBusyControls();
    // A disabled action can lose keyboard focus. Keep it in the current
    // modal scope until the original control is restored or the view changes.
    const pendingScope=state.open&&(dialog||root.querySelector('.wf-panel'));
    if(pendingScope){
      if(!pendingScope.hasAttribute('tabindex'))pendingScope.tabIndex=-1;
      pendingScope.focus({preventScroll:true});
    }
    updateStatus();
    const finish=buttonProgress(trigger);
    let completed=false;
    try{
      const result=await fn();
      completed=true;
      return result;
    }catch(error){
      if(String(error?.message||error).includes('workflow_revision_conflict'))await refresh(false).catch(()=>{});
      showError(error,action);
      if(dialog?.isConnected){
        const message=node('p','wf-reason wf-action-error',state.error);
        message.setAttribute('role','alert');
        trigger.after(message);
      }
    }finally{
      finish();
      state.busy=false;
      const invalid=!!validationTarget;
      render();
      revealValidation();
      let target;
      if(!invalid){
        if(dialog?.isConnected&&trigger.isConnected)trigger.focus({preventScroll:true});
        else target=restoreFocus(opener);
      }
      if(completed&&success){
        if(target)window.lingerInteractions?.feedback(target,'success',{message:success});
        else window.lingerInteractions?.announce(success);
      }
      flushEventRefresh();
      if(state.open&&!root.contains(document.activeElement))root.querySelector('[data-wf-close]').focus();
    }
  }
  function invalidConfig(message,label,stepId=null){validationTarget={label,stepId};throw Error(message);}
  function revealValidation(){
    const target=validationTarget;validationTarget=null;if(!target||!state.open)return;
    const scope=target.stepId?[...body.querySelectorAll('.wf-step')].find(n=>n.dataset.stepId===target.stepId):body;
    const field=[...(scope?.querySelectorAll('.wf-field')||[])].find(n=>n.querySelector('.wf-label')?.textContent.startsWith(target.label));
    if(!field)return;for(let parent=field.parentElement;parent&&parent!==body;parent=parent.parentElement)if(parent.tagName==='DETAILS')parent.open=true;
    const input=field.querySelector('input,textarea,button');input?.setAttribute('aria-invalid','true');input?.focus({preventScroll:true});input?.scrollIntoView({block:'center'});
  }
  function validConfig(){
    if(state.invalidVerification!=null)invalidConfig('请先修正验证命令的 JSON 格式','验证命令');
    const d=state.definition,l=d.limits;
    if(!d.name.trim())invalidConfig('请填写工作流名称','工作流名称');
    if(!d.steps.length)throw Error('请先添加一个步骤。');
    if(d.steps.length>64)throw Error('工作流最多支持 64 个步骤');
    for(const step of d.steps){
      if(step.role!=='review')continue;
      const rounds=repairRoundLimit(d,step);
      if(!Number.isInteger(rounds)||rounds<0||rounds>10)invalidConfig(invalidRepairRounds,repairRoundsLabel,step.id);
    }
    for(const [key,label] of [['stepTimeoutMs','单步时限'],['runTimeoutMs','总时限']]){
      if(l[key]!=null&&(!Number.isSafeInteger(l[key])||l[key]<=0))invalidConfig('invalid_workflow_limits',label);
    }
    if(l.stepTimeoutMs!=null&&l.runTimeoutMs!=null&&l.runTimeoutMs<l.stepTimeoutMs)invalidConfig('invalid_workflow_limits','总时限');
    const incomplete=d.steps.find(s=>!s.name.trim()||!s.instruction.trim());if(incomplete)invalidConfig('每一步都需要名称和指令',!incomplete.name.trim()?'步骤名称':'这一步要做什么',incomplete.id);
    if(d.steps.some((s,index)=>s.role==='review'&&!d.steps.slice(0,index).some(previous=>previous.role==='execute')))throw Error('代码 Review 前需要执行代码步骤；复核文本请选“文本处理”。');
  }
  function canonicalSavedTemplate(definition){
    const {revision:_,limits={},...template}=definition;
    const {customTimeouts,...storedLimits}=limits;
    const legacyDefaults=!customTimeouts&&storedLimits.stepTimeoutMs===1800000&&storedLimits.runTimeoutMs===7200000;
    // These are the native template serializer's defaults. Keep all other
    // fields in the comparison rather than accepting a partial match.
    const canonical={
      ...template,
      workspace:template.workspace??null,
      branch:template.branch??null,
      runtimeFiles:template.runtimeFiles??[],
      verificationCommands:template.verificationCommands??[],
      limits:{...storedLimits,maxReworks:storedLimits.maxReworks??defaultRepairRounds,
        stepTimeoutMs:legacyDefaults?null:storedLimits.stepTimeoutMs??null,
        runTimeoutMs:legacyDefaults?null:storedLimits.runTimeoutMs??null},
      steps:template.steps.map(step=>({
        ...step,inputs:step.inputs??[],repairTarget:step.repairTarget??null,
        maxReworks:step.maxReworks??null,confirmAfter:step.confirmAfter??false,
        target:{...step.target,transport:step.target.transport??null,sessionId:step.target.sessionId??null,
          model:step.target.model??null,effort:step.target.effort??null,modelParams:step.target.modelParams??[],
          maxMode:step.target.maxMode??null,mode:step.target.mode??null},
      })),
    };
    return JSON.stringify(canonical,(_key,value)=>value&&typeof value==='object'&&!Array.isArray(value)
      ?Object.fromEntries(Object.keys(value).sort().map(key=>[key,value[key]])):value);
  }
  async function save(){return busy(async()=>{
    validConfig();
    const definition=await checkedDefinition(state.definition);
    const nextRevision=definition.revision+1;
    let saved;
    try{
      saved=await boundedWorkflowRequest(
        signal=>api('save',{definition},{signal}),
        30000,'保存回执超时，结果尚未确认。草稿已保留，请核对后再试。'
      );
      if(saved?.id!==definition.id||saved.revision!==nextRevision)throw Error('尚未确认模板是否已保存，请核对后再试。');
    }catch(error){
      let latest;
      try{
        latest=await boundedWorkflowRequest(
          signal=>api('list',undefined,{signal}),
          15000,'暂时无法核对模板保存结果。草稿已保留，请先刷新模板列表。'
        );
      }catch(readError){throw readError?.workflowDeadline?readError:error;}
      const candidate=Array.isArray(latest)&&latest.find(template=>template.id===definition.id&&template.revision===nextRevision);
      if(!candidate||!Array.isArray(candidate.steps)||canonicalSavedTemplate(candidate)!==canonicalSavedTemplate(definition))throw error;
      state.templates=latest;
      saved=candidate;
    }
    requireSavedTransports(definition,saved);
    if(state.templates.some(template=>template.id===saved.id)){
      state.templates=state.templates.map(template=>template.id===saved.id?saved:template);
    }else state.templates=[...state.templates,saved];
    setDefinition(saved);
    // Secondary overview failure does not undo an acknowledged save.
    void refresh(false).catch(()=>{});
  },{success:'模板已保存'});}
  async function start(){return busy(async()=>{
    const scope=startScope(), binding=startBinding(scope);
    const stillBound=()=>startScope()===scope&&startBinding(scope)===binding;
    validConfig();
    const d=state.definition;
    if(!d.workspace?.trim()){
      if(d.steps.some(s=>s.role==='execute'))invalidConfig('execution_requires_workspace','项目分组');
      if(d.steps.some(s=>s.target.engine==='antigravity'))invalidConfig('请选择已在 Antigravity 打开的项目分组。','项目分组');
      if(d.steps.some(s=>s.target.engine==='cursor'&&!s.target.sessionId))invalidConfig('请先选择已在 Cursor 打开的项目分组。','项目分组');
    }
    const unbound=d.steps.find(s=>s.target.engine==='grok-bot'&&!s.target.sessionId);
    if(unbound)invalidConfig('请先选择这个步骤使用的 Grok Bot Agent 会话。','Agent 会话',unbound.id);
    if(!state.requirement.trim())invalidConfig('先填写这次要完成的任务','这次要完成的任务');
    const taskTitle = compactTitle(state.taskTitle);
    if (!validTitle(taskTitle)) invalidConfig(titleError, '任务名称');
    const definition = await checkedDefinition(d, true);
    const listEngine = desktop ? localStorage.getItem('linger:client-engine') || 'cursor'
      : document.getElementById('engine-more')?.dataset.engine;
    if(!stillBound())throw Error('当前连接已变化，未启动工作流。');
    const input={definition,requirement:state.requirement,taskTitle:taskTitle||null,listEngine:listEngine||null};
    const key=JSON.stringify(input),pending=startRequests(scope);
    const storageKey=await startStorageKey(binding,key);
    if(!stillBound())throw Error('当前连接已变化，未启动工作流。');
    let requestId=pending.get(key)||readStartReceipt(storageKey);
    const retrying=Boolean(requestId);
    if(retrying&&state.catalog.startReceipts!==true){
      throw Error('上次启动未确认，当前电脑不支持安全重试。请先在运行记录中核对，不要重复启动。');
    }
    if(!requestId)requestId=newId();
    pending.set(key,requestId);
    saveStartReceipt(storageKey,requestId);
    // A dropped reply is not proof that start failed. Retry this exact
    // request, not another run; identical input can start again once confirmed.
    let run;
    const controller=desktop?null:new AbortController();
    const timer=controller?setTimeout(()=>controller.abort(),45_000):null;
    try{
      run=await api('start',{...input,requestId},{signal:controller?.signal});
    }catch(error){
      if(controller?.signal.aborted){
        throw Error('启动回执超时，原运行可能已创建。可用原配置重试核对；修改后启动会成为新请求。');
      }
      const reason=String(error?.message||error).replace(/^runtime_error:\s*/,'');
      // A rejection can disprove this attempt, not an earlier delivery
      // whose receipt we haven't seen. Preserve its key across all retries.
      if(!retrying&&((error?.status>=400&&error.status<500&&error.status!==408&&reason!=='workflow_start_request_conflict')
        ||['workflow_writer_busy:team','workflow_writer_busy:autonomy','autonomy_resource_busy'].includes(reason))){
        pending.delete(key);
        clearStartReceipt(storageKey,requestId);
      }
      throw error;
    }finally{
      if(timer!==null)clearTimeout(timer);
    }
    if(typeof run?.id!=='string'||!run.id)throw Error('工作流启动尚未确认，请重试核对。');
    pending.delete(key);
    clearStartReceipt(storageKey,requestId);
    if(!stillBound())return;
    state.taskTitle = '';
    state.mode = 'run';
    applyRunReceipt(run,run.id);
  },{action:'start'});}
  function applyRunReceipt(run,expectedId){
    if(!run?.id||run.id!==expectedId)throw Error('尚未确认操作结果，请先刷新运行记录核对。');
    const index=state.runs.findIndex(entry=>entry.id===run.id);
    // A completed control still confirms its own effect, but an overview
    // may already show a later change from another device.
    let latest=run;
    for(const known of [state.run,state.runs[index]]){
      if(known?.id===run.id&&known.revision>latest.revision)latest=known;
    }
    state.run=latest;
    if(index<0)state.runs=[latest,...state.runs];
    else state.runs=state.runs.map((entry,i)=>i===index?latest:entry);
    // A subsequent list read can fail independently of the confirmed mutation.
    void refresh(true,{background:true});
  }
  function answerIdentity(run){
    const attempt=[...(run.attempts||[])].reverse().find(a=>a.stepIndex===run.currentStep);
    return JSON.stringify([run.id,run.currentStep,attempt?.dispatchId||'',run.reason||'']);
  }
  function writeAnswer(run,key,text){
    if(text)answerDrafts.set(key,{runId:run.id,step:run.currentStep,text,submitted:answerDrafts.get(key)?.submitted||[]});
    else answerDrafts.delete(key);
    state.answer=text;
  }
  function pruneAnsweredDrafts(run){
    for(const [key,draft] of answerDrafts){
      if(draft.runId!==run.id)continue;
      if(draft.submitted.some(({revision,text})=>text===draft.text&&run.userAnswers?.[run.answerReceipts?.[revision]]===text)){
        answerDrafts.delete(key);
      }
    }
  }
  async function control(action,expectedQuestion=null){
    const r=state.run;if(!r){showError('请先选择运行记录');return;}
    if((action==='answer'||expectedQuestion!==null)&&(r.status!=='needs_input'||expectedQuestion!==answerIdentity(r))){showError('问题状态已经变化，未发送内容已保留，请先核对当前问题。');render();return;}
    const text=action==='answer'?(answerDrafts.get(expectedQuestion)?.text||''):null;
    if(action==='answer'&&!text.trim()){showError('先填写补充信息');return;}
    return busy(async()=>{
      const draft=action==='answer'&&answerDrafts.get(expectedQuestion);
      if(draft&&!draft.submitted.some(sent=>sent.revision===r.revision&&sent.text===text)){
        draft.submitted=[...draft.submitted.slice(-7),{revision:r.revision,text}];
      }
      let updated;
      try{
        updated=await sendWorkflowControl(r.id,r.revision,action,text);
      }catch(error){
        // The host may already have applied this mutation. Read its state,
        // but never automatically issue the control request again.
        if(error?.workflowDeadline)void refresh(true,{background:true});
        throw error;
      }
      if(action==='reconcile'&&updated?.id===r.id&&updated.revision===r.revision){
        throw Error('暂未找到可核对的投递回执。请查看原会话，确认状态后再试。');
      }
      applyRunReceipt(updated,r.id);
      if(action==='answer'&&answerDrafts.get(expectedQuestion)?.text===text)answerDrafts.delete(expectedQuestion);
    });
  }
  async function preview(step){
    clearError();const definition=clone(state.definition),requirement=state.requirement||'（本次任务）',inputs={};
    for(const id of step.inputs||[])inputs[id]='（运行时传入「'+(definition.steps.find(s=>s.id===id)?.name||id)+'」的确切产物）';
    const dialog=node('div','wf-reader'),content=node('div');dialog.setAttribute('role','dialog');dialog.setAttribute('aria-label','交接预览');dialog.append(node('h3','','交接预览：前序输出为占位内容'),button('关闭',()=>dismiss(dialog)),content);present(dialog);let request=0;
    async function load(){
      const ticket=++request;
      const finish=popupProgress(dialog,content,'正在生成预览，可随时关闭…');
      content.setAttribute('aria-busy','true');
      try{const result=await api('preview',{definition,requirement,stepId:step.id,inputs});if(dialog.isConnected&&ticket===request)content.replaceChildren(node('pre','',result.prompt));}
      catch(error){if(!dialog.isConnected||ticket!==request)return;const failure=node('p','wf-reason','预览失败：'+String(error?.message||error));failure.setAttribute('role','alert');content.replaceChildren(failure,button('重试',load));}
      finally{finish();if(dialog.isConnected&&ticket===request)content.setAttribute('aria-busy','false');}
    }
    await load();
  }
  async function copyText(text,opener){
    if(navigator.clipboard?.writeText){try{await navigator.clipboard.writeText(text);return true;}catch(_){}}
    const dialog=node('div','wf-reader');dialog.setAttribute('role','dialog');dialog.setAttribute('aria-label','复制结果');
    const input=node('textarea','wf-copy-text');input.value=text;input.readOnly=true;input.setAttribute('aria-label','结果正文，长按复制');
    dialog.append(node('h3','','长按正文复制'),button('关闭',()=>dismiss(dialog)),input);present(dialog,input,undefined,opener);input.select();
  }
  function copyButton(label,text){
    return pendingButton(label,async control=>{
      if(await copyText(text,control))window.lingerInteractions?.feedback(control,'success',{message:'内容已复制'});
    });
  }
  function showText(title,text){
    showReader(title,node('pre','',text));
  }
  function showReader(title,content){
    const dialog=node('div','wf-reader');
    dialog.setAttribute('role','dialog');
    dialog.setAttribute('aria-label',title);
    const heading=node('h3','',title),closeButton=button('关闭',()=>requestDismiss(dialog));
    if(!desktop&&state.mode==='run'){
      dialog.classList.add('wf-run-reader');
      closeButton.classList.add('wf-sheet-close');
      const header=node('header','wf-sheet-head');
      header.append(heading,closeButton);
      const scroll=node('div','wf-sheet-scroll');
      scroll.tabIndex=0;
      scroll.setAttribute('role','region');
      scroll.setAttribute('aria-label','正文');
      scroll.append(content);
      dialog.append(header,scroll);
      present(dialog,closeButton,header);
    }else{
      const header=node('header','wf-reader-heading');
      header.append(heading,closeButton);
      dialog.append(header,content);
      present(dialog,closeButton);
    }
  }
  async function importMessage(opener){
    const startedAt=popupSequence;
    const current=()=>opener.isConnected&&state.open&&startedAt===popupSequence&&!root.querySelector('.wf-reader,.wf-picker');
    let data;
    try{data=await window.__TAURI_INTERNALS__.invoke('get_state');}
    catch(error){if(!current())return;throw error;}
    if(!current())return;
    const session=(data.sessions||[]).find(s=>s.id===data.activeSessionId);
    const messages=(session?.messages||[]).filter(m=>m.body?.trim());
    if(!messages.length)throw Error('当前会话没有可导入的文字消息');
    const dialog=node('div','wf-reader');dialog.setAttribute('role','dialog');dialog.setAttribute('aria-label','选择当前会话消息');dialog.append(node('h3','','从当前会话导入任务'),button('取消',()=>dismiss(dialog)));
    messages.slice(-30).reverse().forEach(m=>dialog.append(button((m.role==='user'?'我：':'助手：')+m.body.slice(0,180),()=>{state.requirement=m.body;dismiss(dialog);render();},'wf-btn wf-message-choice')));present(dialog,undefined,undefined,opener);
  }
  function selectionRow(label,value,open,key) {
    const row=node('div','wf-field');
    const trigger=button('',open,'wf-btn');
    trigger.append(node('span','wf-sr-only',label+'：'),node('span','wf-property-value',value||'沿用默认'));
    trigger.dataset.wfFocus=key;trigger.setAttribute('aria-haspopup','dialog');
    row.append(node('span','wf-label',label),trigger);
    return row;
  }
  function transportField(target,role,cap,changed) {
    if(target.engine!=='chatgpt')return null;
    const fixed=role==='execute'?cap?.executionTransport:null;
    if(!fixed&&!target.sessionId)return transportPicker(target,changed);
    const transport=fixed||target.transport||sessionTransport(state.sessions.find(s=>s.id===target.sessionId));
    const row=node('div','wf-fixed-property');
    row.append(node('span','wf-label','运行通道'),node('span','',transport?transportLabel(transport):'沿用所选会话的固定通道'));
    return row;
  }
  function stepProperties(step,editingTemplate,changed) {
    const {target,role}=step,cap=workflowClients().find(c=>c.engine===target.engine);
    const definition=editingTemplate?state.definition:state.run?.definition,workspace=definition?.workspace;
    const box=node('div','wf-properties');
    if(editingTemplate)box.append(choice('职责',role,roles,v=>changeStepRole(step,v)));
    box.append(clientField(target,role,changed));
    if(cap?.sessionModels!==false)box.append(selectionRow('模型',stepModelLabel(target,workspace),()=>openStepModels(step,changed,workspace),'model'));
    const needsSession=!!cap?.requiresExistingSession;
    if(editingTemplate||needsSession) {
      const fixed=role==='execute'?cap?.executionTransport:null;
      const separateRole=role==='review'?'execute':role==='execute'?'review':null;
      const reserved=new Set(definition?.steps.filter(s=>s.id!==step.id&&s.role===separateRole)
        .map(s=>editingTemplate?s.target.sessionId:state.run.sessions?.[s.id]||s.target.sessionId));
      const sessions=(loaded=false)=>{
        const evidenceReview=role==='review'&&cap?.reviewAccess==='evidence';
        const cursorReview=evidenceReview&&target.engine==='cursor',chatgptReview=evidenceReview&&target.engine==='chatgpt';
        const rows=state.sessions.filter(s=>(s.engine?s.engine===target.engine:s.id.startsWith(target.engine+'-'))&&(!fixed||sessionTransport(s)===fixed))
          .map(s=>{
            if(reserved.has(s.id))return [s.id,s.title||s.id,true,'已用于「'+roleName(separateRole)+'」步骤'];
            const detail=cursorReview?'需为 Ask 模式':chatgptReview&&sessionTransport(s)==='silent'?'需为只读静默会话':null;
            return [s.id,s.title||s.id,false,detail,sessionTransport(s)];
          });
        if(!needsSession){
          const detail=cursorReview?'自动使用 Ask 模式':chatgptReview&&target.transport==='silent'?'以只读模式启动':null;
          return [['','新建专用会话',false,detail],...rows];
        }
        const hint=loaded&&!rows.length?'未找到 Agent，请先在电脑上打开并登录 Grok Bot':'选择已绑定的 Agent 会话';
        return [['',hint,true],...rows];
      };
      box.append(choice(needsSession?'Agent 会话':'会话',target.sessionId||'',sessions(),(id,_description,transport)=>{
        target.sessionId=id||null;
        if(target.engine==='chatgpt')setStepTransport(target,fixed||(id?transport:target.transport)||'desktop');
      },async menu=>{
        const received=await api('sessions',{engine:target.engine});
        if(!menu.isConnected)return [];
        state.sessions=received;
        return sessions(true);
      },'正在加载会话…',changed));
    }
    const transport=transportField(target,role,cap,changed);
    if(transport)box.append(transport);
    if(role==='review') {
      const row=node('div','wf-fixed-property');row.append(node('span','wf-label','评审方式'),node('span','',cap?.reviewAccess==='snapshot'?'只读快照':'代码差异和验证结果'));box.append(row);
    } else if(cap?.sessionModes) {
      box.append(selectionRow('模式',target.mode,()=>openStepModes(step,changed),'mode'));
    }
    return box;
  }
  function retarget(step){
    const run=state.run,revision=run.revision;
    const draft={...step,target:{...step.target,sessionId:step.target.engine==='grok-bot'?step.target.sessionId:null}};
    const dialog=node('div','wf-reader wf-retarget');dialog.setAttribute('role','dialog');dialog.setAttribute('aria-label','修改待执行步骤');
    const properties=node('div');
    function paint(){
      const focus=properties.contains(document.activeElement)?document.activeElement.dataset.wfFocus:null;
      properties.replaceChildren(stepProperties(draft,false,paint));
      if(focus)[...properties.querySelectorAll('button')].find(item=>item.dataset.wfFocus===focus)?.focus({preventScroll:true});
    }
    paint();dialog.append(node('h3','','修改待执行步骤：'+step.name),properties,
      field('步骤指令',draft.instruction,v=>draft.instruction=v,true),
      button('保存修改',()=>busy(async()=>{
        if(draft.target.engine==='grok-bot'&&!draft.target.sessionId)throw Error('请选择 Grok Bot Agent 会话。');
        const definition=await checkedDefinition({steps:[draft]});
        const request={runId:run.id,revision,stepId:step.id,target:definition.steps[0].target,instruction:draft.instruction};
        const expected={...run.definition,steps:run.definition.steps.map(item=>item.id===step.id?
          {...item,target:request.target,instruction:request.instruction}:item)};
        const current=()=>dialog.isConnected&&state.run?.id===run.id;
        let next;
        try{
          next=await boundedWorkflowRequest(
            signal=>api('retarget',request,{signal}),
            30000,'修改步骤的回执超时，结果尚未确认。请先核对最新运行。'
          );
        }catch(error){
          if(!current())return;
          next=await readWorkflowRun(run.id).catch(()=>null);
          if(!current())return;
          // A higher revision alone could be another client's edit. Only
          // reconcile the exact intended definition at the expected revision.
          if(next?.id!==run.id||next.revision!==revision+1||!Array.isArray(next.definition?.steps)||
              canonicalSavedTemplate(next.definition)!==canonicalSavedTemplate(expected))throw error;
        }
        if(!current())return;
        requireSavedTransports(definition,next.definition);applyRunReceipt(next,run.id);dismiss(dialog);
      },{action:'retarget',success:'步骤已更新'}),'wf-btn wf-primary'),button('取消',()=>dismiss(dialog)));
    present(dialog,properties.querySelector('button'));
  }
  function editStepName(card) {
    const rename=card.querySelector('.wf-rename');
    if(rename)rename.open=true;
    const input=card.querySelector('.wf-step-top input');
    input.focus({preventScroll:true});input.select();input.scrollIntoView({block:'nearest'});
  }
  function stepActions(d,step,index,card) {
    const dialog=node('div','wf-picker wf-step-actions');dialog.setAttribute('role','dialog');dialog.setAttribute('aria-label','步骤操作');
    const heading=node('h3','',step.name||'步骤操作');dialog.append(heading);
    if(!desktop)dialog.append(button('重命名',()=>{dismiss(dialog);editStepName(card);}));
    const shift=(offset,label)=>{
      const item=button(label,()=>{dismiss(dialog);move(index,index+offset);});
      item.setAttribute('aria-label',label+'步骤 '+step.name);item.disabled=index+offset<0||index+offset>=d.steps.length;dialog.append(item);
    };
    if(d.steps.length>1){shift(-1,'上移');shift(1,'下移');}
    dialog.append(button('移除步骤',()=>{
      if(!window.confirm('移除步骤「'+step.name+'」？后续对它的输入引用和返工目标也会移除。'))return;
      dismiss(dialog);
      if(selectedEditorStep===step.id)selectedEditorStep=null;
      d.steps.splice(index,1);normalizeSteps();render();
    },'wf-btn wf-danger'));
    if(desktop)dialog.append(button('取消',()=>dismiss(dialog)));
    present(dialog,dialog.querySelector('button:not(:disabled)'),heading);
  }
  function stepEditor(d,step,index) {
    const card=node('section','wf-step wf-editor-step');card.dataset.stepId=step.id;card.dataset.role=step.role;
    if(selectedEditorStep===step.id)card.dataset.wfSelected='';
    card.draggable=desktop;
    card.addEventListener('dragstart',e=>{
      if(state.busy||e.target.closest('input,textarea,button')){e.preventDefault();return;}
      e.dataTransfer.setData('text/linger-step',String(index));
    });
    card.addEventListener('dragover',e=>{if([...e.dataTransfer.types].includes('text/linger-step'))e.preventDefault();});
    card.addEventListener('drop',e=>{
      const raw=e.dataTransfer.getData('text/linger-step');if(!/^\d+$/.test(raw)||state.busy)return;
      e.preventDefault();const from=Number(raw);if(from<d.steps.length)move(from,index);
    });
    const top=node('div','wf-step-top'),caption=node('strong','',step.name);
    const title=field('步骤名称',step.name,value=>{
      step.name=value;caption.textContent=value;
      body.querySelectorAll('[data-flow-name]').forEach(label=>{
        if(label.dataset.flowName===step.id){label.textContent=value;label.closest('button')?.setAttribute('aria-label','编辑步骤 '+(index+1)+'：'+value);}
      });
    });
    if(desktop)top.append(node('span','wf-step-number',String(index+1)));
    const more=button('•••',()=>stepActions(d,step,index,card),'wf-btn wf-step-more');more.setAttribute('aria-label','步骤操作');more.setAttribute('aria-haspopup','dialog');
    if(desktop)top.append(title,more);
    else {
      const rename=node('details','wf-rename');
      rename.dataset.wfDisclosure='rename-'+step.id;
      const toggle=node('summary','wf-sr-only','编辑步骤名称');toggle.tabIndex=-1;rename.append(toggle,title);
      const input=title.querySelector('input');
      const finish=()=>{if(step.name.trim())rename.open=false;};
      input.addEventListener('blur',finish);
      input.addEventListener('keydown',e=>{if(!e.isComposing&&e.key==='Enter'){e.preventDefault();finish();more.focus();}});
      top.append(rename,more);
    }
    const properties=stepProperties(step,true,render);
    const instructions=node('details','wf-step-instructions');
    instructions.dataset.wfDisclosure='instructions-'+step.id;
    const task=field('这一步要做什么',step.instruction,value=>step.instruction=value,true);
    task.querySelector('.wf-label').classList.add('wf-sr-only');
    instructions.append(node('summary','','步骤指令'),task);
    properties.append(instructions);
    card.append(top,properties);
    const handoff=node('div','wf-handoff'),refs=node('div','wf-inputs');
    refs.append(node('span','wf-label','传入哪些步骤的结果'));
    if(index===0)refs.append(node('span','wf-first-input','本次任务'));
    d.steps.slice(0,index).forEach(previous=>{
      const label=node('label'),check=node('input');check.type='checkbox';check.checked=(step.inputs||[]).includes(previous.id);
      check.addEventListener('change',()=>{step.inputs=check.checked?[...new Set([...(step.inputs||[]),previous.id])]:(step.inputs||[]).filter(id=>id!==previous.id);});
      label.append(check,document.createTextNode(previous.name));refs.append(label);
    });
    handoff.append(refs);
    if(step.role==='review'){
      const repairSettings=node('div','wf-review-repair-settings'),controls=node('div','wf-review-repair-controls');
      const targets=[['','暂停并交给我处理'],...d.steps.slice(0,index).filter(s=>s.role==='execute').map(s=>[s.id,s.name])];
      const target=choice('需修改时返回',step.repairTarget||'',targets,value=>step.repairTarget=value||null);
      const rounds=field(repairRoundsLabel,String(repairRoundLimit(d,step)),value=>{step.maxReworks=value===''?'':Number(value);});
      const count=rounds.querySelector('input');count.type='number';count.min='0';count.max='10';count.step='1';count.required=true;
      const note=node('p','wf-sub','每退回执行步骤修复一次，算 1 轮。最后一次修复后还会评审。填 0，评审要求修改时就等你处理。');
      note.id='wf-repair-rounds-'+step.id;count.setAttribute('aria-describedby',note.id);
      controls.append(target,rounds);repairSettings.append(controls,note);handoff.append(repairSettings);
    }
    const confirm=node('label','wf-checkbox'),check=node('input');check.type='checkbox';check.checked=!!step.confirmAfter;
    check.addEventListener('change',()=>step.confirmAfter=check.checked);confirm.append(check,document.createTextNode('完成后等我确认'));
    const footer=node('div','wf-handoff-actions');footer.append(confirm,button('预览交接',()=>preview(step),'wf-btn wf-preview-link'));handoff.append(footer);card.append(handoff);
    if(desktop)return card;
    const fold=node('details','wf-step-fold');fold.dataset.wfDisclosure='step-'+step.id;fold.dataset.role=step.role;
    const summary=node('summary','wf-step-summary'),text=node('span','wf-step-caption');
    summary.dataset.wfFocus='step-disclosure:'+step.id;
    text.append(caption,node('small','',roleName(step.role)+' · '+engineName(step.target.engine)));summary.append(node('span','wf-step-number',String(index+1)),text);
    fold.append(summary,card);return fold;
  }
  function timeLimitsForm(limits){
    const timing=node('details','wf-time-limits');timing.dataset.wfDisclosure='time-limits';
    const title=node('summary'),rows=node('div','wf-row');
    title.dataset.wfFocus='time-limits';
    function caption(){
      const values=[];
      if(limits.stepTimeoutMs!=null)values.push('单步 '+limits.stepTimeoutMs/60000+' 分钟');
      if(limits.runTimeoutMs!=null)values.push('总计 '+limits.runTimeoutMs/60000+' 分钟');
      title.textContent='任务时限 · '+(values.length?values.join('，'):'不限时');
    }
    for(const [key,label] of [['stepTimeoutMs','单步时限（分钟）'],['runTimeoutMs','总时限（分钟）']]){
      const control=field(label,limits[key]==null?'':String(limits[key]/60000),value=>{
        if(value.trim())limits[key]=Number(value)*60000;else delete limits[key];
        if(limits.stepTimeoutMs!=null||limits.runTimeoutMs!=null)limits.customTimeouts=true;else delete limits.customTimeouts;
        caption();
      });
      const input=control.querySelector('input');input.type='number';input.min=String(1/60000);input.step='any';input.placeholder='不限时';
      rows.append(control);
    }
    caption();timing.append(title,rows);return timing;
  }
  function editor(){
    const d=state.definition;if(!d){body.append(node('p','wf-empty','选择已有模板，或点击「新建模板」。'));return;}
    const heading=node('div','wf-heading'),title=node('h2','',d.name);heading.append(title);
    const actions=desktop?heading:node('footer','wf-editor-actions');
    const extras=desktop?heading:node('div');if(!desktop){const more=button('•••',()=>{const sheet=node('div','wf-reader wf-action-sheet');sheet.setAttribute('role','dialog');sheet.setAttribute('aria-label','模板操作');const items=[...extras.children],title=node('h3','','模板操作');sheet.append(title,...items);present(sheet,items[0],title);const originalClose=sheet._wfClose;sheet._wfClose=restore=>{extras.append(...items);originalClose(restore);};},'wf-btn wf-more');more.setAttribute('aria-label','模板操作');heading.append(more);}
    actions.append(button('保存模板',save),button('开始运行',start,'wf-btn wf-primary wf-start'));
    extras.append(button('复制',()=>{
      const sheet=root.querySelector('.wf-action-sheet');if(sheet)dismiss(sheet);
      const copy=clone(d);copy.id=newId();copy.revision=0;copy.name+=' 副本';setDefinition(copy);render();
    }));
    if(d.revision)extras.append(button('删除模板',()=>{
      const sheet=root.querySelector('.wf-action-sheet');
      if(!window.confirm('删除模板「'+d.name+'」？已有运行记录仍会保留。')){
        if(sheet)dismiss(sheet);
        return;
      }
      return busy(async()=>{
        try{
          await boundedWorkflowRequest(
            signal=>api('delete',{id:d.id,revision:d.revision},{signal}),
            30000,'删除回执超时，结果尚未确认。请先核对模板列表。'
          );
        }catch(error){
          // A read can confirm the requested outcome without retrying a write.
          let latest;
          try{
            latest=await boundedWorkflowRequest(
              signal=>api('list',undefined,{signal}),
              15000,'暂时无法核对模板删除结果，请先刷新模板列表。'
            );
          }catch(readError){throw readError?.workflowDeadline?readError:error;}
          if(!Array.isArray(latest)||latest.some(template=>template.id===d.id))throw error;
          state.templates=latest;
        }
        state.templates=state.templates.filter(template=>template.id!==d.id);
        if(state.templates.length)setDefinition(state.templates[0]);
        else{
          state.definition=null;
          state.invalidVerification=null;
          draftBaseline='';
        }
        if(!desktop)state.phoneScreen='list';
        if(sheet)dismiss(sheet,false);
        // Fence older overview reads, but don't turn a confirmed deletion into
        // an error or leave its controls locked if the subsequent read fails.
        void refresh(false).catch(()=>{});
      },{success:'模板已删除'});
    },'wf-btn wf-danger'));
    body.append(heading);
    const brief=node('section','wf-brief'),briefHeader=node('div','wf-brief-header');
    briefHeader.append(node('div','wf-brief-caption','这次运行'));
    if(desktop)briefHeader.append(pendingButton('从当前会话导入消息',importMessage,'wf-btn wf-import'));
    const titleField = field('任务名称', state.taskTitle, value => { state.taskTitle = value; });
    const titleInput = titleField.querySelector('input');
    titleInput.name = 'taskTitle';
    const updateSuggestion = () => { titleInput.placeholder = suggestTaskTitle(state.requirement) || '根据任务内容生成'; };
    updateSuggestion();
    const requirement = field('这次要完成的任务', state.requirement, value => {
      state.requirement = value;
      updateSuggestion();
    }, true);
    brief.append(briefHeader, requirement, titleField);
    brief.querySelector('textarea').placeholder='描述目标、需要交付的内容和完成标准…';
    body.append(brief);
    {
      if(desktop&&state.catalog?.capabilities?.some(c=>!c.liveValidated))body.append(node('p','wf-sub','预览功能：默认跨客户端链路尚未完成真实闭环验收。'));
      const settings=node('details','wf-settings'),settingsTitle=node('summary','','模板设置');
      settings.dataset.wfDisclosure='settings';settingsTitle.dataset.wfFocus='template-settings';settings.append(settingsTitle);
      const basics=node('div','wf-basics'),nameField=field('工作流名称',d.name,v=>{d.name=v;title.textContent=v;});
      nameField.querySelector('input').name='workflowName';
      const workspaceField=projectGroupField(d);
      if(desktop)basics.append(nameField,workspaceField);else{brief.append(workspaceField);settings.append(nameField);}body.append(basics);
      if(d.workspace&&d.steps.some(step=>step.role==='execute'))(desktop?basics:brief).append(developmentBranchField(d));
      settings.append(timeLimitsForm(d.limits));body.append(settings);
      const sequence=node('section','wf-sequence'),sequenceTitle=node('div','wf-sequence-title');sequenceTitle.append(node('h3','','步骤与交接'),node('span','wf-sub',d.steps.length+' 个步骤 · 按顺序执行'));sequence.append(sequenceTitle,flowStrip(d,true));body.append(sequence);
      d.steps.forEach((step,index)=>body.append(stepEditor(d,step,index)));
      const add=button('＋ 添加步骤',addStep);add.disabled=d.steps.length>=64;body.append(add);if(add.disabled)body.append(node('p','wf-sub','已达到 64 个步骤的上限'));
      const advanced=node('details','wf-advanced'),advancedTitle=node('summary','','运行配置与验证');
      advanced.dataset.wfDisclosure='advanced';advancedTitle.dataset.wfFocus='advanced-settings';
      advanced.append(advancedTitle,field('额外纳入审查快照的文件（项目内相对路径，每行一个）',(d.runtimeFiles||[]).join('\n'),v=>d.runtimeFiles=v.split('\n').map(s=>s.trim()).filter(Boolean),true),field('验证命令（JSON 数组；留空自动识别测试）',state.invalidVerification??(d.verificationCommands?.length?JSON.stringify(d.verificationCommands):''),v=>{try{const commands=v.trim()?JSON.parse(v):[];if(!Array.isArray(commands)||commands.some(c=>!Array.isArray(c)||!c.length||!c[0].trim()||c.some(a=>typeof a!=='string')))throw Error();d.verificationCommands=commands;state.invalidVerification=null;clearError();}catch(_){state.invalidVerification=v;showError('验证命令需要填写 JSON，例如 [["cargo","test"]]');}},true));body.append(advanced);
    }
    if(!desktop)root.querySelector('.wf-panel').append(actions);
  }
  function locateRunStep(){
    const progress=body.querySelector('.wf-run-steps'),row=progress?.querySelector('[aria-current="step"]');
    if(!row)return;
    progress.open=true;
    row.focus({preventScroll:true});
    row.scrollIntoView({block:'center',behavior:reduceMotion()?'instant':'smooth'});
  }

  function runOverview(run,rows,phase,terminal){
    const overview=node('section','wf-run-overview'),head=node('div','wf-run-title');
    const phaseLabel=(run.reviewFollowupClosed?'已结束跟进':manualReviewLabels[run.reason])||(phase==='queued'
      ?run.manualReview?.snapshotPending?'准备复审证据':'等待投递'
      :names[phase]||phase);
    const badge=node('span','wf-status'),glyph=node('span','wf-run-glyph');
    glyph.setAttribute('aria-hidden','true');
    const stateLabel=node('span','wf-run-state',phaseLabel);
    stateLabel.dataset.label=phaseLabel;
    badge.append(glyph,stateLabel);
    head.append(badge,node('span','wf-run-name',run.definition.name));
    overview.append(head);

    const current=rows.find(row=>row.current);
    const finished=rows.length>0&&(run.status==='succeeded'||run.currentStep===rows.length&&run.status==='paused');
    const stage=node('div','wf-run-stage');
    const stepNumber=current?(terminal?'执行至第 ':'第 ')+(run.currentStep+1)+' 步，共 '+rows.length+' 步':'共 '+rows.length+' 步';
    const position=node('div','wf-run-position',stepNumber);
    if(current?.attempt?.ordinal>1)position.append(node('span','wf-run-attempt','第 '+current.attempt.ordinal+' 次尝试'));
    const stageName=current?.step.name||(finished?'全部步骤已完成':rows.length?'暂无当前步骤':'暂无步骤');
    const heading=node('h2','wf-run-stage-name',stageName);
    heading.id='wf-current-stage';
    overview.setAttribute('aria-labelledby',heading.id);
    stage.append(position,heading);
    overview.append(stage);

    if(rows.length){
      const track=node('div','wf-run-track');
      track.setAttribute('aria-hidden','true');
      track.classList.toggle('is-dense',rows.length>16);
      for(const {status,current} of rows){
        const segment=node('span',current?'on':'');
        segment.dataset.status=status;
        track.append(segment);
      }
      overview.append(track);
    }

    const foot=node('div','wf-run-stage-foot'),hint=node('div','wf-run-hint');
    const next=rows[run.currentStep+1];
    if(run.status==='paused'){
      const detail=finished?'继续后结束本次运行':current?.status==='running'?'当前步骤仍在执行':current?.status==='dispatching'?'当前步骤仍在投递':'后续投递已暂停';
      hint.append(node('span','',detail));
    }else if(next&&current&&run.status==='running'){
      hint.append(node('span','wf-run-hint-label','下一步'),node('strong','',next.step.name));
    }else if(current&&run.status==='running'){
      hint.append(node('span','wf-run-hint-label','执行端'),node('strong','',engineName(current.step.target.engine)));
    }
    foot.append(hint,node('span','wf-run-last-state','上次状态为'+phaseLabel));
    if(current){
      const locate=button('定位步骤',locateRunStep,'wf-btn wf-run-locate');
      locate.setAttribute('aria-label','定位到步骤「'+current.step.name+'」');
      locate.dataset.wfFocus='locate-run-step';
      foot.append(locate);
    }
    overview.append(foot);
    return overview;
  }

  function sessionLinkStates(ids) {
    return desktop
      ? window.__TAURI_INTERNALS__.invoke('session_link_states', {ids})
      : window.lingerMobileApi('/api/sessions/links', {ids}, {background:true});
  }

  async function restoreWorkflowSession(id) {
    const restored=desktop
      ? await window.__TAURI_INTERNALS__.invoke('restore_deleted_session_exact',{id})
      : await window.lingerMobileApi('/api/sessions/restore',{sessionId:id},{showNetworkProgress:false});
    if(restored===false||restored?.restored===false)throw Error('暂时无法恢复关联会话。');
  }

  function refreshSessionLinks(section,{fresh=false}={}) {
    if(!section?.isConnected)return Promise.resolve(false);
    const pending=section._wfLinksRead;
    if(pending)return fresh?pending.then(()=>refreshSessionLinks(section)):pending;
    const request=readSessionLinks(section).finally(()=>{
      if(section._wfLinksRead===request)delete section._wfLinksRead;
    });
    return section._wfLinksRead=request;
  }

  async function readSessionLinks(section) {
    const rows = [...section.querySelectorAll('[data-workflow-session]')];
    const ids = [...new Set(rows.map(row => row.dataset.workflowSession))];
    if (!ids.length) return false;
    try {
      const links = await sessionLinkStates(ids);
      if (!links || !section.isConnected) return false;
      for (const row of rows) {
        const id = row.dataset.workflowSession, link = links[id];
        const status = link?.status || 'missing';
        if (row.dataset.status === status && row.dataset.target === (link?.id || '')) continue;
        row.dataset.status = status;
        row.dataset.target = link?.id || '';
        const target = row.querySelector('.sl-link-control');
        const returnFocus=target.contains(document.activeElement);
        const text = status === 'active' ? '打开会话' : status === 'trash' ? '原会话在回收站' : '原会话已删除或不可用';
        if (status === 'active') {
          target.replaceChildren(button(text, () => window.lingerOpenListSession?.(link.id), 'wf-btn'));
        } else if (status === 'trash') {
          const restore = pendingButton('恢复会话', async () => {
            let failed=false;
            try{await restoreWorkflowSession(link.id);}
            catch{failed=true;}
            // A failed acknowledgement may still mean the host committed the restore.
            const refreshed=await refreshSessionLinks(section,{fresh:true});
            if(!section.isConnected||!section.open)return;
            if(refreshed&&row.dataset.status==='active')return;
            if(!refreshed)throw Error('暂时无法核对恢复结果，请先刷新关联会话再重试。');
            throw Error(failed?'暂时无法恢复关联会话，请重试。':'恢复尚未确认，请稍后再核对。');
          });
          target.replaceChildren(node('span','wf-sub',text), restore);
        } else target.replaceChildren(node('span','wf-sub',text));
        if(returnFocus)(target.querySelector('button')||section.querySelector('summary'))?.focus({preventScroll:true});
      }
      return true;
    } catch {
      if (section.isConnected) {
        for (const row of rows) if (!row.dataset.status) {
          const target=row.querySelector('.sl-link-control');
          target.setAttribute('role','status');
          target.textContent = '暂时无法核对会话';
        }
      }
      return false;
    }
  }

  function runSessionLinks(run, rows) {
    const details = node('details', 'sl-run-links');
    details.dataset.wfDisclosure = 'run-sessions';
    details.append(node('summary', '', '关联会话'));
    const links = new Map();
    const add = (id, label) => {
      if (!id) return;
      if (!links.has(id)) links.set(id, new Set());
      links.get(id).add(label);
    };
    for (const {step} of rows) add(run.sessions?.[step.id], step.name);
    for (const attempt of run.attempts || []) {
      const step = rows[attempt.stepIndex]?.step;
      if (!step || attempt.sessionId === run.sessions?.[step.id]) continue;
      add(attempt.sessionId, attempt.ordinal ? `${step.name} · 第 ${attempt.ordinal} 次尝试` : step.name);
    }
    for (const [id, labels] of links) {
      const row = node('div', 'sl-link-row');
      row.dataset.workflowSession = id;
      row.append(node('span', '', [...labels].join('、')), node('span', 'sl-link-control', '正在核对会话…'));
      details.append(row);
    }
    details.addEventListener('toggle', () => { if (details.open) refreshSessionLinks(details); });
    return details.childElementCount > 1 ? details : null;
  }

  function syncRunSignal(view){
    let announcement='';
    if(view){
      const title = view.querySelector('.wf-run-task-name');
      const taskTitle = runTaskTitle(state.run);
      if (title && title.textContent !== taskTitle) title.textContent = taskTitle;
      const label=view.querySelector('.wf-run-state');
      const stale=!view.hasAttribute('data-terminal')&&(runSyncLost||!state.runs.some(run=>run.id===state.run.id));
      view.toggleAttribute('data-sync-lost',stale);
      const text=stale?'同步中断':label.dataset.label;
      if(label.textContent!==text)label.textContent=text;
      const position=Array.from(view.querySelector('.wf-run-position').childNodes,part=>part.textContent).join('，');
      announcement=[text,position,view.querySelector('.wf-run-stage-name').textContent].join('，');
    }
    if(runAnnouncement.textContent!==announcement)runAnnouncement.textContent=announcement;
  }

  function runTimeline(run,rows,previousView){
    const timeline=node('ol','wf-timeline wf-run-timeline');
    timeline.setAttribute('role','list');
    const artifacts=runArtifactsByStep(run);
    const repairs=new Map(),executions=new Map();
    for(const step of run.definition.steps){
      const count=run.reworks?.[step.id];
      if(step.role==='review'&&step.repairTarget&&count)
        repairs.set(step.repairTarget,(repairs.get(step.repairTarget)||0)+count);
    }
    for(const attempt of run.attempts||[]){
      if(!attempt.formatCorrections&&(attempt.startedAt!=null||attempt.turnId||attempt.status==='succeeded'))
        executions.set(attempt.stepIndex,(executions.get(attempt.stepIndex)||0)+1);
    }
    const cached=new Map(Array.from(previousView?.querySelectorAll('[data-wf-artifact]')||[],n=>[n.dataset.wfArtifact,n]));
    let initialResult;
    rows.forEach(({step,attempt,status,current},index)=>{
      const item=node('li',current?'on':'');
      item.dataset.status=status;
      const records=artifacts.get(step.id)||[];
      artifacts.delete(step.id);
      const detail=records.length||attempt?.prompt ? node('details','wf-run-step-detail') : null;
      const heading=node(detail?'summary':'div','wf-run-step-heading');
      const focus=detail?heading:item;
      focus.dataset.wfFocus='run-step:'+step.id;
      if(!detail)item.tabIndex=-1;
      if(current)focus.setAttribute('aria-current','step');
      const marker=node('span','wf-run-node',String(index+1).padStart(2,'0'));
      marker.setAttribute('aria-hidden','true');
      const copy=node('span','wf-run-step-copy'),meta=node('span','wf-run-step-meta');
      const engine=step.target.engine,client=node('span','wf-run-step-client');
      client.append(clientMark(engine),node('span','',engineName(engine)));
      meta.append(client);
      const repairCount=repairs.get(step.id);
      if(repairCount){
        meta.append(node('span','wf-run-step-ordinal','执行 '+(executions.get(index)||0)+' 次 · 评审返工 '+repairCount+' 次'));
      }else if(attempt?.ordinal)meta.append(node('span','wf-run-step-ordinal',(status==='rerun'?'上次为第 ':'第 ')+attempt.ordinal+' 次尝试'));
      copy.append(node('strong','',step.name),meta);
      heading.append(marker,copy,node('span','wf-run-step-status',names[status]||status));
      if(detail){
        detail.dataset.wfDisclosure=focus.dataset.wfFocus;
        const panel=stepResultPanel(detail,step,attempt,status,records,cached);
        heading.addEventListener('click',()=>{
          if(!detail.open&&!reduceMotion())requestAnimationFrame(()=>{
            if(detail.isConnected&&detail.open)panel.animate(
              [{opacity:.78,transform:'translateY(-3px)'},{opacity:1,transform:'none'}],
              {duration:150,easing:'cubic-bezier(.2,.7,.2,1)'});
          });
        });
        detail.append(heading,panel);
        item.append(detail);
        if(run.status==='failed'&&current&&records.some(record=>record.label==='本次反馈'))initialResult=detail;
        if(['succeeded','stopped'].includes(run.status)&&records.some(record=>record.label==='当前结果'))initialResult=detail;
      }else item.append(heading);
      if(desktop&&!run.manualReview&&run.status==='paused'&&index>=run.currentStep&&!(current&&attempt&&attempt.status!=='queued')){
        const edit=button('修改待执行步骤',()=>retarget(step),'wf-btn wf-run-retarget');
        edit.dataset.wfFocus='run-retarget:'+step.id;
        item.append(edit);
      }
      timeline.append(item);
    });
    const progress=node('details','wf-run-steps');
    progress.dataset.wfDisclosure='run-steps';
    progress.dataset.wfDefaultOpen=String(desktop||rows.length<=4&&run.status!=='needs_input');
    if(initialResult&&progress.dataset.wfDefaultOpen==='true')initialResult.dataset.wfDefaultOpen='true';
    const summary=node('summary');
    summary.dataset.wfFocus='run-steps';
    const done=rows.filter(row=>row.status==='succeeded').length;
    const total=node('span','wf-run-step-total');
    total.append('已完成 ',node('b','',done+' / '+rows.length));
    summary.append(node('span','wf-run-steps-title','步骤与结果'),total);
    progress.append(summary,timeline);
    if(artifacts.size){
      const unlinked=[...artifacts.values()].flat();
      progress.append(artifactHistory(unlinked,'unlinked-artifacts','未关联步骤的结果',cached,true));
    }
    return progress;
  }

  function runTaskText(run){
    return run.requirement?.trim() ? run.requirement : '未记录任务内容';
  }

  function renameRun(run) {
    const dialog = node('div', 'wf-reader wf-rename-run');
    dialog.setAttribute('role', 'dialog');
    dialog.setAttribute('aria-label', '重命名任务');
    const heading = node('header', 'wf-reader-heading');
    const cancel = button('取消', () => requestDismiss(dialog));
    heading.append(node('h3', '', '重命名任务'), cancel);
    const form = node('form');
    let expectedTitle = runTaskTitle(run);
    let pending = false;
    const status = node('p', 'wf-rename-status');
    status.setAttribute('role', 'status');
    const nameField = field('任务名称', expectedTitle, () => { status.textContent = ''; });
    const input = nameField.querySelector('input');
    const save = node('button', 'wf-btn wf-primary', '保存');
    save.type = 'submit';
    form.append(nameField, status, save);
    dialog.append(heading, form);
    dialog._wfDismiss = () => { if (!pending) dismiss(dialog); };
    dialog.tabIndex=-1;
    dialog.addEventListener('keydown',event=>{
      if(pending&&event.key==='Tab'&&!event.isComposing)event.preventDefault();
    });

    form.addEventListener('submit', async event => {
      event.preventDefault();
      if (pending) return;
      const title = compactTitle(input.value);
      if (!title || !validTitle(title)) {
        status.textContent = titleError;
        input.setAttribute('aria-invalid', 'true');
        input.focus();
        return;
      }
      pending=true;
      dialog.focus({preventScroll:true});
      input.disabled=save.disabled=cancel.disabled=true;
      const finish = buttonProgress(save);
      const current=()=>dialog.isConnected&&state.run?.id===run.id;
      try {
        let updated;
        try{
          updated=await boundedWorkflowRequest(
            signal=>api('rename_run',{runId:run.id,expectedTitle,title},{signal}),
            30000,'改名回执超时，结果尚未确认。'
          );
        }catch(error){
          if(!current())return;
          const latest=await readWorkflowRun(run.id).catch(()=>null);
          if(!current())return;
          if(latest?.id===run.id&&runTaskTitle(latest)===title){
            // The write committed; only its acknowledgement was lost.
            updated=latest;
          }else{
            if(String(error?.message||error)==='workflow_task_title_conflict'){
              if(latest?.id===run.id){
                expectedTitle=runTaskTitle(latest);
                status.textContent='当前名称是「'+expectedTitle+'」。再次保存会应用你的输入。';
              }else status.textContent='任务名已更新，请重新打开后再改名。';
            }else status.textContent='暂时无法确认任务名称是否已保存，请重试。';
            return;
          }
        }
        if(!current())return;
        state.run={...state.run,taskTitle:updated.taskTitle};
        state.runs=state.runs.map(row=>row.id===run.id?{...row,taskTitle:updated.taskTitle}:row);
        // Renames do not change the execution revision. Fence any older
        // overview poll before showing the acknowledged title.
        void refresh(true,{background:true});
        dismiss(dialog);
        render(true);
        window.lingerInteractions?.announce('任务名称已更新');
      } finally {
        finish();
        pending = input.disabled = save.disabled = cancel.disabled = false;
        if (dialog.isConnected) input.focus({ preventScroll: true });
      }
    });
    present(dialog, input);
    input.select();
  }

  function runTaskSummary(run){
    const task=runTaskText(run),section=node('section','wf-task-summary');
    const identity = node('header', 'wf-run-identity');
    const rename = button('重命名', () => renameRun(state.run), 'wf-btn wf-run-link');
    rename.setAttribute('aria-label', '重命名任务');
    rename.setAttribute('aria-haspopup', 'dialog');
    rename.dataset.wfFocus = 'rename-run';
    identity.append(node('h2', 'wf-run-task-name', runTaskTitle(run)), rename);
    const full=button('查看全文',()=>showReader('本次任务',node('p','wf-task-full',task)),'wf-btn wf-run-link');
    full.dataset.wfFocus='read-run-task';
    full.setAttribute('aria-haspopup','dialog');
    full.setAttribute('aria-label','查看本次任务全文');
    full.hidden=true;
    section.append(identity,node('span','wf-task-label','本次任务'),node('p','wf-task-preview',task.trim()),full);
    return section;
  }
  function syncTaskPreview(){
    const preview=body?.querySelector('.wf-task-preview');
    if(preview?.clientHeight)preview.nextElementSibling.hidden=preview.scrollHeight<=preview.clientHeight+1;
  }

  function runExportButton(run){
    const generation=openGeneration,scope=startScope(),binding=startBinding(scope);
    const key=JSON.stringify([generation,run.id]);
    const current=()=>state.open&&openGeneration===generation&&state.mode==='run'
      &&(desktop||state.phoneScreen==='detail')&&state.run?.id===run.id
      &&startScope()===scope&&startBinding(scope)===binding;
    const activeControl=()=>body.querySelector('[data-wf-focus="export-run"]');
    const showPending=(target,pending)=>{
      if(!target)return;
      if(pending)target.setAttribute('aria-disabled','true');
      else target.removeAttribute('aria-disabled');
      target.setAttribute('aria-busy',String(pending));
      window.lingerInteractions?.busy(target,pending);
    };
    const control=button('导出记录',async()=>{
      if(!current()||pendingRunExports.has(key))return;
      pendingRunExports.add(key);
      showPending(control,true);
      clearError();
      let exported=false;
      try{
        const value=await boundedWorkflowRequest(
          signal=>api('export',{runId:run.id},{signal}),
          30000,'导出超时，未下载文件。请重试。'
        );
        if(!current())return;
        if(value?.run?.id!==run.id)throw Error('导出的记录与当前运行不匹配，未下载。');
        const link=node('a');
        link.href=URL.createObjectURL(new Blob([JSON.stringify(value,null,2)],{type:'application/json'}));
        link.download=run.id+'.json';
        link.click();
        setTimeout(()=>URL.revokeObjectURL(link.href),1000);
        exported=true;
      }catch(error){
        if(current())throw error;
      }finally{
        pendingRunExports.delete(key);
        showPending(control,false);
        if(current()){
          const target=activeControl();
          showPending(target,false);
          if(exported)window.lingerInteractions?.receipt?.(target,'已导出','导出文件已生成');
        }
      }
    },desktop?'wf-btn':'wf-btn wf-run-link wf-run-export');
    control.dataset.wfFocus='export-run';
    if(pendingRunExports.has(key))showPending(control,true);
    return control;
  }

  function phoneRunInfo(run,exportButton){
    if(!run.runWorkspace)return exportButton;
    const info=node('section','wf-run-info'),head=node('header');
    head.append(node('h3','','运行信息'),exportButton);
    const facts=node('dl','wf-run-facts');
    const entries=[['开发分支',run.definition.branch],['运行目录',run.runWorkspace]];
    for(const [label,value] of entries){
      if(!value)continue;
      const row=node('div');
      row.append(node('dt','',label),node('dd','',value));
      facts.append(row);
    }
    info.append(head,facts);
    return info;
  }

  function reviewFindingFacts(finding){
    const facts=node('dl','wf-review-facts');
    const location=finding.file+(finding.line?' · 第 '+finding.line+' 行':'');
    const fields=[['代码位置',location,false],['影响',finding.impact,true],['问题说明',finding.description,true],['修改建议',finding.suggestion,true]];
    for(const [label,value,markdown] of fields){
      if(!value)continue;
      const fact=node('div'),description=node('dd');
      if(markdown)description.append(markdownView(value));
      else description.textContent=value;
      fact.append(node('dt','',label),description);
      facts.append(fact);
    }
    return facts;
  }

  function reviewRepairPanel(run,expired){
    const panel=node('section','wf-run-answer');
    panel.setAttribute('aria-label','评审返工');
    panel.append(node('strong','','评审要求修改'));
    const step=run.definition.steps[run.currentStep];
    const review=(run.artifacts||[]).find(a=>a.id===run.lastReview&&a.stepId===step?.id);
    const result=artifactResult(review)?.result;
    if(Array.isArray(result?.review?.findings)){
      const findings=result.review.findings;
      const summary=String(result.summary||'');
      const short=Array.from(summary);
      const brief=markdownView(short.length>200?short.slice(0,200).join('')+'…':summary);
      brief.classList.add('wf-sub');
      panel.append(brief);
      const counts=['P0','P1','P2','P3'].map(severity=>[severity,findings.filter(f=>f.severity===severity).length])
        .filter(([,count])=>count).map(([severity,count])=>severity+' × '+count);
      const title=findings.length?'本次评审待处理问题':'本次评审意见';
      const detail=button(findings.length?'查看 '+findings.length+' 项待处理问题':'查看本次评审意见',()=>{
        const content=node('div'),list=node('ol','wf-review-reader-findings');
        for(const finding of findings){
          const item=node('li');
          item.append(node('strong','',finding.severity),reviewFindingFacts(finding));
          list.append(item);
        }
        content.append(markdownView(summary),list);
        showReader(title,content);
      });
      const facts=node('div','wf-row');
      facts.append(detail);
      if(counts.length)facts.append(node('span','wf-sub',counts.join(' · ')));
      panel.append(facts);
    }
    const targets=run.definition.steps.slice(0,run.currentStep).filter(s=>s.role==='execute'&&Object.hasOwn(run.outputs||{},s.id));
    const limit=repairRoundLimit(run.definition,step);
    if(expired||!targets.length||(run.reworks?.[step.id]||0)>=limit){
      const reason=expired?'已超过总运行时限。':!targets.length?'没有可接收返工的已执行代码步骤。':'这一步的修复轮数已用完。';
      panel.append(node('p','wf-sub',reason+'可查看评审意见后停止并接管。'));
      return panel;
    }
    const key=answerIdentity(run);
    const selected=targets.length===1?targets[0]:targets.find(s=>repairChoice?.key===key&&repairChoice.id===s.id);
    if(targets.length>1){
      panel.append(choice('返工步骤',selected?.id||'',targets.map(s=>[s.id,s.name]),id=>{repairChoice={key,id};}));
    }else{
      panel.append(node('p','wf-sub','返工步骤 · '+selected.name));
    }
    panel.append(node('p','wf-sub','后续评审意见也会返回这个步骤。返工继续使用本次开发分支，在现有改动上修复并重新评审。'));
    const submit=button('开始返工',()=>busy(async()=>{
      if(!selected||state.run?.id!==run.id||state.run.revision!==run.revision)throw Error('workflow_revision_conflict');
      const updated=await api('control',{runId:run.id,revision:run.revision,action:'assign_repair_target',text:selected.id});
      applyRunReceipt(updated,run.id);
      repairChoice=null;
    }),'wf-btn wf-primary');
    submit.dataset.wfFocus='start-review-repair';
    submit.disabled=!selected;
    panel.append(submit);
    return panel;
  }

  const verificationStatuses={passed:'已通过',failed:'未通过',not_run:'未运行',mismatch:'快照不匹配',unlinked:'未关联'};
  const manualAcceptanceStatuses={not_run:'待验收',pending:'待验收',partial:'部分已验收',passed:'已通过',failed:'未通过'};
  const executorReportErrors={
    executor_report_invalid:'记录格式无效',
    executor_report_dispatch_mismatch:'记录属于其他执行尝试',
    executor_report_tree_mismatch:'记录对应的文件内容与评审快照不一致',
    executor_report_unsafe_path:'记录文件路径不符合读取要求',
    executor_report_too_large:'记录文件超过大小限制',
    executor_report_archive_failed:'保存记录原件失败'
  };
  function verificationLabel(status){
    return Object.hasOwn(verificationStatuses,status)?verificationStatuses[status]:'暂无记录';
  }
  function verificationStatus(status){
    const label=node('span','wf-verification-status',verificationLabel(status));
    label.dataset.status=status||'unknown';
    return label;
  }
  function verificationCode(text,language){
    const block=node('div','wf-markdown linger-artifact-markdown');
    const pre=node('pre');
    pre.append(node('code','language-'+language,text));
    block.append(pre);
    return block;
  }
  function verificationDetails(summary,render){
    const details=node('details');
    details.append(summary);
    renderWhenOpened(details,()=>details.append(render()));
    return details;
  }
  function verificationCommand(command,index){
    const args=Array.isArray(command.argv)?command.argv:[];
    const invocation=args.map(arg=>!arg||/[\s"]/.test(arg)?JSON.stringify(arg):arg).join(' ');
    const summary=node('summary');
    summary.append(node('span','',command.name||invocation||'命令 '+(index+1)),' · ',verificationStatus(command.status));
    return verificationDetails(summary,()=>{
      const content=node('div','wf-verification-command-body'),facts=[];
      if(invocation)content.append(verificationCode(invocation,'text'));
      if(command.exitCode!=null)facts.push('退出码 '+command.exitCode);
      else if(Object.hasOwn(command,'exitCode'))facts.push('未取得退出码');
      if(Number.isFinite(command.durationMs))facts.push('耗时 '+command.durationMs+' ms');
      if(command.interrupted)facts.push('已中断');
      if(facts.length)content.append(node('p','wf-sub',facts.join(' · ')));
      if(command.error)content.append(node('p','wf-sub','错误：'+command.error));
      for(const [label,text,truncated] of [['标准输出',command.stdout,command.stdoutTruncated],['标准错误',command.stderr,command.stderrTruncated]]){
        if(!text&&!truncated)continue;
        content.append(node('h5','',label+(truncated?'（已截断）':'')));
        if(text)content.append(verificationCode(text,'text'));
      }
      return content;
    });
  }
  function verificationSection(title,record,status){
    const section=node('section','wf-verification-source'),heading=node('header');
    heading.append(node('h4','',title),verificationStatus(status));
    section.append(heading);
    if(status==='mismatch'&&record?.snapshotId)section.append(node('p','wf-sub','记录快照 '+record.snapshotId));
    if(Array.isArray(record?.commands)&&record.commands.length){
      const commands=record.commands.filter(Boolean);
      if(status==='mismatch'){
        section.append(verificationDetails(node('summary','','该快照的命令记录'),()=>{
          const list=node('div');
          list.append(...commands.map(verificationCommand));
          return list;
        }));
      }else section.append(...commands.map(verificationCommand));
    }
    return section;
  }

  function appendRunVerification(target,run,showSummary=true){
    const {executorReport,executorReportError,...hostVerification}=run.verification||{};
    const hostStatus=hostVerification.snapshotId&&hostVerification.snapshotId!==run.codeSnapshotId?'mismatch':hostVerification.status;
    const executorMatches=executorReport?.snapshotId===run.codeSnapshotId;
    const reworks=Object.values(run.reworks||{}).reduce((sum,n)=>sum+n,0);
    let reportSummary='';
    if(executorReportError){
      reportSummary='执行方记录未关联';
    }else if(executorReport){
      const parts=['执行方记录',executorMatches?'与当前快照匹配':'与当前快照不匹配'];
      if(Array.isArray(executorReport.commands))parts.push(executorReport.commands.length+' 条命令');
      if(executorMatches&&Object.hasOwn(verificationStatuses,executorReport.status))parts.push(verificationLabel(executorReport.status));
      reportSummary=parts.join(' · ');
    }
    target.append(button('查看代码差异与验证',()=>{
      const content=node('div','wf-verification-report');
      const snapshot=node('p','wf-verification-snapshot');
      snapshot.append(node('span','','评审快照'),node('code','',run.codeSnapshotId));
      const diff=node('section');
      if(hostStatus==='mismatch'){
        diff.append(node('h4','','代码差异'),node('p','wf-sub','差异未确认属于当前评审快照，暂不展示。'));
      }else if(run.codeDiff){
        diff.append(verificationDetails(node('summary','','代码差异'),()=>verificationCode(run.codeDiff,'diff')));
      }else diff.append(node('h4','','代码差异'),node('p','wf-sub','无差异'));
      content.append(snapshot,diff,verificationSection('宿主验证',hostVerification,hostStatus));
      if(executorReportError){
        const section=verificationSection('执行方记录',null,'unlinked');
        const reason=Object.hasOwn(executorReportErrors,executorReportError)?executorReportErrors[executorReportError]+'（'+executorReportError+'）':executorReportError;
        section.append(node('p','wf-sub',reason));
        content.append(section);
      }else if(executorReport){
        const section=verificationSection('执行方记录',executorReport,executorMatches?executorReport.status:'mismatch');
        const manual=executorReport.manualAcceptance;
        if(executorMatches&&manual&&Object.hasOwn(manualAcceptanceStatuses,manual.status)){
          section.append(node('p','wf-verification-manual','手工验收 · '+manualAcceptanceStatuses[manual.status]));
          if(manual.scope)section.append(markdownView(manual.scope));
        }
        content.append(section);
      }
      if(run.verification)content.append(verificationDetails(node('summary','','原始验证记录'),()=>verificationCode(JSON.stringify(run.verification,null,2),'json')));
      showReader('代码差异与验证',content);
    }));
    if(showSummary){
      target.append(node('p','wf-sub','宿主验证'+verificationLabel(hostStatus)+' · 累计返工 '+reworks+' 次'));
      if(reportSummary)target.append(node('p','wf-sub',reportSummary));
    }
  }

  function reviewResult(run,step,attempt,snapshot=run.codeSnapshotId){
    const reviews=(run.artifacts||[]).filter(a=>a.stepId===step.id&&typeof a.body==='string'&&a.body.trim());
    const matches=attempt?.dispatchId?reviews.filter(a=>a.dispatchId===attempt.dispatchId):[];
    const current=matches.find(a=>a.id===attempt.artifactId)||matches.find(a=>a.id===run.lastReview)||matches.at(-1);
    const raw=current||reviews.find(a=>a.id===run.lastReview)||reviews.at(-1);
    const fallback={raw,historical:raw&&!current,confirmed:false};
    if(!current||(run.lastReview&&run.lastReview!==current.id)||
       (attempt.artifactId&&attempt.artifactId!==current.id)||
       (current.codeSnapshotId&&snapshot&&current.codeSnapshotId!==snapshot))return fallback;
    const parsed=artifactResult(current)?.result;
    const findings=parsed?.review?.findings;
    if(parsed?.dispatchId!==attempt.dispatchId||parsed.status!=='completed'||
       !['changes_requested','passed','blocked'].includes(parsed.review?.verdict)||!Array.isArray(findings)||
       !findings.every(f=>f&&['P0','P1','P2','P3'].includes(f.severity)&&typeof f.description==='string'&&f.description.trim()&&
         typeof f.file==='string'&&f.file.trim()&&(f.line==null||Number.isInteger(f.line)&&f.line>0)&&
         (f.impact==null||typeof f.impact==='string')&&(f.suggestion==null||typeof f.suggestion==='string')))return fallback;
    const verdict=parsed.review.verdict==='passed'&&findings.some(f=>f.severity!=='P3')?'changes_requested':parsed.review.verdict;
    return {raw,confirmed:true,summary:parsed.summary,findings,verdict};
  }

  function reviewFindingsList(findings,title,key){
    const list=node('section','wf-review-findings');list.tabIndex=-1;list.dataset.wfFocus='review-findings-'+key;
    if(title){
      const heading=node('h3','',title);
      heading.id='wf-review-findings-title';
      list.setAttribute('aria-labelledby',heading.id);
      list.append(heading);
    }else list.setAttribute('aria-label','评审问题');
    findings.forEach((finding,index)=>{
      const detail=node('details','wf-review-finding'),summary=node('summary');
      detail.dataset.wfDisclosure='review-finding-'+key+'-'+index;
      summary.dataset.wfFocus=detail.dataset.wfDisclosure;
      const severity=node('span','wf-review-severity',finding.severity);severity.dataset.severity=finding.severity;
      const impact=finding.impact?.trim()||finding.description.trim();
      const firstSentence=impact.match(/^.*?(?:[。！？!?]|\.(?=\s|$)|$)/m)[0];
      summary.append(severity,node('span','',firstSentence));
      detail.append(summary);
      renderWhenOpened(detail,()=>detail.append(reviewFindingFacts(finding)));
      list.append(detail);
    });
    return list;
  }

  function exhaustedReviewChecks(run){
    const box=node('section','wf-review-verification');
    box.append(node('h3','','验证记录'));
    const verification=run.verification||{},report=verification.executorReport;
    const checks=verificationStatuses;
    const matches=Boolean(run.codeSnapshotId&&report?.snapshotId===run.codeSnapshotId&&!verification.executorReportError);
    const hostMatches=!verification.snapshotId||verification.snapshotId===run.codeSnapshotId;
    const manual=matches&&report.manualAcceptance;
    function row(label,status,text){
      const item=node('div','wf-review-check'),value=node('span','',text);
      value.dataset.status=status||'unknown';item.append(node('strong','',label),value);box.append(item);
    }
    row('宿主验证',hostMatches?verification.status:'mismatch',hostMatches?(checks[verification.status]||'暂无记录'):'快照不匹配');
    if(matches){
      const commands=report.commands;
      let outcome=checks[report.status]||'状态未记录';
      if(Array.isArray(commands)){
        if(commands.length&&commands.every(c=>['passed','failed'].includes(c?.status))){
          const passed=commands.filter(c=>c.status==='passed').length,failed=commands.length-passed;
          outcome=passed+'/'+commands.length+' 通过'+(failed?' · '+failed+' 条失败':'');
        }else outcome+=' · '+commands.length+' 条命令';
      }
      row('执行方记录',report.status,outcome+' · 与当前快照匹配');
    }else{
      row('执行方记录','unknown',verification.executorReportError?'未关联':report?'快照不匹配':'暂无记录');
    }
    row('手工验收',manual?.status,(manualAcceptanceStatuses[manual?.status]||'暂无记录')+(manual?.scope?' · '+manual.scope:''));
    if(run.codeSnapshotId)appendRunVerification(box,run,false);
    return box;
  }

  function exhaustedReviewView(run,{step,attempt},question,expired){
    const panel=node('section','wf-rework-exhausted'),header=node('header','wf-review-summary');
    const badge=node('span','wf-run-state','等你处理');badge.dataset.label=badge.textContent;
    const result=reviewResult(run,step,attempt);
    const review=result.verdict==='changes_requested'?result:{...result,confirmed:false};
    const ordinal=attempt?.ordinal||(run.attempts||[]).filter(a=>a.stepIndex===run.currentStep).length;
    const round=ordinal?'第 '+ordinal+' 次评审':'本次评审';
    const title=node('h2','wf-run-stage-name',ordinal?round+'要求修改':'评审要求修改');title.id='wf-current-stage';
    panel.setAttribute('aria-labelledby',title.id);
    const used=run.reworks?.[step.id]??0,limit=repairRoundLimit(run.definition,step);
    const budget='返工额度已用完（'+used+'/'+limit+' 轮）';
    const meta=[budget];
    if(review.confirmed&&review.findings.length)meta.push(review.findings.length+' 项待处理');
    header.append(badge,title,node('p','wf-review-meta wf-run-position',meta.join(' · ')));
    panel.append(header);
    if(review.confirmed&&review.findings.length){
      const list=reviewFindingsList(review.findings,round+' · 待处理问题',question);
      header.append(button('查看待处理问题',()=>{
        list.focus({preventScroll:true});
        list.scrollIntoView({block:'start',behavior:reduceMotion()?'instant':'smooth'});
      },'wf-btn wf-review-issue-link'));
      panel.append(list);
    }else if(review.raw){
      const label=review.historical?'查看历史评审原文':'查看评审原文';
      header.append(button(label,()=>{
        const content=node('div');
        content.append(artifactMarkdown(review.raw),copyButton('复制原文',review.raw.body));
        showReader(label,content);
      },'wf-btn wf-review-issue-link'));
    }else header.append(node('p','wf-sub','这一步没有可查看的评审原文。'));
    if(review.confirmed){
      const original=node('details','wf-review-original'),caption=node('summary','',round+'摘要');
      original.dataset.wfDisclosure='review-summary-'+question;
      caption.dataset.wfFocus=original.dataset.wfDisclosure;
      original.append(caption);
      renderWhenOpened(original,()=>original.append(markdownView(review.summary)));
      header.append(original);
    }else header.append(node('p','wf-review-summary-text','这轮评审缺少可核对的问题明细。'));
    panel.append(exhaustedReviewChecks(run));
    const actions=node('section','wf-review-actions');
    const takeover=button('停止自动运行并接管',async()=>{
      await control('takeover',question);
      if(state.run?.id!==run.id)return;
      const handoff=body.querySelector('.wf-review-handoff');
      handoff?.focus({preventScroll:true});
      handoff?.scrollIntoView({block:'start',behavior:'instant'});
    },'wf-btn wf-primary wf-review-takeover');
    takeover.dataset.wfFocus='takeover-exhausted-review';
    actions.append(takeover,node('p','wf-sub','接管会保留已有改动。后台任务结束后，可回到原执行会话继续修复。'));
    if(expired){
      actions.append(node('p','wf-sub','已超过总运行时限。'));
    }else{
      const retry=node('details','wf-review-retry');
      retry.dataset.wfDisclosure='review-evidence-'+question;
      const open=node('summary','','补充证据并重新评审');
      open.dataset.wfFocus=retry.dataset.wfDisclosure;
      const snapshot=run.codeSnapshotId||'未记录';
      const input=field('补充证据或评审说明',state.answer,v=>{writeAnswer(run,question,v);submit.disabled=!v.trim();},true);
      input.querySelector('textarea').dataset.wfAnswer='';
      const submit=button('提交证据并重新评审',()=>control('answer',question),'wf-btn');
      submit.dataset.wfFocus='submit-review-evidence';submit.disabled=!state.answer.trim();
      retry.append(open,node('p','wf-sub','重新评审当前快照 '+snapshot+'。'+budget+'，此次只重新执行评审步骤。'),input,submit);
      actions.append(retry);
    }
    panel.append(actions);
    return panel;
  }

  function reviewHandoffDraft(run,{step,attempt},chatRepair=state.catalog?.chatRepairReview,targetStep=step.repairTarget){
    const accepted=run.manualReview&&(run.artifacts||[]).find(artifact=>artifact.id===run.lastReview);
    const lastAttempt=accepted?(run.attempts||[]).find(a=>a.dispatchId===accepted.dispatchId):attempt;
    const snapshot=accepted?.codeSnapshotId||run.codeSnapshotId;
    const review=reviewResult(run,step,lastAttempt,snapshot);
    const findings=review.confirmed?review.findings:[];
    const issues=findings.map((finding,index)=>[
      (index+1)+'. '+finding.severity+' '+finding.file+(finding.line?':'+finding.line:''),
      finding.description,finding.impact,finding.suggestion,
    ].filter(Boolean).join('\n'));
    const project=[
      run.runWorkspace?'运行目录 '+run.runWorkspace:run.definition.workspace&&'模板项目目录 '+run.definition.workspace,
      run.definition.branch&&'开发分支 '+run.definition.branch,
      snapshot&&'评审快照 '+snapshot,
    ].filter(Boolean).join('\n');
    const round=lastAttempt?.ordinal?'第 '+lastAttempt.ordinal+' 次评审':'本次评审';
    const title=issues.length?round+' · '+issues.length+' 项问题':review.confirmed?round+'摘要':'修复任务背景';
    const priorities=['P0','P1','P2','P3'].map(severity=>{
      const count=findings.filter(finding=>finding.severity===severity).length;
      return count?count+' 个 '+severity:'';
    }).filter(Boolean).join(' · ');
    const summary=review.confirmed?review.summary:'请先在本次运行的评审结果原文中核对待处理意见。';
    const background=['请核对项目目录与 Git 分支，在已有改动上继续。',project,'本次任务\n'+runTaskText(run)].filter(Boolean).join('\n\n');
    const text=issues.length?'请逐项核对并修复'+round+'的问题，优先处理高优先级项，并补上验证结果。'
      :review.confirmed?'请核对'+round+'的结论，修复待处理问题并补上验证结果。':'请核对评审原文并修复待处理问题，提交对应验证结果。';
    const id=run.id+'/'+(review.raw?.id||lastAttempt?.dispatchId||step.id)+'/'+(snapshot||'');
    const sessionId=run.sessions?.[targetStep];
    const workflow=chatRepair&&review.confirmed&&sessionId&&run.lastReview&&run.writerCheck==='confirmed'
      ?{runId:run.id,reviewId:run.lastReview,sessionId,revision:run.revision,
        ...(targetStep!==step.repairTarget&&{targetStep})}:null;
    return {text,review:{id,title,priorities,findings,summary,background,body:[background,round,summary,...issues].join('\n\n'),...(workflow&&{workflow})}};
  }

  function reviewChecklist(review,remove,hasImages=false){
    const context=node('div','wf-repair-context');
    const details=node('details');
    const summary=node('summary');
    summary.append(node('span','wf-repair-context-title',review.title));
    if(review.priorities)summary.append(node('span','wf-repair-context-meta',review.priorities));
    const mode=review.workflow&&(hasImages?'含图片 · 修完可在此提交复审':'修完自动复审');
    if(mode)summary.append(node('span','wf-repair-context-mode',mode));
    summary.setAttribute('aria-label',[review.title,review.priorities,mode||'随消息发送'].filter(Boolean).join('，'));
    details.append(summary);
    renderWhenOpened(details,()=>{
      const scroll=node('div','wf-repair-context-scroll');
      scroll.tabIndex=0;
      scroll.setAttribute('role','region');
      scroll.setAttribute('aria-label',review.title);
      scroll.append(node('p','wf-repair-context-note',review.findings.length?'完整清单随消息发送。':'以下内容随消息发送。'));
      if(review.findings.length)scroll.append(reviewFindingsList(review.findings,null,review.id));
      scroll.append(markdownView(review.summary));
      const background=node('details','wf-repair-context-background');
      background.append(node('summary','','任务与工作区'),node('p','',review.background));
      scroll.append(background);
      details.append(scroll);
    });
    const detach=button('×',remove,'wf-repair-context-remove');
    detach.setAttribute('aria-label','移除评审清单');
    detach.title='移除评审清单';
    context.append(details,detach);
    return context;
  }

  const chatStageLabels={awaiting_takeover:'自动修复轮数已用完',choose_target:'待选编码步骤',ready:'评审待修复',
    repairing:'正在修复 · 完成后自动复审',reviewing:'正在复审',passed:'复审通过',closed:'已结束跟进',
    changes_requested:'复审仍有待修复问题',blocked:'待补充证据',review_evidence:'待补充证据',
    needs_input:'需要你补充信息',needs_reconcile:'需要核对投递状态',
    paused:'已暂停',stopped:'修复已暂停',stopping:'正在停止',failed:'修复任务已结束'};
  const repairInstructions=new Map(),evidenceDrafts=new Map();
  let chatRequests=0,chatAccount=0;
  function chatError(error){
    const raw=String(error?.message||error);
    return raw==='workflow_revision_conflict'?'运行进度已更新，请查看聊天中的最新状态。':projectError(raw);
  }
  function sendWorkflowControl(runId,revision,action,text){
    return boundedWorkflowRequest(
      signal=>api('control',{runId,revision,action,text},{signal}),
      30000,'操作回执超时，操作结果尚未确认。请先核对运行状态后再试。'
    );
  }
  function readWorkflowRun(runId){
    return boundedWorkflowRequest(
      signal=>api('get_run',{runId},{signal}),
      15000,'读取运行详情超时，请重新打开运行记录。'
    );
  }
  async function chatControl(runId,revision,action,text=null){
    chatRequests++;
    try{return await sendWorkflowControl(runId,revision,action,text);}
    finally{chatRequests--;}
  }
  async function submitChatRepair(review,sessionId,text){
    const workflow=review.workflow,instruction=text.trim();
    if(!instruction||workflow?.sessionId!==sessionId)throw Error('请在原编码会话发送修复指令。');
    const {runId,revision,reviewId,targetStep}=workflow,account=chatAccount;
    const admitted=run=>{
      const repair=run?.repairReceipts?.[revision]??run?.manualReview?.repair;
      return run?.id===runId&&repair?.sourceRevision===revision&&repair.sourceReview===reviewId&&repair.instruction===instruction
        && (repair.targetStep??null)===(targetStep??null)&&(!repair.sessionId||repair.sessionId===sessionId);
    };
    try{
      const run=await chatControl(runId,revision,'repair_and_review',JSON.stringify({reviewId,sessionId,instruction,targetStep}));
      if(!admitted(run))throw Error('尚未收到修复任务的确认，请查看聊天中的状态。');
      return run;
    }
    catch(error){
      // An acknowledgement can be lost after commit. Read the exact admitted request before retrying.
      const run=account===chatAccount&&await readWorkflowRun(runId).catch(()=>null);
      if(account===chatAccount&&admitted(run))return run;
      throw Error(chatError(error));
    }
  }

  function chatQuestion(runs,sessionId,text){
    return window.lingerSessionList?.chatQuestion(runs,sessionId,globalThis.sessionStorage,text);
  }
  function chatFeedback(runId,sessionId,message){
    const feedback=[...document.querySelectorAll('.wf-chat-repair-host:not([hidden]) .wf-chat-repair')]
      .find(card=>card.dataset.runId===runId&&card.dataset.sessionId===sessionId)?.querySelector('.wf-chat-repair-feedback');
    if(!feedback)return false;
    feedback.textContent=message;feedback.hidden=false;
    return true;
  }
  async function answerChatQuestion(run,text,hasImages,{sessionId,storage}={}){
    if(hasImages)throw Error('本轮需要文字说明，请先移除图片再发送。');
    const answer=String(text??'').trim();
    if(!answer)throw Error('请填写补充说明。');
    const {id,repairChat:{revision},receiptOnly}=run,account=chatAccount;
    const pin=text=>window.lingerSessionList?.pinChatAnswer(storage,sessionId,run,text);
    const readReceipt=async()=>account===chatAccount&&await readWorkflowRun(id).catch(()=>null);
    const confirm=latest=>{
      if(account!==chatAccount||latest?.id!==id)return null;
      const accepted=latest.userAnswers?.[latest.answerReceipts?.[revision]];
      if(accepted!==undefined){
        pin(null);
        if(accepted===answer)return latest;
        throw Error('本轮已收到先前的说明，当前草稿已保留。');
      }
      if(latest.revision!==revision){
        pin(null);
        throw Error('上一轮等待已结束，当前草稿已保留。请核对要回复的会话。');
      }
      return null;
    };
    if(receiptOnly){
      const latest=await readReceipt();
      const confirmed=confirm(latest);
      if(confirmed)return confirmed;
      if(account===chatAccount&&latest?.id===id){
        pin(null);
        throw Error('当前草稿已保留，请核对要回复的任务后再发送。');
      }
      throw Error('暂时无法核对上一条说明，请稍后重试。');
    }
    // The source revision lets the server admit at most one answer, including
    // when a revised answer races with the original request.
    pin(answer);
    let latest,error;
    try{
      latest=await chatControl(id,revision,'answer_review',answer);
    }catch(cause){
      error=cause;
    }
    const confirmed=confirm(latest)||confirm(await readReceipt());
    if(confirmed)return confirmed;
    if(account===chatAccount&&/^(empty_answer|run_timeout|workflow_not_awaiting_input|workflow_writers_not_confirmed|workflow_session_in_trash|selected_session_missing|workflow_not_awaiting_review_evidence)$/.test(String(error?.message||error)))pin(null);
    throw Error(error?chatError(error):'尚未收到说明的提交确认。');
  }

  function acceptedReviewRow(run){
    const raw=run.artifacts?.find(a=>a.id===run.lastReview);
    const attempt=raw&&run.attempts?.find(a=>a.dispatchId===raw.dispatchId&&a.artifactId===raw.id&&a.status==='succeeded'&&a.outbox==='accepted');
    const step=run.definition.steps[attempt?.stepIndex];
    if(step?.role!=='review'||step.id!==raw.stepId)throw Error('暂时无法核对本次评审记录。');
    return {step,attempt,raw};
  }

  function repairInstructionField(runId,reviewId){
    const id=JSON.stringify([runId,reviewId]);
    const details=node('details','wf-repair-instructions'),summary=node('summary','','补充修复指令');
    details.dataset.wfDisclosure='repair-instructions-'+runId;
    summary.dataset.wfFocus=details.dataset.wfDisclosure;
    const input=field('修复范围或优先级',repairInstructions.get(id)||'',value=>{
      if(value.trim())repairInstructions.set(id,value);else repairInstructions.delete(id);
    },true);
    input.querySelector('textarea').rows=2;
    details.append(summary,input);
    return details;
  }

  async function repairFromReview(run,targetStep){
    const {text,review}=reviewHandoffDraft(run,acceptedReviewRow(run),true,targetStep);
    if(!review.workflow)throw Error('暂时无法核对本轮评审清单，请查看评审结果。');
    const id=JSON.stringify([run.id,run.lastReview]),extra=repairInstructions.get(id);
    const updated=await submitChatRepair(review,review.workflow.sessionId,[text,extra?.trim()].filter(Boolean).join('\n\n'));
    if(repairInstructions.get(id)===extra)repairInstructions.delete(id);
    return updated;
  }

  function reviewEvidenceField(runId,reviewId,appendAction,send){
    const id=JSON.stringify([runId,reviewId]);
    const form=node('div','wf-review-evidence-input');
    const input=field('补充评审证据',evidenceDrafts.get(id)||'',value=>{
      if(value.trim())evidenceDrafts.set(id,value);else evidenceDrafts.delete(id);
    },true).querySelector('textarea');
    input.rows=2;
    form.append(input.closest('label'));
    appendAction('提交证据并复审',async()=>{
      const text=input.value.trim();
      if(!text){input.focus();throw Error('请填写补充评审证据。');}
      await send(text);
      if(evidenceDrafts.get(id)?.trim()===text)evidenceDrafts.delete(id);
    },form);
    return form;
  }

  function manualRepairTargets(run){
    const index=run.manualReview?.repair?.reviewStep??run.currentStep;
    return run.definition.steps.slice(0,index).filter((step,stepIndex)=>step.role==='execute'&&run.sessions?.[step.id]
      && run.attempts?.some(attempt=>attempt.stepIndex===stepIndex&&attempt.status==='succeeded'&&attempt.outbox==='accepted'));
  }

  function targetSelect(targets){
    const select=node('select','wf-repair-select');
    for(const step of targets){
      const option=node('option','',step.name);
      option.value=step.id;
      select.append(option);
    }
    const label=node('label','wf-field');
    label.append(node('span','wf-label','编码步骤'),select);
    return {label,select};
  }

  async function restoreReviewSessions(run,{executor,reviewer}){
    const {step}=acceptedReviewRow(run);
    const ids=[executor&&run.sessions?.[step.repairTarget],reviewer&&run.sessions?.[step.id]].filter(Boolean);
    const links=await sessionLinkStates(ids);
    const inTrash=[...new Set(ids.map(id=>links?.[id]).filter(link=>link?.status==='trash').map(link=>link.id))];
    if(!inTrash.length)throw Error('暂时无法恢复关联会话，请在任务详情中查看。');
    for(const id of inTrash)await restoreWorkflowSession(id);
  }

  function renderChatRepair(host,sessionId,runs){
    const matches=(runs||[]).filter(run=>window.lingerSessionList?.isRepairChat(run.repairChat,sessionId));
    const key=JSON.stringify([chatAccount,sessionId,...matches.map(({id,title,status,repairChat:{revision,...repair}})=>[id,title,status,repair])]);
    if(host.dataset.repairKey===key){
      matches.forEach((run,index)=>{host.children[index].dataset.revision=run.repairChat.revision;});
      return;
    }
    const opened=new Map([...host.querySelectorAll('.wf-chat-repair')].filter(card=>card.querySelector('.wf-chat-repair-result[open]'))
      .map(card=>[card.dataset.runId,card.dataset.reviewId]));
    host.dataset.repairKey=key;
    host.hidden=!matches.length;
    host.replaceChildren();
    for(const run of matches){
      const {stage,revision,writerCheck,reviewId,reason,canClose,executorUnavailable,reviewerUnavailable}=run.repairChat;
      const card=node('section','wf-chat-repair');
      card.dataset.runId=run.id;
      card.dataset.sessionId=sessionId;
      card.dataset.stage=stage;
      card.dataset.revision=revision;
      card.dataset.reviewId=reviewId;
      const alive=()=>card.isConnected&&host.dataset.repairKey===key;
      const line=node('div','wf-chat-repair-line'),heading=node('strong','',chatStageLabels[stage]||names[stage]||stage);
      heading.setAttribute('role','status');
      if(matches.length>1)line.append(node('span','wf-chat-repair-title',run.title));
      line.append(heading);
      card.append(line);
      const feedback=node('p','wf-chat-repair-feedback');
      feedback.setAttribute('role','status');feedback.hidden=true;
      const say=message=>{if(alive()){feedback.textContent=message;feedback.hidden=!message;}};
      let busy=false;
      const action=(label,fn,parent=line)=>{
        const b=button(label,async()=>{
          if(busy||!alive())return;
          busy=true;b.disabled=true;say('');
          const finish=buttonProgress(b);
          try{await fn();}catch(error){say(chatError(error));}
          finally{finish();busy=false;b.disabled=false;}
        },'wf-chat-repair-action');
        parent.append(b);return b;
      };
      const ready=['ready','changes_requested','stopped'].includes(stage);
      const choosing=stage==='choose_target';
      const evidence=['blocked','review_evidence'].includes(stage);
      const needsWriterCheck=run.status==='stopped'&&(ready||choosing||stage==='blocked');
      const inExecutor=run.repairChat.sessionId===sessionId;
      const inReview=run.repairChat.reviewSessionId===sessionId;
      const submit=async(type,detail=null)=>{
        await chatControl(run.id,Number(card.dataset.revision),type,detail);
        say(type==='submit_manual_review'?'已提交当前改动，等待复审。':'已提交，正在更新进度。');
      };
      const load=async()=>{
        const full=await readWorkflowRun(run.id);
        if(!alive())return null;
        if(!full||(full.lastReview??null)!==(reviewId??null))throw Error('评审结果已更新，请查看最新一轮。');
        return full;
      };
      const loadReady=async()=>{
        const full=await load();
        if(!full)return null;
        if(full.revision!==Number(card.dataset.revision)||full.status!=='stopped'||full.writerCheck!=='confirmed')throw Error('workflow_revision_conflict');
        return full;
      };
      if(stage==='awaiting_takeover'||choosing&&run.status==='needs_input'){
        action(choosing?'接管并选择编码步骤':'接管本轮修复',()=>submit('takeover'));
      }else if(needsWriterCheck&&(reviewerUnavailable||ready&&executorUnavailable)){
        line.append(node('span','wf-chat-repair-title',reviewerUnavailable?'原 Review 会话不可用':'原编码会话不可用'));
        action('恢复关联会话',async()=>{
          const full=await load();
          if(full){
            await restoreReviewSessions(full,{executor:executorUnavailable,reviewer:reviewerUnavailable});
            say('已恢复关联会话，正在更新进度。');
          }
        });
        action('任务详情',()=>openRun(run.id));
      }else if(needsWriterCheck&&writerCheck!==true){
        if(writerCheck===false)action('确认后台任务已停止',()=>{
          if(window.confirm('请检查本次运行的会话和后台命令。确认它们都已停止？'))return submit('confirm_writers_stopped');
        });
        else line.append(node('span','wf-chat-repair-title','正在检查后台任务…'));
      }else if(choosing){
        action('选择编码步骤',async()=>{
          const full=await loadReady();
          if(!full||card.querySelector('.wf-chat-repair-target'))return;
          const targets=manualRepairTargets(full);
          if(!targets.length)throw Error('没有可用于本轮返工的编码步骤。');
          const {label,select}=targetSelect(targets),target=node('div','wf-chat-repair-target');
          target.append(label,repairInstructionField(run.id,reviewId));
          action('修复并复审',async()=>{
            const current=await loadReady();
            if(current)await repairFromReview(current,select.value);
          },target);
          line.after(target);
          select.focus();
        });
      }else if(evidence){
        line.after(reviewEvidenceField(run.id,reviewId,action,async text=>{
          await answerChatQuestion({id:run.id,repairChat:{revision:Number(card.dataset.revision)}},text,false);
          say('证据已提交，等待复审。');
        }));
      }else if(ready){
        if(inReview){
          action('修复并复审',async()=>{
            const full=await loadReady();
            if(!full)return;
            await repairFromReview(full);
            say('已交给编码阶段修复，完成后会在这里显示复审结果。');
          });
          line.after(repairInstructionField(run.id,reviewId));
        }
        if(inExecutor)action('继续修复',async()=>{
          const full=await loadReady();
          if(!full)return;
          const row=acceptedReviewRow(full);
          const draft=reviewHandoffDraft(full,row,true);
          if(draft.review.workflow)draft.review.workflow.sessionId=sessionId;
          const opened=window.lingerOpenWorkflowRepairDraft?.(sessionId,draft);
          if(opened==='opened'){
            const result=card.querySelector('.wf-chat-repair-result');
            if(result)result.open=false;
          }else say(opened==='existing_draft'?'输入框里已有草稿，请先发送或清空。':'暂时无法准备修复草稿。');
        });
        action('已修完，提交复审',()=>submit('submit_manual_review'));
      }else if(stage==='needs_input'){
        line.append(node('span','wf-chat-repair-title','在下方输入框回复后继续'));
      }else if(stage==='paused')action('继续',()=>submit('resume'));
      else if(stage==='needs_reconcile')action('核对投递',()=>submit('reconcile'));
      if(['repairing','reviewing','needs_input','paused'].includes(stage))action('停止并接管',()=>submit('takeover'));
      if(canClose)action('结束跟进',()=>submit('finish_review_followup'));
      if(reason){
        const message=node('p','wf-chat-repair-reason',runReasonLabels[reason]||projectError(reason));
        line.after(message);
        if([...reason].length>=480)action('查看完整说明',async()=>{
          const full=await load();if(full?.reason)message.textContent=projectError(full.reason);
        },message);
      }
      if(reviewId&&['awaiting_takeover','choose_target','ready','changes_requested','blocked','review_evidence','passed','closed','stopped'].includes(stage)){
        const details=node('details','wf-chat-repair-result'),summary=node('summary','','查看本轮评审结果');
        const content=node('div','wf-chat-repair-result-body');
        details.append(summary,content);
        let loaded=false;
        details.addEventListener('toggle',async()=>{
          if(!details.open||loaded)return;
          loaded=true;content.textContent='正在读取评审结果…';
          try{
            const full=await load();if(!full)return;
            const {step,attempt,raw}=acceptedReviewRow(full),review=reviewResult(full,step,attempt,raw.codeSnapshotId);
            content.replaceChildren(markdownView(review.confirmed?review.summary:raw.body));
            if(review.confirmed&&review.findings.length){
              content.append(node('strong','',(review.verdict==='passed'?'本轮改进建议':'本轮待处理问题')+' · '+review.findings.length+' 项'),
                reviewFindingsList(review.findings,null,raw.id));
            }
          }catch(error){if(alive())content.textContent=chatError(error);loaded=false;}
        });
        card.append(details);
        if(opened.get(run.id)===reviewId)details.open=true;
      }
      card.append(feedback);host.append(card);
    }
  }

  function manualReviewOutcome(run,{step,attempt},question){
    const review=reviewResult(run,step,attempt);
    const panel=node('div','wf-rework-exhausted');
    const result=node('section','wf-review-verification');
    const heading=attempt?.ordinal?'第 '+attempt.ordinal+' 次评审结果':'本次复审结果';
    result.append(node('h3','',heading));
    if(run.codeSnapshotId){
      const sha=node('code','',run.codeSnapshotId.slice(0,12));
      sha.title=run.codeSnapshotId;
      const snapshot=node('p','wf-sub','复审快照 ');snapshot.append(sha);result.append(snapshot);
    }
    panel.append(result);
    if(review.confirmed){
      const details=node('details','wf-review-original'),summary=node('summary','','查看逐项复审结论');
      details.dataset.wfDisclosure='manual-review-summary-'+question;
      summary.dataset.wfFocus=details.dataset.wfDisclosure;
      details.append(summary);
      renderWhenOpened(details,()=>details.append(markdownView(review.summary)));
      result.append(details);
      if(review.findings.length){
        const label=review.verdict==='passed'?'改进建议':'本次复审待处理问题';
        panel.append(reviewFindingsList(review.findings,label+' · '+review.findings.length+' 项',question));
      }
    }else result.append(node('p','wf-sub','可在「步骤与结果」中查看复审原文。'));
    return panel;
  }

  function reviewHandoff(run,rows,writerCheck){
    const panel=node('section','wf-review-handoff');
    const heading=node('h3','','接管后继续修复');
    heading.id='wf-review-handoff-title';
    panel.setAttribute('aria-labelledby',heading.id);
    panel.dataset.wfFocus='review-handoff';
    panel.tabIndex=-1;
    panel.append(heading);
    const reviewIndex=run.manualReview?.repair?.reviewStep??run.currentStep;
    const reviewRow=rows[reviewIndex];
    const executeIndex=rows.findIndex(({step},index)=>index<reviewIndex&&step.role==='execute'&&step.id===reviewRow.step.repairTarget);
    const execute=rows[executeIndex]?.step;
    const output=run.outputs?.[execute?.id];
    const execution=execute&&(run.attempts||[]).findLast(a=>a.stepIndex===executeIndex&&a.status==='succeeded'&&(!output||a.artifactId===output));
    const sessionId=execution?.sessionId||run.sessions?.[execute?.id];
    const prepareDraft=Boolean(sessionId&&typeof window.lingerOpenWorkflowRepairDraft==='function');
    const targets=run.reason==='review_has_no_repair_target'?manualRepairTargets(run):[];
    const directRepair=state.catalog?.chatRepairReview&&(sessionId||targets.length)&&run.lastReview&&run.codeSnapshotId;
    const afterStop=writerCheck?'后台任务结束后，':'';
    const guide=node('p','wf-sub',afterStop+(directRepair
      ?'点「修复并复审」把本轮问题交给编码阶段，完成后可在 Review 会话查看结果。'
      :prepareDraft
      ?'点「继续修复」回到原执行会话，检查指令和评审清单后发送。'
      :sessionId?'复制完整修复任务，再打开原执行会话粘贴发送。'
        :'复制完整修复任务，在同一项目和分支的执行会话中粘贴发送。'));
    guide.setAttribute('role','status');
    const actions=node('div','wf-row');
    const copy=pendingButton('复制完整修复任务',async control=>{
      const draft=reviewHandoffDraft(run,reviewRow);
      if(await copyText(draft.text+'\n\n'+draft.review.body,control))guide.textContent='修复任务已复制。'+afterStop+'请在执行会话中粘贴发送。';
    },prepareDraft?'wf-btn':'wf-btn wf-primary');
    copy.dataset.wfFocus='copy-repair-task';
    actions.append(copy);
    if(sessionId&&!directRepair){
      const open=pendingButton(prepareDraft?'继续修复':'打开原执行会话',async()=>{
        const generation=openGeneration,scope=startScope(),binding=startBinding(scope);
        const current=()=>state.open&&openGeneration===generation&&state.mode==='run'
          &&(desktop||state.phoneScreen==='detail')&&startScope()===scope&&startBinding(scope)===binding
          &&state.run?.id===run.id&&state.run.revision===run.revision&&state.run.status==='stopped'
          &&state.run.lastReview===run.lastReview&&!state.run.reviewFollowupClosed;
        if(!current())return;
        try{
          const link=(await sessionLinkStates([sessionId]))?.[sessionId];
          if(!current())return;
          if(link?.status==='active'&&link.id&&window.lingerOpenListSession){
            if(!prepareDraft){
              window.lingerOpenListSession(link.id);
              return;
            }
            if(state.run.writerCheck!=='confirmed')return;
            const draft=reviewHandoffDraft(run,reviewRow);
            if(draft.review.workflow)draft.review.workflow.sessionId=link.id;
            const outcome=window.lingerOpenWorkflowRepairDraft?.(link.id,draft);
            if(outcome==='existing_draft'){
              const content=node('div');
              content.append(node('p','wf-sub','可以先打开原会话处理草稿，再回来继续修复。'),
                button('打开原会话',()=>window.lingerOpenListSession?.(link.id),'wf-btn wf-primary'));
              showReader('原执行会话已有草稿',content);
            }else if(outcome!=='opened')showError('暂时无法准备修复草稿。请重试或复制修复任务。');
          }else if(link?.status==='trash'){
            showError('原执行会话在回收站，可从「关联会话」恢复后打开。');
          }else{
            showError('暂时无法打开原执行会话。可复制修复任务，在同一项目和分支的执行会话中继续。');
          }
        }catch{
          if(current())showError('暂时无法核对原执行会话，请重试。');
        }
      },prepareDraft&&!writerCheck?'wf-btn wf-primary':'wf-btn');
      open.dataset.wfFocus='open-handoff-session';
      open.disabled=Boolean(prepareDraft&&writerCheck);
      if(prepareDraft)actions.prepend(open);
      else actions.append(open);
    }
    if(state.catalog?.manualReviewSubmission&&run.runWorkspace&&run.codeSnapshotId&&run.lastReview){
      const submit=button('修完后提交复审',async()=>{
        await control('submit_manual_review');
        if(state.run?.id===run.id&&state.run.manualReview&&state.run.status==='running')body.scrollTop=0;
      });
      submit.dataset.wfFocus='submit-manual-review';
      submit.disabled=Boolean(writerCheck);
      actions.append(submit);
      if(!directRepair)guide.append(' 修完后可在这里提交新版本复审。');
    }
    if(directRepair){
      const target=targets.length?targetSelect(targets):null;
      if(target)panel.append(target.label);
      panel.append(repairInstructionField(run.id,run.lastReview));
      const start=button('修复并复审',()=>busy(async()=>{
        applyRunReceipt(await repairFromReview(run,target?.select.value),run.id);
      }),writerCheck?'wf-btn':'wf-btn wf-primary');
      start.dataset.wfFocus='repair-and-review';
      start.disabled=Boolean(writerCheck);
      actions.prepend(start);
    }
    panel.append(guide);
    if(writerCheck){
      if(prepareDraft&&writerCheck.tagName==='BUTTON')writerCheck.classList.add('wf-primary');
      panel.append(writerCheck);
    }
    panel.append(actions);
    const report=run.verification?.executorReport;
    if(run.runWorkspace)panel.append(node('p','','运行目录：'+run.runWorkspace));
    else if(run.definition.workspace)panel.append(node('p','','模板项目目录：'+run.definition.workspace));
    else panel.append(node('p','wf-sub','运行记录中没有工作区路径。'));
    if(run.definition.branch)panel.append(node('p','','开发分支：'+run.definition.branch));
    if(run.codeSnapshotId){
      const basis=node('details','wf-review-original'),label=node('summary','','评审快照与执行提交');
      basis.dataset.wfDisclosure='handoff-review-basis';
      label.dataset.wfFocus=basis.dataset.wfDisclosure;
      basis.append(label,node('p','','评审快照：'+run.codeSnapshotId));
      if(!run.verification?.executorReportError&&report?.snapshotId===run.codeSnapshotId&&report.executorCommitId){
        basis.append(node('p','','执行方记录的提交：'+report.executorCommitId));
      }else basis.append(node('p','wf-sub','执行提交待核对。'));
      panel.append(basis);
    }
    return panel;
  }

  function markdownView(source){
    const preview=node('div','wf-markdown linger-artifact-markdown');
    const article=node('div','linger-artifact-article');
    preview.append(article);
    const plain=()=>{article.classList.add('wf-markdown-plain');article.textContent=source;};
    const renderMarkdown=window.lingerArtifacts?.renderMarkdown;
    if(renderMarkdown)renderMarkdown(source).then(html=>{article.innerHTML=html;}).catch(plain);
    else plain();
    return preview;
  }

  function renderWhenOpened(details,render){
    function onToggle(){
      if(!details.open)return;
      details.removeEventListener('toggle',onToggle);
      render();
    }
    details.addEventListener('toggle',onToggle);
  }

  function artifactResult(artifact){
    const block=artifact?.body?.match(/(?:^|\r?\n)```linger-workflow-result[ \t]*\r?\n([\s\S]*?)\r?\n```\s*$/);
    if(!block)return null;
    try{
      const result=JSON.parse(block[1]);
      if(result?.version===1&&artifact.dispatchId&&result.dispatchId===artifact.dispatchId&&
          typeof result.summary==='string'&&result.summary.trim())return {block,result};
    }catch{/* Keep malformed results visible for troubleshooting. */}
    return null;
  }

  function artifactMarkdown(artifact){
    const parsed=artifactResult(artifact);
    const source=parsed?(artifact.body.slice(0,parsed.block.index).trimEnd()||parsed.result.summary):artifact.body;
    const preview=markdownView(source);
    if(parsed){
      const info=node('details','linger-artifact-metadata');
      info.append(node('summary','','运行结果数据'),node('pre','',parsed.block[1]));
      preview.append(info);
    }
    return preview;
  }

  function runArtifactsByStep(run){
    const attempts=run.attempts||[],active=attempts.at(-1);
    const byDispatch=new Map(attempts.filter(a=>a.dispatchId).map(a=>[a.dispatchId,a]));
    const byArtifact=new Map(attempts.filter(a=>a.artifactId).map(a=>[a.artifactId,a]));
    const grouped=new Map(),artifacts=run.artifacts||[];
    const pendingReviewStep=run.manualReview&&!Object.hasOwn(manualReviewLabels,run.reason)
      ?run.definition.steps[run.currentStep]?.id:null;
    for(let index=artifacts.length-1;index>=0;index--){
      const artifact=artifacts[index];
      const attempt=byDispatch.get(artifact.dispatchId)||byArtifact.get(artifact.id);
      const stepId=artifact.stepId||run.definition.steps[attempt?.stepIndex]?.id;
      if(!grouped.has(stepId))grouped.set(stepId,[]);
      const records=grouped.get(stepId);
      const id=artifact.id||attempt?.artifactId;
      let label='';
      if(id&&stepId===pendingReviewStep&&run.lastReview===id)label='上次评审结果';
      else if(id&&run.outputs?.[stepId]===id)label='当前结果';
      else if(attempt&&attempt===active&&attempt.stepIndex===run.currentStep&&['needs_input','failed'].includes(attempt.status))label='本次反馈';
      else if((!run.outputs||!id)&&!records.length)label='已记录结果';
      const key='artifact-'+(id||artifact.dispatchId||'index-'+index);
      const stepName=run.definition.steps[attempt?.stepIndex]?.name||stepId;
      records.push({artifact,attempt,key,label,stepName});
    }
    return grouped;
  }

  function resultIcon(name){
    const paths={
      input:'M14 3.5h5v13h-5 M2.5 10h11m-4-4 4 4-4 4',
      copy:'M7 6V3.5h10v11h-2.5 M3.5 7.5H13v10H3.5z',
      history:'M3 8a7 7 0 1 1 .8 6 M3 3.5V8h4.5 M10 6v4l3 2',
    };
    const svg=document.createElementNS('http://www.w3.org/2000/svg','svg');
    svg.setAttribute('viewBox','0 0 20 20');
    svg.setAttribute('class','wf-result-icon');
    svg.setAttribute('aria-hidden','true');
    const path=document.createElementNS(svg.namespaceURI,'path');
    path.setAttribute('d',paths[name]);
    svg.append(path);
    return svg;
  }

  function attemptInput(attempt,key,stepName){
    const title=[stepName,attempt.ordinal&&'第 '+attempt.ordinal+' 次尝试','输入原文'].filter(Boolean).join(' · ');
    const input=button('输入原文',()=>showText(title,attempt.prompt),'wf-btn wf-run-link wf-result-action');
    input.prepend(resultIcon('input'));
    input.dataset.wfFocus='input-'+key;
    input.setAttribute('aria-label','查看输入原文');
    input.setAttribute('aria-haspopup','dialog');
    return input;
  }

  function artifactContent(disclosure,record,label,cached){
    const {artifact,attempt,key}=record;
    const section=node('div','wf-artifact'),tools=node('div','wf-artifact-tools');
    section.dataset.wfArtifact=key;
    if(record.label==='本次反馈')section.dataset.feedback='true';
    if(artifact.sha256)section.dataset.wfArtifactHash=artifact.sha256;
    if(label)tools.append(node('strong','wf-artifact-label',label));
    const actions=node('div','wf-artifact-actions');
    if(attempt?.prompt)actions.append(attemptInput(attempt,key,record.stepName));
    const copyLabel=node('span','','复制');
    copyLabel.setAttribute('aria-live','polite');
    let feedbackTimer;
    const copy=pendingButton('',async control=>{
      if(!await copyText(artifact.body,control))return;
      clearTimeout(feedbackTimer);
      copy.dataset.copied='true';
      copyLabel.textContent='已复制';
      copy.setAttribute('aria-label','已复制结果');
      feedbackTimer=setTimeout(()=>{
        delete copy.dataset.copied;
        copyLabel.textContent='复制';
        copy.setAttribute('aria-label','复制结果');
      },1800);
    },'wf-btn wf-run-link wf-result-action');
    copy.append(resultIcon('copy'),copyLabel);
    copy.setAttribute('aria-label','复制结果');
    copy.dataset.wfFocus='copy-'+key;
    actions.append(copy);
    tools.append(actions);
    section.append(tools);
    const previous=cached.get(key);
    const preview=artifact.sha256&&previous?.dataset.wfArtifactHash===artifact.sha256&&previous.querySelector('.wf-markdown');
    if(preview)section.append(preview);
    else renderWhenOpened(disclosure,()=>section.append(artifactMarkdown(artifact)));
    return section;
  }

  function artifactHistory(records,key,title,cached,includeStep=false){
    const group=node('details','wf-artifact-history'),summary=node('summary');
    summary.append(resultIcon('history'),node('span','',title),node('span','wf-history-count',records.length+' 条'));
    group.dataset.wfDisclosure=key;
    summary.dataset.wfFocus=key;
    group.append(summary);
    for(const record of records){
      const {attempt,artifact,key}=record;
      const ordinal=attempt?.ordinal?'第 '+attempt.ordinal+' 次尝试':'轮次未记录';
      const entry=node('details','wf-history-entry');
      const heading=node('summary','',includeStep&&artifact.stepId?artifact.stepId+' · '+ordinal:ordinal);
      entry.dataset.wfDisclosure=key;
      heading.dataset.wfFocus=key;
      entry.append(heading,artifactContent(entry,record,'',cached));
      group.append(entry);
    }
    return group;
  }

  function stepResultPanel(detail,step,attempt,status,records,cached){
    const panel=node('div','wf-run-step-panel');
    const history=records.filter(record=>!record.label);
    if(attempt?.prompt&&!records.some(record=>record.attempt===attempt)){
      panel.append(attemptInput(attempt,'run-step:'+step.id,step.name));
    }
    for(const record of records){
      if(!record.label)continue;
      let label=record.label;
      if(record.attempt?.ordinal&&record.attempt!==attempt)label+=' · 第 '+record.attempt.ordinal+' 次尝试';
      panel.append(artifactContent(detail,record,label,cached));
    }
    if(records.length===history.length&&attempt){
      if(['queued','dispatching','running'].includes(status))panel.append(node('p','wf-sub','等待本次输出'));
      else if(['failed','needs_input'].includes(status))panel.append(node('p','wf-sub','本次尝试暂无输出'));
    }
    if(history.length)panel.append(artifactHistory(history,'step-history:'+step.id,'历史结果',cached));
    return panel;
  }

  const executionEventLabels={
    run_started:'工作流开始', dispatch_claimed:'开始派发', delivery_recorded:'收到投递记录',
    client_result:'收到客户端事件', repair_target_assigned:'手动安排返工', user_answer:'补充信息并重试',
    paused:'暂停运行', resumed:'继续运行', recovery_required:'重启后等待核对',
    reconciled:'已核对原客户端', timeout:'达到运行时限', runtime_error:'运行遇到问题',
    stop_requested:'请求停止', cancellation_confirmed:'客户端已确认取消',
    user_confirmed_stopped:'已确认停止', user_confirmed_writers_settled:'已确认后台任务结束',
    writers_settled:'后台任务已结束', writers_confirmation_required:'等待核对后台任务',
    executor_report_attached:'已关联验证记录', pending_step_changed:'已修改待执行步骤',
    repair_source_changed:'返工前发现工作区变化', repair_source_reconciled:'已按当前工作区准备返工',
    repair_resumed:'已自动恢复待执行的返工',
    manual_review_submitted:'提交修复后复审',manual_review_snapshot_prepared:'已冻结新快照并记录验证',
    chat_repair_submitted:'已提交修复并复审',review_evidence_submitted:'已提交补充证据',review_followup_closed:'已结束评审跟进',
  };
  const verdictLabels={passed:'评审通过',changes_requested:'评审要求修改',blocked:'评审受阻'};
  const receiptLabels={accepted:'客户端已接收',pending:'客户端忙，等待重试',unknown:'投递结果待核对',
    rejected:'客户端拒绝投递',cancelled:'已取消投递'};
  const executionTime=new Intl.DateTimeFormat('zh-CN',{
    month:'2-digit',day:'2-digit',hour:'2-digit',minute:'2-digit',second:'2-digit',hourCycle:'h23',
  });

  function timelineVerdict(attempt,artifact,status){
    if(!attempt||status!=='succeeded')return '';
    const result=artifactResult(artifact)?.result;
    const review=result?.review;
    if(result?.status!=='completed'||!review||!Array.isArray(review.findings)||!Object.hasOwn(verdictLabels,review.verdict))return '';
    if(review.verdict==='passed'&&review.findings.some(f=>['P0','P1','P2'].includes(f?.severity)))return 'changes_requested';
    return review.verdict;
  }

  function legacyEventDetails(run,events,attempts,artifacts){
    const details=new Map(),claims=new Map(),results=new Map();
    const uniqueByTime=(items,time)=>{
      const unique=new Map();
      for(const item of items){
        const at=time(item);
        if(at!=null)unique.set(at,unique.has(at)?null:item);
      }
      return unique;
    };
    const byStart=uniqueByTime(attempts,a=>a.startedAt);
    const oldClaims=uniqueByTime(events.filter(e=>!e.details&&e.kind==='dispatch_claimed'),e=>e.at);
    const explicitArtifacts=new Set(events.map(e=>e.details?.artifactId).filter(Boolean));
    let active,receipt,ambiguous=false;
    const linkResult=()=>{
      if(!active||!receipt||ambiguous||explicitArtifacts.has(active.artifactId))return;
      const artifact=artifacts.get(active.artifactId);
      if(artifact?.dispatchId!==active.dispatchId)return;
      details.set(receipt.seq,{dispatchId:active.dispatchId,artifactId:artifact.id,attemptStatus:active.status});
      results.set(active.dispatchId,receipt);
    };
    // Older events have no dispatch ID. A unique recorded start and a single
    // result event before the next claim allow attribution without guessing.
    for(const event of events){
      if(event.details||event.kind==='dispatch_claimed'){
        linkResult();
        receipt=null;
        ambiguous=false;
        active=!event.details&&oldClaims.get(event.at)===event?byStart.get(event.at):null;
        if(active){
          claims.set(active.dispatchId,event);
          details.set(event.seq,{dispatchId:active.dispatchId});
        }
      }else if(active&&event.kind==='delivery_recorded'){
        details.set(event.seq,{dispatchId:active.dispatchId});
      }else if(active&&event.kind==='client_result'){
        ambiguous=Boolean(receipt);
        receipt=event;
      }
    }
    linkResult();

    const steps=run.definition.steps,manualEvents=events.filter(e=>!e.details&&e.kind==='repair_target_assigned');
    const explicitQueues=new Set(events.map(e=>e.details?.queuedDispatchId).filter(Boolean));
    const rounds=new Map(),repairedDispatches=new Map();
    for(let index=1;index<attempts.length;index++){
      const review=attempts[index-1],next=attempts[index],step=steps[review.stepIndex];
      if(step?.role!=='review'||!run.reworks?.[step.id]||next.stepIndex>=review.stepIndex||
          step.repairTarget!==steps[next.stepIndex]?.id||
          timelineVerdict(review,artifacts.get(review.artifactId),review.status)!=='changes_requested')continue;
      const used=(rounds.get(step.id)||0)+1;
      rounds.set(step.id,used);
      if(explicitQueues.has(next.dispatchId))continue;
      const result=results.get(review.dispatchId),claim=claims.get(next.dispatchId);
      const start=result?.at??review.startedAt,end=claim?.at??next.startedAt??next.notBefore;
      const manual=manualEvents.filter(e=>start!=null&&end!=null&&e.at>=start&&e.at<=end&&
        (!result||e.seq>result.seq)&&(!claim||e.seq<claim.seq));
      const rework={used,limit:repairRoundLimit(run.definition,step)};
      const trigger=manual.length===1?manual[0]:!manual.length&&result?.at===next.notBefore?result:null;
      if(trigger){
        details.set(trigger.seq,{...details.get(trigger.seq),dispatchId:review.dispatchId,
          queuedDispatchId:next.dispatchId,rework});
      }else{
        repairedDispatches.set(next.dispatchId,rework);
      }
    }
    return {details,repairedDispatches};
  }

  function executionEventRows(run,events){
    const attempts=(run.attempts||[]).filter(a=>a.dispatchId);
    const byDispatch=new Map(attempts.map(a=>[a.dispatchId,a]));
    const artifacts=new Map((run.artifacts||[]).map(a=>[a.id,a]));
    const legacy=legacyEventDetails(run,events,attempts,artifacts);
    const seenStarts=new Set(),seenArtifacts=new Set(),rows=[];
    for(const event of events){
      const data=event.details||legacy.details.get(event.seq)||{};
      if(event.kind==='dispatch_claimed'&&data.dispatchId)seenStarts.add(data.dispatchId);
      if(data.artifactId)seenArtifacts.add(data.artifactId);
      rows.push({event,data,key:String(event.seq)});
    }
    // Attempts and artifacts still have useful records when an older event
    // cannot be correlated. In particular, don't assign ambiguous results to a receipt.
    for(const attempt of attempts){
      const {dispatchId,startedAt,artifactId}=attempt;
      if(startedAt!=null&&!seenStarts.has(dispatchId))rows.push({
        event:{at:startedAt,kind:'dispatch_claimed'},data:{dispatchId},key:'start-'+dispatchId,
      });
      if(artifactId&&!seenArtifacts.has(artifactId)&&artifacts.get(artifactId)?.dispatchId===dispatchId){
        const match=/^artifact-(\d{13})-\d+$/.exec(artifactId);
        rows.push({event:{at:match?Number(match[1]):null,kind:'client_result'},
          data:{dispatchId,artifactId,attemptStatus:attempt.status},key:'result-'+dispatchId});
      }
    }
    rows.sort((a,b)=>(a.event.at??Infinity)-(b.event.at??Infinity));
    return rows.map(({event,data,key})=>{
      const attempt=byDispatch.get(data.dispatchId),queued=byDispatch.get(data.queuedDispatchId);
      const artifact=artifacts.get(data.artifactId);
      const step=run.definition.steps[attempt?.stepIndex],nextStep=run.definition.steps[queued?.stepIndex];
      const verdict=step?.role==='review'?timelineVerdict(attempt,artifact,data.attemptStatus):'';
      const exhausted=verdict==='changes_requested'&&artifact?.id===run.lastReview&&run.reason==='rework_limit_reached';
      const reason=data.reason||(exhausted?'rework_limit_reached':'');
      const rework=data.rework||(exhausted?{used:run.reworks?.[step.id]??0,limit:repairRoundLimit(run.definition,step)}:null);
      let label=Object.hasOwn(executionEventLabels,event.kind)?executionEventLabels[event.kind]:'已记录运行事件';
      if(event.kind==='delivery_recorded'&&data.outbox)label=receiptLabels[data.outbox]||label;
      if(event.kind==='dispatch_claimed'){
        if(reason==='run_timeout')label='运行时限已用完';
        else if(attempt?.formatCorrections)label='派发格式补正';
        else if(attempt?.autoReviewResume)label='派发自动续审';
      }
      if(event.kind==='client_result'){
        if(verdict)label=verdictLabels[verdict];
        else if(artifact)label=data.attemptStatus==='succeeded'?'已收到结果':'已收到步骤反馈';
        else if(data.status==='stopped')label='客户端已结束，运行已停止';
        else if(data.status==='needs_reconcile')label='客户端连接中断，待核对';
        else if(data.attemptStatus==='failed')label='客户端执行中断';
        if(artifact&&data.previousStatus==='needs_reconcile')label='恢复后 · '+label;
      }
      if(event.kind==='stop_requested'&&data.status==='stopped')label='运行已停止';

      const attemptLabel=(a,s)=>[s?.name,a?.ordinal&&'第 '+a.ordinal+' 次'].filter(Boolean).join(' · ');
      const notes=[];
      if(queued){
        let queuedLabel='已排队';
        if(rework)queuedLabel='已安排第 '+rework.used+' / '+rework.limit+' 轮返工';
        else if(queued.formatCorrections)queuedLabel='已安排格式补正';
        else if(queued.autoReviewResume)queuedLabel='已安排自动续审';
        notes.push(queuedLabel+' · '+attemptLabel(queued,nextStep));
      }
      const legacyRework=event.kind==='dispatch_claimed'&&legacy.repairedDispatches.get(data.dispatchId);
      if(legacyRework)notes.push('第 '+legacyRework.used+' / '+legacyRework.limit+' 轮评审返工');
      const reasonText=reason&&runReasonText(reason);
      if(reason==='rework_limit_reached'){
        notes.push('返工额度已用完'+(rework?'（'+rework.used+' / '+rework.limit+'）':''));
      }else if(reason==='review_has_no_repair_target'){
        notes.push('等待指定返工步骤');
      }else if(reason&&!Object.hasOwn(manualReviewLabels,reason)&&!['correcting_result_format','run_timeout'].includes(reason)){
        notes.push(reasonText);
      }
      if(data.status==='succeeded'&&data.previousStatus)notes.push('工作流已完成');

      const row=node('li','wf-execution-event');
      if(verdict==='changes_requested'||reason||event.kind==='repair_target_assigned')row.dataset.tone='attention';
      const head=node('div','wf-execution-event-head');
      head.append(node('strong','',label));
      if(Number.isFinite(event.at)){
        const date=new Date(event.at),time=node('time','',executionTime.format(date));
        time.dateTime=date.toISOString();
        time.title=date.toLocaleString();
        head.append(time);
      }else head.append(node('span','wf-execution-event-time','时间未记录'));
      row.append(head);
      const stage=attemptLabel(attempt,step);
      if(stage)row.append(node('p','wf-execution-event-step',stage));
      for(const note of notes)row.append(node('p','wf-execution-event-note',note));
      const input=event.kind==='dispatch_claimed'?attempt:queued;
      const actions=node('div','wf-execution-event-actions');
      if(input?.prompt)actions.append(attemptInput(input,'execution-'+key,run.definition.steps[input.stepIndex]?.name));
      if(artifact){
        const output=button('结果原文',()=>showText([stage,'结果原文'].filter(Boolean).join(' · '),artifact.body),
          'wf-btn wf-run-link wf-result-action');
        output.dataset.wfFocus='execution-output-'+key;
        output.setAttribute('aria-haspopup','dialog');
        actions.append(output);
      }
      if(reasonText!==reason&&notes.includes(reasonText)){
        const technical=button('技术详情',()=>showText('事件技术详情',reason),'wf-btn wf-run-link wf-result-action');
        technical.dataset.wfFocus='execution-technical-'+key;
        technical.setAttribute('aria-haspopup','dialog');
        actions.append(technical);
      }
      if(actions.childElementCount)row.append(actions);
      return row;
    });
  }

  function runExecutionTimeline(run,previousView){
    const previous=previousView?.querySelector('.wf-execution-timeline');
    if(previous){
      previous._wfUpdateTimeline(run);
      return previous;
    }
    const panel=node('details','wf-execution-timeline'),title=node('summary');
    panel.dataset.wfDisclosure='execution-timeline';
    title.dataset.wfFocus='execution-timeline';
    title.append(resultIcon('history'),node('span','','查看执行时间线'));
    const status=node('div','wf-execution-status'),legacy=node('p','wf-execution-legacy');
    status.setAttribute('aria-live','polite');
    legacy.hidden=true;
    const list=node('ol','wf-execution-events');
    list.setAttribute('role','list');
    panel.append(title,status,legacy,list);
    const events=[];
    let displayedRevision=null,loading=false,legacyEndpoint=false,watched=run;
    const visible=()=>state.open&&panel.isConnected&&panel.open;
    async function read(){
      if(!visible()||loading||displayedRevision===watched.revision)return;
      const snapshot=watched;
      loading=true;
      if(!list.childElementCount&&!status.contains(actionOpener)){
        if(status.contains(document.activeElement))title.focus({preventScroll:true});
        status.replaceChildren(loadingStatus('正在读取执行记录…'));
      }
      list.setAttribute('aria-busy','true');
      try{
        const revision=snapshot.revision??Infinity;
        let afterSeq=events.at(-1)?.seq||0;
        while(afterSeq<revision){
          const args={runId:snapshot.id,afterSeq};
          let batch;
          try{
            batch=await api(legacyEndpoint?'legacy_events':'events',args,{background:true});
          }catch(error){
            if(desktop||legacyEndpoint||String(error?.message||error)!=='revision_missing')throw error;
            legacyEndpoint=true;
            batch=await api('legacy_events',args,{background:true});
          }
          if(!visible())return;
          if(!Array.isArray(batch))throw Error('invalid_workflow_events');
          const page=batch.filter(e=>e.seq>afterSeq&&e.seq<=revision);
          if(!page.length)break;
          events.push(...page);
          afterSeq=page.at(-1).seq;
        }
        const focused=panel.contains(document.activeElement)?focusIdentity(document.activeElement):null;
        list.replaceChildren(...executionEventRows(snapshot,events));
        displayedRevision=snapshot.revision;
        legacy.hidden=!events.some(event=>!event.details);
        legacy.textContent=legacy.hidden?'':'部分早期事件缺少派发归属或原因。';
        status.replaceChildren(...(list.childElementCount?[]:[node('p','','还没有执行记录。')]));
        if(focused?.key==='execution-retry')title.focus({preventScroll:true});
        else restoreFocus(focused);
      }catch{
        if(!visible())return;
        const retry=pendingButton('重试',read,'wf-btn wf-run-link');
        retry.dataset.wfFocus='execution-retry';
        const retrying=status.contains(document.activeElement);
        status.replaceChildren(node('p','','执行记录读取失败。'),retry);
        if(retrying)retry.focus({preventScroll:true});
      }finally{
        loading=false;
        list.removeAttribute('aria-busy');
        if(visible()&&watched.revision!==snapshot.revision)queueMicrotask(read);
      }
    }
    panel.addEventListener('toggle',()=>{if(panel.open)void read();});
    panel._wfUpdateTimeline=next=>{watched=next;if(panel.open)queueMicrotask(read);};
    return panel;
  }

  function runExpired(run){
    const timeout=run.definition.limits?.runTimeoutMs;
    return timeout>0&&Date.now()-(run.manualReview?.submittedAt??run.createdAt)>=timeout;
  }

  function runView(previousView){
    const run=state.run;if(!run){body.append(node('p','wf-empty','选择一条运行记录'));return;}
    const previousStep=previousView?.dataset.step;
    const view=node('div','wf-run-page');
    const terminal=['stopped','succeeded','failed'].includes(run.status);
    const attemptByStep=new Map();
    for(const attempt of run.attempts||[])attemptByStep.set(attempt.stepIndex,attempt);
    const rows=run.definition.steps.map((step,index)=>{
      const attempt=attemptByStep.get(index),current=index===run.currentStep&&run.status!=='succeeded';
      let status=attempt?.status||'pending';
      // A repair invalidates downstream outputs even though the old handoffs remain readable.
      if(status==='succeeded'&&index>=run.currentStep&&run.outputs&&!Object.hasOwn(run.outputs,step.id))status='rerun';
      if(current){
        if(['needs_reconcile','stopping'].includes(run.status)||run.status==='needs_input'&&status!=='failed')status=run.status;
        if(terminal&&['running','dispatching','queued','cancel_requested'].includes(status))status=run.status;
      }
      return {step,attempt,current,status};
    });
    const manualRepair=run.status==='needs_input'&&run.reason==='review_has_no_repair_target'&&rows[run.currentStep]?.step.role==='review';
    const exhaustedReview=run.reason==='rework_limit_reached'&&rows[run.currentStep]?.step.role==='review';
    const awaitingReviewDecision=exhaustedReview&&run.status==='needs_input';
    const manualReviewFinished=run.status==='stopped'&&run.manualReview&&Object.hasOwn(manualReviewLabels,run.reason);
    const stoppedAfterReview=run.status==='stopped'&&!run.reviewFollowupClosed
      &&(exhaustedReview||run.manualReview||run.reason==='review_has_no_repair_target')&&run.reason!=='manual_review_passed';
    const blockedReview=stoppedAfterReview&&run.reason==='manual_review_blocked';
    const needsReviewEvidence=run.status==='needs_input'&&rows[run.currentStep]?.step.role==='review'
      && reviewResult(run,rows[run.currentStep].step,rows[run.currentStep].attempt).verdict==='blocked';
    const retryPreparation=run.status==='needs_input'&&run.manualReview?.snapshotPending;
    pruneAnsweredDrafts(run);
    const question=answerIdentity(run),expired=runExpired(run),canAnswer=run.status==='needs_input'&&!expired&&!manualRepair&&!retryPreparation;state.answer=answerDrafts.get(question)?.text||'';
    const backgroundStopPrompt='请先在电脑上检查本次运行的 AI 会话，以及它启动的终端命令和后台程序。确认它们都已停止，避免其他自动任务同时修改文件。';
    let writerCheck;
    if(terminal&&run.writerCheck==='checking'){
      writerCheck=node('p','wf-sub','正在检查后台任务是否已停止…');
    }else if(terminal&&(run.writerCheck==null||run.writerCheck==='needs_confirmation')){
      writerCheck=button('确认后台任务已停止',()=>{
        if(window.confirm(backgroundStopPrompt))return control('confirm_writers_stopped');
      });
      writerCheck.dataset.wfFocus='confirm-writers-stopped';
    }
    const currentStatus=rows[run.currentStep]?.status;
    let phase=run.status;
    if(phase==='running')phase=['running','dispatching'].includes(currentStatus)?currentStatus:'queued';
    view.dataset.status=run.status;
    view.dataset.phase=phase;
    view.dataset.step=String(run.currentStep);
    view.dataset.writerCheck=run.writerCheck??'';
    if(run.revision!=null)view.dataset.revision=String(run.revision);
    view.toggleAttribute('data-terminal',terminal);
    view.toggleAttribute('data-expired',expired);
    if(previousStep!=null&&Number(previousStep)!==run.currentStep)view.dataset.stepChange=Number(previousStep)<run.currentStep?'forward':'back';
    body.append(view);
    const conversations = runSessionLinks(run, rows);
    view.append(runTaskSummary(run));
    if(awaitingReviewDecision)view.append(exhaustedReviewView(run,rows[run.currentStep],question,expired));
    else{
      view.append(runOverview(run,rows,phase,terminal));
      if(manualReviewFinished)view.append(manualReviewOutcome(run,rows[run.currentStep],question));
      if(manualRepair)view.append(reviewRepairPanel(run,expired));
      else if(blockedReview){
        if(writerCheck)view.append(writerCheck);
        else view.append(reviewEvidenceField(run.id,run.lastReview,(label,fn,parent)=>{
          const submit=button(label,()=>busy(fn),'wf-btn wf-primary');
          parent.append(submit);
        },async text=>{
          const updated=await answerChatQuestion({id:run.id,repairChat:{revision:run.revision}},text,false);
          applyRunReceipt(updated,run.id);
        }));
      }else if(stoppedAfterReview){
        if(run.manualReview&&!manualReviewFinished&&run.reason&&run.reason!=='manual_review_preparing')view.append(runReasonNotice(run));
        view.append(reviewHandoff(run,rows,writerCheck));
      }else if(run.reason&&!manualReviewFinished&&run.reason!=='manual_review_preparing')view.append(runReasonNotice(run));
    }
    if (conversations) view.append(conversations);
    const pauseNote=run.status==='paused'&&['running','dispatching'].includes(currentStatus)
      ?node('p','wf-sub wf-run-pause-note','后续步骤已暂停。要中断当前步骤，请选择“停止并接管”。'):null;
    if(desktop&&pauseNote)view.append(pauseNote);

    const actions=node('div',desktop?'wf-row':'wf-run-actions');
    if(run.status==='running'||run.status==='paused'){
      const paused=run.status==='paused';
      const toggle=button(paused?'继续':'暂停',()=>control(paused?'resume':'pause'),paused?'wf-btn wf-primary':'wf-btn');
      if(!desktop)toggle.dataset.wfFocus='run-toggle';
      actions.append(toggle);
    }
    if(!terminal&&!awaitingReviewDecision)actions.append(button('停止并接管',()=>control('takeover'),desktop?'wf-btn':'wf-btn wf-run-stop'));
    if(run.lastReview&&(stoppedAfterReview||manualRepair||awaitingReviewDecision||needsReviewEvidence)){
      actions.append(button('结束跟进',()=>control('finish_review_followup')));
    }
    // Closing review follow-up does not attest that its background writers stopped.
    if(writerCheck&&!stoppedAfterReview)(run.writerCheck==='checking'?view:actions).append(writerCheck);
    const latestOutbox=run.attempts?.at(-1)?.outbox;
    const reconcileBeforeStop=run.status==='stopping'&&latestOutbox==='unknown'&&!run.manualReview?.snapshotPending;
    if(run.status==='needs_reconcile'||reconcileBeforeStop){
      const reconcile=button('核对原客户端',()=>control('reconcile'),desktop?'wf-btn':'wf-btn wf-run-reconcile');
      reconcile.dataset.wfFocus='run-reconcile';
      if(desktop)actions.append(reconcile);else actions.prepend(reconcile);
    }
    if(['needs_reconcile','stopping'].includes(run.status)&&!run.manualReview?.snapshotPending){const confirm=button('我已核对：确已停止',()=>{if(window.confirm(backgroundStopPrompt+'确认后会解除会话占用。'))return control('confirm_stopped');},'wf-btn wf-danger');confirm.disabled=latestOutbox==='dispatching';if(confirm.disabled)confirm.title='等待当前投递完成后才能确认停止';actions.append(confirm);}
    const exportButton=runExportButton(run);
    if(desktop)actions.append(exportButton);
    if(actions.childElementCount&&(desktop||!canAnswer))view.append(actions);
    if(!desktop&&pauseNote)view.append(pauseNote);

    if(run.status==='needs_input'&&!manualRepair&&!awaitingReviewDecision){
      if(expired)view.append(node('p','wf-reason',run.manualReview
        ?'已超过本次复审时限。停止这次复审后，可在原运行重新提交。'
        :'已超过总运行时限。请停止并接管，然后从模板新建运行。'));
      else if(retryPreparation)view.append(button('重试准备复审',()=>control('retry'),'wf-btn wf-primary'));
      else{
        const answer=desktop?view:node('section','wf-run-answer');
        const input=field('补充信息或处理说明',state.answer,v=>{writeAnswer(run,question,v);submit.disabled=!v.trim();},true);
        input.querySelector('textarea').dataset.wfAnswer='';
        const submit=button('提交并重试当前步骤',()=>control('answer',question),'wf-btn wf-primary');
        submit.disabled=!state.answer.trim();
        answer.append(input,node('p','wf-sub','提交会重新执行当前步骤，请先查看已有结果和验证日志。'),submit);
        if(!desktop)view.append(answer,actions);
      }
    }
    const retained=[...answerDrafts].filter(([key,draft])=>draft.runId===run.id&&(!canAnswer||key!==question));
    if(retained.length){
      const archive=node('section','wf-answer-drafts'),note=node('p','wf-sub','之前未发送的补充信息已保留，不会自动提交到新问题。');note.setAttribute('role','status');note.tabIndex=-1;archive.append(note);
      for(const [key,draft] of retained){
        const detail=node('details');detail.dataset.wfDisclosure='draft-'+key;
        const summary=node('summary','','保留的补充信息 · 步骤 '+(draft.step+1));
        detail.append(summary,copyButton('复制内容',draft.text));
        renderWhenOpened(detail,()=>summary.after(markdownView(draft.text)));
        if(canAnswer)detail.append(button('追加到当前输入',()=>{
          const current=answerDrafts.get(question)?.text||'';
          writeAnswer(run,question,current?current+'\n\n'+draft.text:draft.text);
          answerDrafts.delete(key);render();
          const input=body.querySelector('[data-wf-answer]'),retry=input?.closest('.wf-review-retry');
          if(retry)retry.open=true;
          input?.focus();input?.scrollIntoView({block:'center'});
        }));
        archive.append(detail);
      }
      view.append(archive);
    }
    view.append(runExecutionTimeline(run,previousView),runTimeline(run,rows,previousView));
    if(desktop&&run.runWorkspace)view.append(node('p','wf-sub',run.definition.branch?'开发分支 '+run.definition.branch+' · '+run.runWorkspace:'运行目录：'+run.runWorkspace));
    if(run.codeSnapshotId&&!awaitingReviewDecision){
      const target=desktop?view:node('section','wf-run-results');
      if(!desktop){target.append(node('h3','','代码验证'));view.append(target);}
      appendRunVerification(target,run);
    }
    if(!desktop)view.append(phoneRunInfo(run,exportButton));
  }
  function armPhoneHistory(){if(desktop||phoneHistoryActive)return;const previous={...history.state};if(previous.lingerWorkflow){delete previous.lingerWorkflow;history.replaceState(previous,'',location.href);}history.pushState({...previous,lingerWorkflow:true},'',location.href);phoneHistoryActive=true;}
  function phoneBack(){if(openedFromConversation||openingRun){close();return;}if(!canLeaveDraft())return;if(state.mode==='edit'&&draftBaseline)setDefinition(JSON.parse(draftBaseline));state.phoneScreen='list';clearError();render();root.querySelector('[data-wf-tab].on')?.focus();}
  function syncPhoneViewport(){
    if(desktop||!root||root.hidden)return;
    const viewport=window.visualViewport;
    if(viewport&&viewport.scale===1){root.style.setProperty('--wf-viewport-height',viewport.height+'px');root.style.setProperty('--wf-viewport-top',viewport.offsetTop+'px');}
    else{root.style.removeProperty('--wf-viewport-height');root.style.removeProperty('--wf-viewport-top');}
  }
  function runHistoryItem(run){
    const item=button('',()=>{
      if(!canLeaveDraft())return;
      state.run=state.runs.find(entry=>entry.id===run.id)||run;
      state.mode='run';
      state.phoneScreen='detail';
      clearError();
      render();
    },'wf-nav-item');
    item.dataset.wfFocus='run-history:'+run.id;
    if(state.mode==='run'&&run.id===state.run?.id)item.setAttribute('aria-current','page');
    item.title=[runTaskTitle(run),run.requirement].filter(Boolean).join('\n');
    item.append(
      node('span','wf-nav-task',runTaskTitle(run)),
      node('small','wf-nav-meta',run.definition.name+' · '+(run.reviewFollowupClosed?'已结束跟进':manualReviewLabels[run.reason]||names[run.status]||run.status))
    );
    const step=run.definition.steps[run.currentStep];
    let context='';
    if(run.status==='running'&&step)context='第 '+(run.currentStep+1)+'/'+run.definition.steps.length+' 步 · '+step.name;
    else if(['needs_input','needs_reconcile','failed','paused'].includes(run.status)&&run.reason)context=runReasonText(run.reason);
    else if(run.status==='needs_input')context=step?'请查看「'+step.name+'」并补充信息。':'请打开记录处理。';
    if(context)item.append(node('span','wf-history-context',context));
    if(run.createdAt)item.append(node('small','wf-nav-meta','发起时间 '+new Date(run.createdAt).toLocaleString()));
    return item;
  }

  function renderRunHistory(history){
    if(!history)return;
    const focus=history.contains(document.activeElement)?focusIdentity(document.activeElement):null;
    const rows=document.createDocumentFragment();
    if(desktop)rows.append(node('h3','','运行记录'));
    if(runSyncLost){
      const note=node('p','wf-sub wf-history-stale','同步中断，当前显示上次的运行记录。');
      note.setAttribute('role','status');
      rows.append(note);
    }
    for(const run of state.runs)rows.append(runHistoryItem(run));
    if(!state.runs.length)rows.append(node('p','wf-sub','还没有运行记录'));
    history.replaceChildren(rows);
    if(focus)restoreFocus(focus);
  }

  function syncBusyControls(){
    for(const control of root.querySelectorAll('button,input,textarea,select')){
      if(state.busy&&!control.disabled){
        control.dataset.wfBusyDisabled='';
        control.disabled=true;
      }else if(!state.busy&&Object.hasOwn(control.dataset,'wfBusyDisabled')){
        control.disabled=false;
        delete control.dataset.wfBusyDisabled;
      }
    }
  }

  function render(keepRunDetail=false){
    if(!root||!state.open)return;
    const key=(desktop?'':state.phoneScreen+':'+state.phoneTab+':')+state.mode+':'+(state.mode==='run'?state.run?.id:state.definition?.id),same=body.dataset.wfView===key;
    const previousView=same?body.querySelector('.wf-run-page'):null;
    // A poll can change the writer check or cross a deadline without a new run revision.
    const keepBody=keepRunDetail===true&&previousView&&state.run.revision!=null
      &&previousView.dataset.revision===String(state.run.revision)
      &&previousView.dataset.writerCheck===(state.run.writerCheck??'')
      &&previousView.hasAttribute('data-expired')===runExpired(state.run);
    const scroll=body.scrollTop,navScroll=nav.scrollTop,expanded=same?[...body.querySelectorAll('details[open][data-wf-disclosure]')].map(n=>n.dataset.wfDisclosure):[];
    const active=document.activeElement,focus=focusIdentity(active);
    root.querySelector('.wf-editor-actions')?.remove();nav.replaceChildren();if(!keepBody)body.replaceChildren();body.dataset.wfView=key;root.dataset.wfMode=state.mode;
    nav.hidden=!desktop&&state.phoneScreen==='detail';root.dataset.phoneScreen=state.phoneScreen;const back=root.querySelector('[data-wf-back]');if(back){back.hidden=state.phoneScreen!=='detail';root.querySelector('.wf-toolbar h1').textContent=state.phoneScreen==='list'?'工作流':state.mode==='run'?'运行详情':'编辑模板';}
    if(openingRun){
      body.append(loadingStatus('正在加载运行详情…','wf-empty'));
    }else if(!state.catalog){
      nav.append(node('p','wf-sub',state.loading?'正在加载模板与运行记录…':'工作流暂未加载'));
      if(state.loading)body.append(loadingStatus('正在加载工作流…','wf-empty'));
      else body.append(node('p','wf-empty','加载失败，请点击顶部「重试」'));
    }else{
    const templates=node('section');templates.append(node('h3','','工作流模板'));templates.append(button('新建模板',templatePicker,'wf-btn wf-new-template'));for(const d of state.templates){const item=button(d.name,()=>{if(!canLeaveDraft())return;setDefinition(d);state.mode='edit';state.phoneScreen='detail';clearError();render();},'wf-nav-item');item.append(node('small','wf-nav-meta',d.steps.length+' 个步骤'));if(state.mode==='edit'&&d.id===state.definition?.id)item.setAttribute('aria-current','page');templates.append(item);}nav.append(templates);
    const history=node('section','wf-history');
    renderRunHistory(history);
    if(!state.templates.length&&desktop)templates.append(node('p','wf-sub','从模板开始，保存你的常用流程。'));
    nav.append(history);
    if(!desktop&&state.phoneScreen==='list'){
      nav.replaceChildren();nav.classList.add('wf-phone-tabs');nav.dataset.activeTab=state.phoneTab;
      for(const [id,label] of [['templates','模板'],['runs','运行']]){
        const tab=button(label,()=>{
          if(state.phoneTab===id)return;
          state.phoneTab=id;
          render();
          if(id==='runs')return refreshRun();
        },'wf-tab'+(state.phoneTab===id?' on':''));
        tab.dataset.wfTab=id;tab.setAttribute('aria-pressed',String(state.phoneTab===id));nav.append(tab);
      }
      const showingTemplates=state.phoneTab==='templates',section=showingTemplates?templates:history;
      section.classList.add('wf-phone-list');
      const intro=node('div','wf-library-intro'),heading=node('h2','',showingTemplates?'你的工作流':'运行记录');
      heading.id='wf-phone-list-title';
      section.setAttribute('aria-labelledby',heading.id);
      intro.append(heading);
      if(showingTemplates)intro.append(node('p','wf-sub','选择起点，安排交接，填写任务后运行。'));
      body.append(intro,section);
      if(showingTemplates&&!state.templates.length)body.append(node('p','wf-empty','还没有模板，点「新建模板」即可开始'));
    }else if(state.mode==='run'){if(!keepBody)runView(previousView);}else editor();
    }
    syncBusyControls();
    updateStatus();
    syncRunSignal(body.querySelector('.wf-run-page'));
    for(const detail of body.querySelectorAll('details[data-wf-disclosure]'))detail.open=same?expanded.includes(detail.dataset.wfDisclosure):detail.dataset.wfDefaultOpen==='true';
    syncTaskPreview();
    body.scrollTop=same?scroll:0;nav.scrollTop=navScroll;
    if(focus&&document.activeElement!==active){
      restoreFocus(focus);
      if(focus.key==='confirm-writers-stopped'&&state.run?.writerCheck==='confirmed'&&!root.contains(document.activeElement)){
        refreshControl.focus({preventScroll:true});
      }
    }
    window.lingerInteractions?.view?.(body,key,{initial:false,direction:key.startsWith('list:')?-1:1});
    if(state.error)showError(state.error);
  }
  function updateStatus(){
    const pending=state.busy||state.loading||!!openingRun;
    body.parentElement.setAttribute('aria-busy',String(pending));
    const trigger=document.getElementById('workflow-launch');
    if(trigger)trigger.disabled=state.busy;
    const phase=refreshFeedback;
    // Keep keyboard focus on the refresh action when a request is pending.
    refreshControl.setAttribute('aria-disabled',String(pending));
    if(refreshControl.dataset.state===phase)return;
    const {name,announcement}=refreshStates[phase];
    refreshControl.dataset.state=phase;
    refreshControl.setAttribute('aria-label',name);
    refreshControl.setAttribute('aria-busy',String(phase==='loading'));
    refreshControl.title=name;
    refreshAnnouncement.textContent=announcement||'';
  }
  function resetRefreshFeedback(){
    clearTimeout(refreshSuccessTimer);
    refreshFeedback='idle';
  }
  function refreshRun(fromEvent=false){
    if(!state.open)return;
    if(!desktop){
      const visible=state.phoneScreen==='list'?state.phoneTab==='runs':state.mode==='run';
      if(!visible)return;
    }
    if(refreshPending||state.busy){
      if(fromEvent)eventRefreshQueued=true;
      return;
    }
    return refresh(true,{background:true});
  }
  function workflowEvent(){return refreshRun(true);}
  function flushEventRefresh(){if(eventRefreshQueued&&!refreshPending&&!state.busy){eventRefreshQueued=false;queueMicrotask(workflowEvent);}}
  async function boundedWorkflowRequest(request,timeoutMs,timeoutMessage){
    const controller=new AbortController();
    let timer;
    const deadline=new Promise((_,reject)=>{
      timer=setTimeout(()=>{
        reject(Object.assign(Error(timeoutMessage),{workflowDeadline:true}));
        controller.abort();
      },timeoutMs);
    });
    try{
      // Native IPC cannot be aborted. Racing its reply still releases the
      // caller and drops any late result.
      return await Promise.race([request(controller.signal),deadline]);
    }finally{clearTimeout(timer);}
  }
  function readWorkflowOverview(runsOnly,background){
    return boundedWorkflowRequest(async signal=>{
      const options={background,signal};
      if(runsOnly)return {runs:await api('runs',undefined,options)};
      if(!desktop)return api('overview',undefined,options);
      const [templates,runs,catalog]=await Promise.all([api('list'),api('runs'),api('catalog')]);
      return {templates,runs,catalog};
    },15000,'读取工作流状态超时，请稍后重试。');
  }
  async function refresh(draw=true,{background=false,manual=false}={}){
    const ticket=++state.ticket;
    const foreground=draw&&!background;
    refreshPending=true;
    if(foreground){
      resetRefreshFeedback();
      state.loading=true;
      clearError();
      if(manual)refreshFeedback='loading';
      updateStatus();
      if(!state.catalog)render();
    }
    let refreshed=false,runContextChanged=false,historyChanged=false;
    try{
      const runsOnly=background&&!!state.catalog;
      const {templates,runs:incomingRuns,catalog}=await readWorkflowOverview(runsOnly,background);
      if(ticket!==state.ticket)return false;
      // A current request can still carry an older persisted snapshot.
      // Preserve known execution revisions without suppressing same-revision metadata.
      const knownRuns=new Map(state.runs.map(run=>[run.id,run]));
      if(state.run&&(!knownRuns.has(state.run.id)||state.run.revision>knownRuns.get(state.run.id).revision)){
        knownRuns.set(state.run.id,state.run);
      }
      const runs=incomingRuns.map(run=>{
        const known=knownRuns.get(run.id);
        return known&&known.revision>run.revision?known:run;
      });
      historyChanged=runSyncLost||runs.length!==state.runs.length||runs.some((run,i)=>{
        const previous=state.runs[i];
        return run.id!==previous.id||run.revision==null||run.revision!==previous.revision||
          run.status!==previous.status||run.taskTitle!==previous.taskTitle;
      });
      runSyncLost=false;
      state.runs=runs;
      if(answerDrafts.size)for(const run of runs)pruneAnsweredDrafts(run);
      if(state.run){const latest=runs.find(r=>r.id===state.run.id);if(latest){runContextChanged=state.run.status!==latest.status||answerIdentity(state.run)!==answerIdentity(latest);state.run=latest;}}
      if(!runsOnly){
        state.templates=templates;state.catalog=catalog;
        const editing=root?.contains(document.activeElement)&&['INPUT','TEXTAREA'].includes(document.activeElement.tagName);
        if(state.mode==='edit'&&state.definition?.revision&&!editing&&state.invalidVerification==null&&JSON.stringify(state.definition)===draftBaseline){
          const latest=templates.find(d=>d.id===state.definition.id);
          if(latest&&latest.revision!==state.definition.revision)setDefinition(latest);
          else if(!latest){state.definition=null;draftBaseline='';if(!desktop)state.phoneScreen='list';}
        }
        if(!state.definition&&templates.length)setDefinition(templates[0]);
      }
      refreshed=true;
      return true;
    }catch(error){
      if(ticket!==state.ticket)return false;
      if(!runSyncLost){
        runSyncLost=true;
        renderRunHistory(root.querySelector('.wf-history'));
      }
      syncRunSignal(body.querySelector('.wf-run-page'));
      if(background)return false;
      throw Object.assign(new Error(String(error?.message||error)),{wfRefreshTicket:ticket});
    }finally{
      if(ticket===state.ticket){
        refreshPending=false;
        if(state.loading){
          state.loading=false;
          if(foreground&&!refreshed)refreshFeedback='error';
          else if(foreground&&manual){
            refreshFeedback='success';
            refreshSuccessTimer=setTimeout(()=>{
              refreshFeedback='idle';
              updateStatus();
            },1000);
          }else if(refreshFeedback==='loading')refreshFeedback='idle';
          updateStatus();
        }
        if(draw&&!state.busy&&(refreshed||!background)){
          const editing=root?.contains(document.activeElement)&&['INPUT','TEXTAREA'].includes(document.activeElement.tagName);
          const showingRun=state.mode==='run'&&(desktop||state.phoneScreen==='detail');
          const runChanged=showingRun&&runContextChanged;
          if((background&&!showingRun)||(editing&&!runChanged)){
            if(historyChanged)renderRunHistory(root.querySelector('.wf-history'));
            syncRunSignal(body.querySelector('.wf-run-page'));
          }else render(background&&!runContextChanged);
          if(editing&&runChanged){
            const target=body.querySelector('.wf-answer-drafts [role="status"]')||body.querySelector('.wf-status');
            target?.setAttribute('tabindex','-1');
            target?.focus({preventScroll:true});
            target?.scrollIntoView({block:'nearest'});
          }
        }
        flushEventRefresh();
      }
    }
  }
  async function open({skipTemplatePicker=false}={}){
    if(state.open||state.busy)return;
    if(phoneHistoryClosing){phoneHistoryReopen=true;return;}
    const generation=++openGeneration;
    previousFocus=document.activeElement;state.open=true;state.loading=true;root.hidden=false;armPhoneHistory();syncPhoneViewport();document.body.classList.add('wf-open');clearError();render();root.querySelector('[data-wf-close]').focus();
    window.lingerInteractions?.reveal?.(root.querySelector('.wf-panel'));
    try{const refreshed=await refresh();if(!state.open||generation!==openGeneration)return;if(refreshed&&!skipTemplatePicker&&!state.definition&&desktop&&state.catalog?.templates.length)templatePicker();}catch(error){if(state.open&&generation===openGeneration)showError(error);}
    if(!state.open||generation!==openGeneration)return;
    clearInterval(refreshTimer);if(!desktop||!eventId)refreshTimer=setInterval(refreshRun,2000);
    clearInterval(linkTimer);
    linkTimer = setInterval(() => refreshSessionLinks(body.querySelector('.sl-run-links[open]')), 2200);
  }
  let linkTimer;
  async function openRun(id, { fromConversation = false } = {}) {
    if (!canLeaveDraft()) return;
    const wasOpen = state.open;
    const request = openingRun = {};
    const load = open({skipTemplatePicker:true});
    const generation = openGeneration;
    const current = () => openingRun === request && state.open && generation === openGeneration;
    if(wasOpen){clearError();render();}
    try {
      await load;
      if (!current()) return;
      const listed=()=>state.runs.find(row=>row.id===id);
      let run=listed();
      if(!run){
        try{run=await readWorkflowRun(id);}
        catch(error){
          if(!current())return;
          run=listed();
          if(!run)throw error;
        }
      }
      if(!current())return;
      // An overview read may already contain a newer revision by the time
      // an older exact lookup returns. Do not revive its obsolete controls.
      const latest=listed();
      if(latest&&(run?.id!==id||(latest.revision??-1)>=(run.revision??-1)))run=latest;
      if(run?.id!==id)throw Error('未找到这条工作流运行记录。');
      state.run = run;
      state.mode = 'run';
      state.phoneScreen = 'detail';
      openedFromConversation = fromConversation;
      clearError();
    } catch (error) {
      if (current()) showError(error);
    } finally {
      if (openingRun === request) {
        openingRun = null;
        if (state.open && generation === openGeneration) render();
      }
    }
  }
  function close() {
    if (!state.open) { phoneHistoryReopen = false; return false; }
    if (!canLeaveDraft()) return false;
    if (state.mode === 'edit' && draftBaseline) setDefinition(JSON.parse(draftBaseline));
    openGeneration++;
    state.ticket++;
    state.loading = false;
    refreshPending = false;
    resetRefreshFeedback();
    eventRefreshQueued = false;
    state.open = false;
    openingRun = null;
    openedFromConversation = false;
    if (phoneHistoryActive) {
      phoneHistoryActive = false;
      phoneHistoryClosing = true;
      history.back();
    }
    root.hidden = true;
    updateStatus();
    document.body.classList.remove('wf-open');
    clearInterval(refreshTimer);
    clearInterval(linkTimer);
    dismissPopups();
    previousFocus?.focus();
    return true;
  }
  function closeForNavigation(next) {
    if (state.busy) return null;
    if (state.open && !close()) return false;
    if (phoneHistoryClosing) phoneAfterClose = next;
    else next();
    return true;
  }
  function createRefreshControl(){
    const control=button('',()=>{
      if(state.loading||state.busy)return;
      return refresh(true,{manual:true});
    },'wf-btn wf-refresh');
    control.dataset.wfRefresh='';
    const icon=node('span','wf-refresh-icon');
    icon.setAttribute('aria-hidden','true');
    icon.innerHTML=`
      <svg class="wf-refresh-idle" viewBox="0 0 24 24"><path d="M20 11a8 8 0 1 1-2.35-5.65L20 8m0-5v5h-5"/></svg>
      <svg class="wf-refresh-success" viewBox="0 0 24 24"><path d="m5.5 12 4 4L18.5 7"/></svg>
      <svg class="wf-refresh-error" viewBox="0 0 24 24"><circle cx="12" cy="12" r="8"/><path d="M12 8v4.5m0 3.35v.15"/></svg>`;
    const copy=node('span','wf-refresh-copy');
    copy.setAttribute('aria-hidden','true');
    for(const [phase,{label}] of Object.entries(refreshStates)){
      copy.append(node('span','wf-refresh-'+phase,label));
    }
    control.append(icon,copy);
    return control;
  }
  function mount(){
    root=node('section','wf-overlay');root.id='linger-workflows';root.dataset.wfClient=desktop?'desktop':'phone';root.hidden=true;root.setAttribute('role','dialog');root.setAttribute('aria-modal','true');root.setAttribute('aria-label','会话工作流');
    const panel=node('div','wf-panel'),head=node('header','wf-toolbar'),actions=node('div','wf-toolbar-actions');
    refreshControl=createRefreshControl();
    const closeButton=button('关闭',close);
    closeButton.dataset.wfClose='';
    actions.append(refreshControl,closeButton);
    head.append(node('h1','','会话工作流'),actions);
    refreshAnnouncement=node('span','wf-sr-only wf-refresh-announcement');
    refreshAnnouncement.setAttribute('role','status');
    runAnnouncement=node('span','wf-sr-only');
    runAnnouncement.setAttribute('role','status');
    runAnnouncement.setAttribute('aria-atomic','true');
    panel.append(refreshAnnouncement,runAnnouncement);
    if(!desktop){const back=button('‹ 返回',phoneBack,'wf-btn wf-back');back.dataset.wfBack='';back.hidden=true;head.prepend(back);}panel.append(head);notice=node('div','wf-notice');notice.hidden=true;panel.append(notice);const columns=node('div','wf-columns');nav=node('nav','wf-nav');nav.setAttribute('aria-label','模板与运行记录');body=node('main','wf-body');columns.append(nav,body);panel.append(columns);root.append(panel);document.body.append(root);if(!desktop){window.visualViewport?.addEventListener('resize',syncPhoneViewport);window.visualViewport?.addEventListener('scroll',syncPhoneViewport);window.addEventListener('resize',syncPhoneViewport);}
    if(!desktop){
      window.addEventListener('popstate',event=>{
        if(phoneHistoryClosing){
          phoneHistoryClosing=false;event.stopImmediatePropagation();
          const next=phoneAfterClose,reopen=phoneHistoryReopen;
          phoneAfterClose=null;phoneHistoryReopen=false;
          if(next)next();else if(reopen)open();
          return;
        }
        if(!state.open||!phoneHistoryActive)return;
        event.stopImmediatePropagation();phoneHistoryActive=false;
        const popups=root.querySelectorAll('.wf-reader,.wf-picker,.wf-menu'),popup=popups[popups.length-1];
        if(popup)requestDismiss(popup);else if(state.phoneScreen==='detail')phoneBack();else close();
        if(state.open)armPhoneHistory();
      },true);
      window.addEventListener('beforeunload',event=>{if([...answerDrafts.values()].some(d=>d.text.trim())||state.open&&state.mode==='edit'&&state.definition&&(JSON.stringify(state.definition)!==draftBaseline||state.invalidVerification!=null)){event.preventDefault();event.returnValue='';}});
    }
    if(window.ResizeObserver)new ResizeObserver(syncTaskPreview).observe(body);
    document.fonts?.ready.then(syncTaskPreview);
    // Desktop opens workflows from the new-session menu; this launcher is for phones.
    const mobileBar=document.querySelector('#list-screen .search-row');if(mobileBar&&!document.getElementById('workflow-launch')){launcher=button('工作流',open,'text-btn');launcher.id='workflow-launch';launcher.setAttribute('aria-haspopup','dialog');launcher.setAttribute('aria-controls','linger-workflows');mobileBar.append(launcher);}
    root.addEventListener('pointerdown',event=>{
      if(state.busy)return;
      if(event.target===root){const popups=root.querySelectorAll('.wf-reader,.wf-picker'),popup=popups[popups.length-1];if(popup){event.preventDefault();requestDismiss(popup);return;}}
      root.querySelectorAll('.wf-menu').forEach(menu=>{if(!menu.parentElement.contains(event.target))dismiss(menu);});
    });
    root.addEventListener('keydown',event=>{
      // Escape/Tab can belong to the input method's candidate picker.
      if((event.isComposing||event.keyCode===229)&&(event.key==='Escape'||event.key==='Tab')){
        event.stopPropagation();
        return;
      }
      const topPopup=()=>[...root.querySelectorAll('.wf-reader,.wf-picker,.wf-menu')].at(-1);
      const popup=topPopup();
      if(event.key==='Escape'){
        event.preventDefault();
        if(popup){event.stopPropagation();requestDismiss(popup);}
        else if(!desktop&&state.phoneScreen==='detail')phoneBack();
        else close();
        return;
      }
      if(event.key!=='Tab')return;
      if(state.busy){event.preventDefault();return;}
      // A listbox is part of the form, not a nested modal. Leave it from
      // the trigger's position, even if choices are still loading.
      const leavingMenu=popup?.classList.contains('wf-menu');
      if(leavingMenu)dismiss(popup);
      const scope=topPopup()||root;
      const focusable=[...scope.querySelectorAll('button,input,textarea,select,summary,a[href],[tabindex]')]
        .filter(n=>n.tabIndex>=0&&!n.matches(':disabled')&&!n.closest('[inert]')&&n.getClientRects().length);
      if(!focusable.length)return;
      const direction=event.shiftKey?-1:1,index=focusable.indexOf(document.activeElement);
      const outside=!scope.contains(document.activeElement);
      if(leavingMenu||outside||index===(event.shiftKey?0:focusable.length-1)){
        event.preventDefault();
        const next=index<0?(event.shiftKey?focusable.length-1:0):(index+direction+focusable.length)%focusable.length;
        focusable[next].focus();
      }
    });
    if (desktop && window.__TAURI_INTERNALS__.transformCallback) {
      const handler = window.__TAURI_INTERNALS__.transformCallback(workflowEvent);
      Promise.all(['workflow:event', 'workflow:title-changed'].map(event =>
        window.__TAURI_INTERNALS__.invoke('plugin:event|listen', { event, target: {kind:'Any'}, handler })))
        .then(([id]) => { eventId = id; })
        .catch(() => { clearInterval(refreshTimer); if (state.open) refreshTimer = setInterval(refreshRun, 2000); });
    }
  }
  window.lingerWorkflows={open,openRun,close,closeForNavigation,state,refresh,reviewChecklist,renderChatRepair,submitChatRepair,chatQuestion,answerChatQuestion,chatFeedback,
    prepareAccountSwitch:()=>!chatRequests&&!state.busy&&!state.loading&&canLeaveDraft(),
    resetAccount(){if(desktop)return;chatAccount++;const chat=document.getElementById('workflow-chat-repair');if(chat)renderChatRepair(chat,null,[]);openGeneration++;openingRun=null;state.ticket++;state.open=false;state.busy=false;state.loading=false;refreshPending=false;resetRefreshFeedback();clearInterval(refreshTimer);phoneHistoryActive=false;phoneHistoryClosing=false;phoneHistoryReopen=false;phoneAfterClose=null;answerDrafts.clear();repairInstructions.clear();evidenceDrafts.clear();modelCatalogs.clear();Object.assign(state,{templates:[],runs:[],sessions:[],catalog:null,definition:null,run:null,error:'',requirement:'',taskTitle:'',answer:''});draftBaseline='';if(root){root.hidden=true;updateStatus();dismissPopups();body?.replaceChildren();nav?.replaceChildren();}document.body.classList.remove('wf-open');},
get handlesHistory(){return !desktop&&(state.open||phoneHistoryClosing);}};
  if(document.readyState==='loading')document.addEventListener('DOMContentLoaded',mount,{once:true});else mount();
})();
