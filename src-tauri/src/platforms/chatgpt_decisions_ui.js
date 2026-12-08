// Uses the running local manager. It never creates a second app-server or sends
// an ordinary chat message in place of a structured decision response.
(async ({ op = 'read', threadIds = [], threadId, requestId, kind, action, answers = [], asyncOnlyThreadIds = [], expectedOwner, expectedRevision }, injectedManager) => {
  // A conversation window can see the host's other cached threads too. Only
  // the ordinary main window should report requests outside its opening route.
  const page = window.location && new URL(window.location.href);
  const routes = page ? [...page.searchParams]
    .filter(([key]) => key.toLowerCase() === 'initialroute').map(([, route]) => route) : [];
  if (page && page.pathname !== '/index.html') routes.push(page.pathname);
  const inWindow = id => routes.every(route => route.split(/[?#]/, 1)[0].replace(/\/+$/, '') === '/local/' + id);
  if (op !== 'read' && !inWindow(threadId)) {
    if (op === 'inspect') return {state:'unknown', authoritative:false, connected:false};
    throw Error('[decision_not_sent] 原窗口的会话已改变，请重新核对');
  }
  const submitter = value => typeof value === 'function' && [
    'getTurnCoordinator()', '.sendMessage(', 'clientUserMessageId', 'targetConversationId',
  ].every(marker => String(value).includes(marker));

  const reactBindings = family => {
    const chains = new Set(), scopes = new Set(), visited = new Set();
    for (const element of document.querySelectorAll('main, [data-app-action-sidebar-thread-id]')) {
      let fiber = element[Object.keys(element).find(k => k.startsWith('__reactFiber'))];
      for (let depth = 0; fiber && depth < 100 && !visited.has(fiber); depth++, fiber = fiber.return) {
        visited.add(fiber);
        const chain = fiber.memoizedProps?.value;
        if (chain instanceof Map && chain.has(family.scope.id)) chains.add(chain);
        for (let hook = fiber.memoizedState, h = 0; hook && h < 60; h++, hook = hook.next) {
          const value = hook.memoizedState;
          for (const candidate of [value, Array.isArray(value) ? value[0] : null, value?.current]) {
            if (typeof candidate?.get === 'function' && candidate.scope === family.scope && candidate.chain?.has(family.scope.id)) {
              scopes.add(candidate);
              chains.add(candidate.chain);
            }
          }
        }
      }
    }
    return { chains, scope: scopes.values().next().value };
  };
  const boundManager = (family, read) => {
    const { chains, scope } = reactBindings(family);
    const resolveManager = () => {
      const managers = new Set();
      for (const chain of chains) {
        const value = family.read(chain.get(family.scope.id), chain, 'local');
        const manager = read(value);
        if (typeof manager?.getConversation === 'function' && typeof manager.replyWithUserInputResponse === 'function') managers.add(manager);
      }
      if (managers.size !== 1) throw Error('ChatGPT 本地决策管理器未连接或不唯一');
      return [...managers][0];
    };
    return { resolveManager, scope };
  };
  const load = async () => {
    const scripts = Array.from(document.scripts, script => script.src);
    const entry = scripts.find(src => /^app:\/\/-\/assets\/index-[\w-]+\.js$/.test(src));
    if (entry) {
      const sourceOf = async url => (await fetch(url)).text();
      let base = entry, bootstrap = await sourceOf(base);
      const initial = /["'`](\.\/app-initial-[\w-]+\.js)["'`]/;
      let chunk = bootstrap.match(initial);
      if (!chunk) {
        const main = bootstrap.match(/["'`](\.\/app-main-[\w-]+\.js)["'`]/);
        if (main) {
          base = new URL(main[1], entry).href;
          bootstrap = await sourceOf(base);
          chunk = bootstrap.match(initial);
        }
      }
      if (!chunk) throw Error('ChatGPT 决策适配器需要更新：未找到主模块');
      const url = new URL(chunk[1], base).href;
      const source = await sourceOf(url);
      const matches = [...source.matchAll(/([\w$]+)=[\w$]+\([\w$]+,\(([\w$]+),\{scope:([\w$]+)\}\)=>\{if\(\2!==`local`\)return null;let /g)];
      if (matches.length !== 1) throw Error('ChatGPT 决策适配器需要更新：本地管理器不唯一');
      const name = matches[0][1].replace(/\$/g, '\\$');
      const exported = source.slice(source.lastIndexOf('export{')).match(new RegExp('(?:[,{])' + name + ' as ([\\w$]+)'));
      const module = await import(url);
      const family = exported && module[exported[1]];
      if (typeof family?.read !== 'function') throw Error('ChatGPT 决策管理器未就绪');
      const submitters = [...new Set(Object.values(module).filter(submitter))];
      return { ...boundManager(family, manager => manager), submit: submitters.length === 1 ? submitters[0] : null };
    }

    // Rspack's entry exports the running renderer runtime. Inspect its loaded
    // module cache only. Loading a second manager would lose request ownership.
    const entries = scripts.filter(src => /^app:\/\/-\/assets\/\d+\.[a-f\d]+\.js$/.test(src));
    const modules = await Promise.all([...new Set(entries)].map(url => import(url)));
    const runtimes = [...new Set(modules.map(m => m.__webpack_require__).filter(r => r?.m && r.c))];
    if (runtimes.length !== 1) throw Error('ChatGPT 决策入口不可用');
    const runtime = runtimes[0];
    const loaded = markers => Object.keys(runtime.c).filter(id => {
      const factory = runtime.m[id];
      if (typeof factory !== 'function') return false;
      const body = String(factory);
      return markers.every(marker => body.includes(marker));
    }).flatMap(id => Object.values(runtime.c[id].exports));

    // The window's per-host signal contains the existing connected RPC client.
    const families = loaded(['status:"unavailable",client:null', '"request-only"', '"disconnected"'])
      .filter(value => value?.kind === 'signal-family' && typeof value.read === 'function');
    if (families.length !== 1) throw Error('ChatGPT 本地连接状态未就绪或不唯一');
    const context = boundManager(families[0], state => {
      const client = state?.status === 'ready' ? state.client : state?.status === 'request-only' ? state.requestClient : null;
      return client?.hostId === 'local' ? client.rpc : null;
    });
    return { ...context, useWorkIndex: true, get submit() {
      const matches = [...new Set(loaded(['getTurnCoordinator()', '.sendMessage(', 'clientUserMessageId']).filter(submitter))];
      return matches.length === 1 ? matches[0] : null;
    }};
  };
  const invalidate = () => {
    delete window.__lingerChatgptDecisionContext;
    delete window.__lingerChatgptDecisionEpoch;
  };
  const context = injectedManager ? {manager: injectedManager} : await (window.__lingerChatgptDecisionContext ||= load().catch(error => {
    invalidate(); throw error;
  }));
  let manager;
  const conversations = new Map();
  try {
    manager = context.resolveManager ? context.resolveManager() : context.manager;
    if (context.manager && manager !== context.manager) delete window.__lingerChatgptDecisionEpoch;
    context.manager = manager;
    let ids = [...new Set(op === 'read' ? threadIds.filter(inWindow) : [threadId])];
    if (context.useWorkIndex && op === 'read' && ids.length) {
      // Current desktop RPC returns all turn history with getConversation.
      // Its work index includes every cached pending request and active turn.
      // Read an ended turn once more so its last visible card is reconciled.
      const work = await manager.getWorkInProgress();
      try {
        if (!Array.isArray(work)) throw Error('ChatGPT 待处理请求列表不可用');
        const active = new Set(work.filter(item => ['pending-request','active-turn','active-runtime','pending-send'].includes(item.kind))
          .map(item => item.conversationId));
        const previous = context.activeThreads;
        context.activeThreads = new Set(ids.filter(id => active.has(id)));
        ids = ids.filter(id => active.has(id) || previous?.has(id));
      } finally {
        work?.[Symbol.dispose]?.();
      }
    }
    await Promise.all(ids.map(async id => {
      const conversation = await manager.getConversation(id);
      try {
        // Only the manager's in-memory conversation is read. Looking up an
        // unloaded UUID must never resume its thread or attach to its history.
        if (conversation) {
          const { requests, turns, turnHistory, cwd, latestThreadSettings, latestCollaborationMode } = conversation;
          conversations.set(id, {requests, turns, turnHistory, cwd, latestThreadSettings, latestCollaborationMode});
        }
      } finally {
        conversation?.[Symbol.dispose]?.();
      }
    }));
  } catch (error) {
    if (!injectedManager) invalidate();
    throw error;
  }
  const conversationOf = id => conversations.get(id);
  const ownerEpoch = window.__lingerChatgptDecisionEpoch ||= injectedManager ? 'isolated-fixture' : crypto.randomUUID();
  const submitted = window.__lingerChatgptSubmittedQuestions ||= new Set();
  const methods = {
    'item/tool/requestUserInput': ['ask_question', '需要你回答'],
    'item/commandExecution/requestApproval': ['run_terminal', '允许执行命令？'],
    'item/fileChange/requestApproval': ['file_change', '允许修改文件？'],
    'item/permissions/requestApproval': ['permissions', '允许请求的权限？'],
    'mcpServer/elicitation/request': ['ask_question', '工具需要你填写'],
  };
  const formQuestions = p => {
    if((p.mode||'form')!=='form'||p.requestedSchema?.type!=='object')return null;
    const schema=p.requestedSchema,questions=[];
    for(const [id,s] of Object.entries(schema.properties||{})){
      if(!['string','number','integer','boolean','array'].includes(s.type))return null;
      if(s.type==='array'&&(s.items?.type!=='string'&&!Array.isArray(s.items?.anyOf)))return null;
      const choices=s.type==='boolean'?[true,false]:s.type==='array'?(s.items.enum||s.items.anyOf?.map(v=>v.const)):s.enum||s.oneOf?.map(v=>v.const);
      if(s.type==='array'&&!Array.isArray(choices))return null;
      questions.push({id,prompt:s.title||id,required:(schema.required||[]).includes(id),secret:s.format==='password',selectionMode:s.type==='array'?'multiple':'single',allowCustomText:!choices,options:(choices||[]).map((v,i)=>({id:JSON.stringify(v),label:s.enumNames?.[i]||s.oneOf?.[i]?.title||s.items?.anyOf?.[i]?.title||String(v)}))});
    }return questions;
  };
  const formResponse = (p,action,answers) => {
    if(action==='reject')return {action:'decline',content:null,_meta:null};
    const questions=formQuestions(p);if(!questions)throw Error('此表单请在原客户端填写');
    const content={};
    for(const q of questions){
      const a=answers.find(a=>a.questionId===q.id),selected=a?.selectedOptionIds||a?.selected||[],raw=String(a?.freeformText??a?.text??''),text=q.secret?raw:raw.trim(),s=p.requestedSchema.properties[q.id];
      if(!Array.isArray(selected)||selected.some(v=>!q.options.some(o=>o.id===v))||q.selectionMode!=='multiple'&&selected.length>1)throw Error('无效表单选项');
      if(!selected.length&&!text){if(q.required)throw Error('请回答全部问题');continue;}
      let value=s.type==='array'?selected.map(v=>JSON.parse(v)):selected.length?JSON.parse(selected[0]):s.type==='number'||s.type==='integer'?Number(text):text;
      if(['number','integer'].includes(s.type)&&(!Number.isFinite(value)||s.type==='integer'&&!Number.isInteger(value)||s.minimum!=null&&value<s.minimum||s.maximum!=null&&value>s.maximum))throw Error('数值超出表单范围');
      if(typeof value==='string'&&(s.minLength!=null&&[...value].length<s.minLength||s.maxLength!=null&&[...value].length>s.maxLength||s.pattern&&!new RegExp(s.pattern).test(value)))throw Error('文本不符合表单要求');
      if(Array.isArray(value)&&(s.minItems!=null&&value.length<s.minItems||s.maxItems!=null&&value.length>s.maxItems))throw Error('表单选择数量不符合要求');
      content[q.id]=value;
    }return {action:'accept',content,_meta:null};
  };
  const turnsOf = conversation => {
    const stored = conversation?.turnHistory;
    const history = stored?.kind === 'canonical' ? stored.history : stored;
    const canonical = (history?.islands || []).flatMap(island =>
      (island.entries || []).map(entry => history.entitiesByKey?.[entry.value])).filter(Boolean);
    const turns = new Map(canonical.map(turn => [turn.turnId, turn]));
    for (const turn of conversation?.turns || []) turns.set(turn.turnId, turn);
    return [...turns.values()];
  };
  const pending = id => {
    const conversation = conversationOf(id);
    const requests = (conversation?.requests || []).filter(r => r?.id != null && r.completed !== true &&
      Object.hasOwn(methods, r.method) && r.params?.threadId === id);
    for (const turn of turnsOf(conversation)) {
      if (turn.status !== 'inProgress' || !turn.turnId) continue;
      const answered = new Set();
      for (const item of turn.items || []) {
        if (item.type === 'steeringUserMessage' && item.status && item.status !== 'accepted') continue;
        const blocks = item.type === 'userMessage' ? item.content : item.type === 'steeringUserMessage' ? item.input : null;
        if (blocks?.length !== 1 || blocks[0].type !== 'text') continue;
        const text = blocks[0].text?.trim();
        if (!text?.startsWith('<send_user_message_question_reply>') || !text.endsWith('</send_user_message_question_reply>')) continue;
        try {
          const replies = JSON.parse(text.slice(34, -35));
          for (const reply of Array.isArray(replies) ? replies : [replies]) answered.add(reply.questionItemId);
        } catch (_) {}
      }
      const questions = (turn.items || []).filter(item => item.type === 'agentMessage').flatMap(item =>
        (item.questions || []).map((q, index) => ({id:JSON.stringify(['request_user_input_async',item.id,index]),question:q.title,
          options:(q.options || []).map(label => ({label}))}))).filter(q => !answered.has(q.id));
      if (!questions.length) continue;
      const requestId = 'async:' + JSON.stringify([turn.turnId, questions.map(q => q.id)]);
      if (!submitted.has(id + ':' + requestId)) requests.push({id:requestId,method:'linger/asyncQuestion',params:{threadId:id,questions},blocking:false});
    }
    return requests;
  };
  methods['linger/asyncQuestion'] = ['ask_question', '需要你选择'];
  const approvalPreview = r => {
    const p = r.params;
    const item = turnsOf(conversationOf(p.threadId)).find(turn => turn.turnId === p.turnId)?.items?.find(item => item.id === p.itemId);
    const details = [];
    if (r.method === 'item/commandExecution/requestApproval') {
      if (p.networkApprovalContext) details.push(JSON.stringify(p.networkApprovalContext, null, 2));
      if (p.additionalPermissions) details.push('申请的权限\n' + JSON.stringify(p.additionalPermissions, null, 2));
      const command = p.command || item?.command || p.commandActions;
      if (command) details.push(command);
    } else if (r.method === 'item/permissions/requestApproval') {
      details.push(JSON.stringify(p.permissions || {}, null, 2));
    } else if (r.method === 'item/fileChange/requestApproval') {
      if (p.grantRoot) details.push('请求写入范围：' + p.grantRoot);
      for (const change of item?.changes || []) {
        const type = change.kind?.type || (typeof change.kind === 'string' ? change.kind : '');
        const target = change.kind?.move_path ?? change.kind?.movePath;
        const path = target ? change.path + ' → ' + target : change.path;
        details.push([type, path].filter(Boolean).join(' ') + '\n' + (change.diff ?? '（缺少差异）'));
      }
    }
    if (p.cwd) details.push('cwd: ' + p.cwd);
    return details.map(d => typeof d === 'string' ? d : JSON.stringify(d, null, 2)).join('\n\n');
  };
  const card = (r, command = approvalPreview(r)) => {
    const p = r.params;
    const network = r.method === 'item/commandExecution/requestApproval' && p.networkApprovalContext != null;
    const restricted = Array.isArray(p.availableDecisions);
    const [kind, title] = network ? ['network_access', '允许此次网络访问？'] : methods[r.method];
    return { source: 'chatgpt', bubbleId: String(r.id), kind,
      ownerId:ownerEpoch,sourceRequestScope:JSON.stringify([p.threadId,p.turnId||null,p.itemId||null,r.id]),
      blocking: r.blocking !== false,
      chatIndependent: r.blocking === false,
      title: p.reason || (r.method==='mcpServer/elicitation/request'?p.message:null) || title,
      allowReject: !restricted || p.availableDecisions.includes('decline'),
      allowAccept: command.length <= 32000 && (r.method==='mcpServer/elicitation/request'?formQuestions(p)!==null:!restricted || p.availableDecisions.includes('accept')),
      recoveryHint: command.length > 32000 ? '请在 ChatGPT 中查看完整内容后批准' :
        restricted && !p.availableDecisions.some(d => d === 'accept' || d === 'decline') ? '请在 ChatGPT 中选择此请求提供的操作' :
        r.method==='mcpServer/elicitation/request'&&formQuestions(p)===null?'此请求需要原客户端交互，请在原端填写或拒绝':undefined,
      command: command.length > 32000 ? command.slice(0,32000) + '\n…（内容已截断）' : command,
      questions: r.method==='mcpServer/elicitation/request'?(formQuestions(p)||[]):(p.questions || []).map(q => ({ id: q.id, prompt: q.question,
        allowCustomText: true, secret: !!q.isSecret,
        options: (q.options || []).map(o => ({ id: o.label, label: o.label, description: o.description || '' })) })) };
  };
  const revision=async (r, preview=approvalPreview(r))=>Array.from(new Uint8Array(await crypto.subtle.digest('SHA-256',new TextEncoder().encode(JSON.stringify([r.method,r.params,preview])))),b=>b.toString(16).padStart(2,'0')).join('');
  if (op === 'read') return { threads: await Promise.all(threadIds.map(async id => {
    if (!inWindow(id)) return {id,available:true,decision:null,decisions:[]};
    const available=Array.isArray(conversationOf(id)?.requests);
    const decisions=await Promise.all(pending(id).filter(r=>!asyncOnlyThreadIds.includes(id)||r.method==='linger/asyncQuestion').map(async r=>{
      const preview=approvalPreview(r);
      return {...card(r,preview),sourceRevision:await revision(r,preview)};
    }));
    return {id,available,decision:decisions[0]||null,decisions};
  })) };
    if(op==='inspect'){
      if(!Array.isArray(conversationOf(threadId)?.requests))return {state:'unknown',authoritative:false,connected:false};
      const r=pending(threadId).find(r=>String(r.id)===requestId);return {state:expectedOwner&&expectedOwner!==ownerEpoch||r&&expectedRevision&&expectedRevision!==await revision(r)?'changed':r?'pending':'resolved',authoritative:true,connected:true};
    }
  if (op !== 'resolve' || !['accept', 'reject'].includes(action)) throw Error('无效决策操作');
    if(!Array.isArray(conversationOf(threadId)?.requests))throw Error('[decision_not_sent] 原线程尚未加载，无法确认原请求');
  const request = pending(threadId).find(r => String(r.id) === requestId);
  if (!request) throw Error('决策已处理或已过期，请刷新');
  if(expectedOwner&&expectedOwner!==ownerEpoch||expectedRevision&&expectedRevision!==await revision(request))throw Error('决策内容或客户端连接已改变，请重新核对');
  const current = card(request);
  if (current.kind !== kind) throw Error('决策类型不匹配');
  if (action === 'accept' && !current.allowAccept) throw Error('客户端不允许批准这条请求');
  if (action === 'reject' && !current.allowReject) throw Error('客户端不允许拒绝这条请求');
  const id = request.id; // Preserve native numeric request IDs.
  if(request.method==='mcpServer/elicitation/request'){
    if(typeof manager.replyWithMcpServerElicitationResponse!=='function')throw Error('原生表单回调不可用');
    await manager.replyWithMcpServerElicitationResponse(threadId,id,formResponse(request.params,action,answers));
  } else if (request.method === 'item/tool/requestUserInput' || request.method === 'linger/asyncQuestion') {
    const response = {};
    if (action === 'accept') for (const q of card(request).questions) {
      const answer = answers.find(a => a.questionId === q.id);
      const selected = answer?.selectedOptionIds || answer?.selected || [];
      if (!Array.isArray(selected) || selected.some(s => !q.options.some(o => o.id === s))) throw Error('无效答案选项');
      const text = typeof answer?.text === 'string' ? answer.text.trim() : '';
      if (!text && selected.length !== 1) throw Error('请回答全部问题后再提交');
      response[q.id] = { answers: text ? [text] : selected };
    }
    if (request.method === 'linger/asyncQuestion') {
      const replies = card(request).questions.map(q => ({questionItemId:q.id,question:q.prompt,answer:action === 'reject' ? '跳过' : response[q.id].answers.join('\n')}));
      if (injectedManager?.submitAsyncQuestion) await injectedManager.submitAsyncQuestion(threadId, replies);
      else {
        if (!context.scope || !context.submit) throw Error('ChatGPT 异步提问适配器需要更新');
        const conversation = conversationOf(threadId);
        const prompt = '<send_user_message_question_reply>\n' + JSON.stringify(replies) + '\n</send_user_message_question_reply>';
        await context.submit({scope:context.scope,turnTrigger:'send_user_message_async_question',managerHostId:'local',hostId:'local',
          targetConversationId:threadId,context:{prompt,turnTrigger:'send_user_message_async_question',addedFiles:[],fileAttachments:[],ideContext:null,imageAttachments:[]},
          cwd:conversation.cwd,agentMode:'auto',permissionProfileId:null,serviceTier:conversation.latestThreadSettings?.serviceTier ?? null,
          shouldSendPermissionOverrides:false,activeCollaborationMode:conversation.latestCollaborationMode}, {queueModeOverride:'send-now'});
      }
      submitted.add(threadId + ':' + requestId);
    } else await manager.replyWithUserInputResponse(threadId, id, { answers: response });
  } else if (request.method === 'item/commandExecution/requestApproval') {
    await manager.replyWithCommandExecutionApprovalDecision(threadId, id, action === 'accept' ? 'accept' : 'decline');
  } else if (request.method === 'item/fileChange/requestApproval') {
    await manager.replyWithFileChangeApprovalDecision(threadId, id, action === 'accept' ? 'accept' : 'decline');
  } else {
    await manager.replyWithPermissionsRequestApprovalResponse(threadId, id, {
      permissions: action === 'accept' ? request.params.permissions : {}, scope: 'turn',
    });
  }
  if (request.method !== 'linger/asyncQuestion') {
    // A native callback can return void even when the owner ignored it.
    // Read back the request list before acknowledging it to either device.
    const conversation = await manager.getConversation(threadId);
    try {
      if (!Array.isArray(conversation?.requests) ||
          conversation.requests.some(r => r.id === id && r.completed !== true)) {
        throw Error('[delivery_unknown] ChatGPT 尚未确认处理这项请求，请核对原会话');
      }
    } finally {
      conversation?.[Symbol.dispose]?.();
    }
  }
  return { ok: true };
})
