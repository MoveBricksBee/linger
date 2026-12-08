// Only task approval controls with an explicit native request identity qualify.
// Never navigate or select another thread to find a decision.
(async ({engine,op='read',threadId,bubbleId,kind,action,answers=[],expectedOwner}) => {
  const ownerEpoch=globalThis.__lingerNativeDecisionEpoch ||= crypto.randomUUID();
  if(expectedOwner&&expectedOwner!==ownerEpoch){if(op==='inspect')return {state:'changed',authoritative:true};throw Error('原窗口已换代，请重新核对');}
  const visible = n => !!n && !n.closest('[inert], [aria-hidden=true]') && n.getBoundingClientRect().width > 0 && n.getBoundingClientRect().height > 0;
  const label = n => String(n.getAttribute('aria-label') || n.innerText || n.textContent || '').trim();
  const allow = text => /^(always allow|confirm browser interaction|allow|approve|accept|run|允许|批准|接受|运行|执行)(\b|\s|$|一次|本次|此)/i.test(text);
  const deny = text => /^(deny|reject|decline|拒绝|禁止)(\b|\s|$|一次|本次|此)/i.test(text);
  const requestOf = button => {
    let fiber=button[Object.keys(button).find(key=>key.startsWith('__reactFiber'))];
    for(let depth=0;fiber&&depth<16;depth++,fiber=fiber.return){
      const p=fiber.memoizedProps||{},id=p.requestId??p.approvalId??p.toolCallId??p.approval?.id??p.request?.id;
      if(id!=null)return id;
      const step=p.sourceTrajectoryStepInfo;
      if(step?.trajectoryId&&Number.isInteger(step.stepIndex))return JSON.stringify([step.cascadeId,step.trajectoryId,step.stepIndex]);
    }
    return null;
  };
  const currentThread = () => {
    if (engine === 'antigravity') return /^\/c\/([a-f0-9-]{36})(?:\/|$)/i.exec(location.pathname)?.[1] || '';
    const rows = [...document.querySelectorAll('.sand-agent-item[data-agent-id]')].filter(n => visible(n) &&
      (n.getAttribute('aria-selected') === 'true' || n.getAttribute('aria-current') === 'true' || n.getAttribute('tabindex') === '0'));
    return rows.length === 1 ? rows[0].getAttribute('data-agent-id') : '';
  };
  const nativeThread = currentThread();
  if (!nativeThread || threadId && nativeThread !== threadId) throw Error('目标客户端会话未激活，未操作其他聊天');
  const cards = new Map();
  for (const button of document.querySelectorAll('button')) {
    if (!visible(button) || button.disabled || button.getAttribute('aria-disabled') === 'true' || !allow(label(button))) continue;
    let fiber = button[Object.keys(button).find(key => key.startsWith('__reactFiber'))], request = null, owner = '', context = '';
    for (let depth=0;fiber && depth<16;depth++,fiber=fiber.return) {
      const p=fiber.memoizedProps || {};
      request ??= p.requestId ?? p.approvalId ?? p.toolCallId ?? p.approval?.id ?? p.request?.id;
      // Antigravity identifies pending steps by this native tuple rather than
      // a JSON-RPC requestId (run commands, browser actions, file operations).
      const step=p.sourceTrajectoryStepInfo;
      if(request == null && step?.trajectoryId && Number.isInteger(step.stepIndex)) request=JSON.stringify([step.cascadeId,step.trajectoryId,step.stepIndex]);
      owner ||= p.conversationId || p.threadId || p.agentId || p.request?.threadId;
      context ||= p.request?.params?.command || p.approval?.command || p.step?.commandLine || p.step?.url || p.url || p.toolCall?.rawInput && JSON.stringify(p.toolCall.rawInput) || '';
    }
    if (request == null || request === '' || owner && owner !== nativeThread) continue;
    let root=button.closest('[role=dialog], [data-request-id], [data-tool-call-id], [class*=approval], [class*=permission]');
    if (!root) {
      let parent=button.parentElement;
      for(let depth=0;parent && depth<4;depth++,parent=parent.parentElement) {
        if ([...parent.querySelectorAll('button')].some(n=>visible(n)&&deny(label(n)))) {root=parent;break;}
      }
    }
    if (!root) continue;
    const buttons=[...root.querySelectorAll('button')].filter(n=>visible(n)&&!n.disabled&&n.getAttribute('aria-disabled')!=='true'&&(allow(label(n))||deny(label(n))));
    if (!buttons.some(n=>deny(label(n)))) continue;
    if (buttons.some(button=>requestOf(button)!==request)) continue;
    const detail=(String(root.innerText || root.textContent || '')+'\n'+context).trim();
    if(!buttons.reduce((text,button)=>text.replace(label(button),''),detail).trim())continue;
    const identity=JSON.stringify([nativeThread,String(request),detail,buttons.map(label)]);
    const digest=await crypto.subtle.digest('SHA-256',new TextEncoder().encode(identity));
    const id='desktop:'+Array.from(new Uint8Array(digest),b=>b.toString(16).padStart(2,'0')).join('');
    cards.set(id,{buttons,card:{source:engine,bubbleId:id,ownerId:ownerEpoch,kind:'ask_question',blocking:true,title:'需要你的授权',command:detail.slice(0,16000),allowReject:true,
      questions:[{id:'permission',prompt:'请选择本次操作',allowCustomText:false,options:buttons.map((button,index)=>({id:String(index),label:label(button)}))}]}});
  }
  if(op==='read')return {threadId:nativeThread,available:true,decision:cards.values().next().value?.card || null,decisions:[...cards.values()].map(value=>value.card)};
  if(op==='inspect')return {state:cards.has(bubbleId)?'pending':'resolved',authoritative:true,connected:true};
  if(op!=='resolve'||kind!=='ask_question'||!['accept','reject'].includes(action))throw Error('无效决策操作');
  const current=cards.get(bubbleId);if(!current)throw Error('决策已处理或已过期');
  let button;
  if(action==='reject')button=current.buttons.find(n=>deny(label(n)));
  else {
    const selected=answers.find(a=>a.questionId==='permission')?.selectedOptionIds;
    if(!Array.isArray(selected)||selected.length!==1)throw Error('请选择一个操作');
    const option=current.card.questions[0].options.find(o=>o.id===selected[0]);
    if(!option)throw Error('无效决策选项');button=current.buttons[Number(option.id)];
  }
  if(!visible(button)||button.disabled||currentThread()!==threadId)throw Error('客户端决策已改变，请刷新');
  button.click();return {ok:true};
})
