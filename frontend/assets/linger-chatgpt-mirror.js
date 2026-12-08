/* Native ChatGPT presentation. Raw bridge calls remain in the full archive. */
(function (root) {
  'use strict';
  const native = step => /^codex-(?:item|call|output)-/.test(step?.bubbleId || '') || step?.facet?.type === 'chatgpt';
  const busy = step => !['completed', 'error', 'cancelled'].includes(step?.status);
  const bridge = step => step?.facet?.activity === 'bridge' || /^codex-call-/.test(step?.bubbleId || '') && /^(?:exec|wait)$/.test(step.label || '');
  const command = step => typeof step?.facet?.command === 'string' ? step.facet.command : '';

  function workflowPromptDispatch(text) {
    const header = String(text || '').trimStart().slice(0, 1024).replace(/^<user_query>\s*/, '');
    if (header.startsWith('Formatting correction ONLY.')) {
      return / Current dispatchId: "([^"\r\n]+)"\. Error:/.exec(header)?.[1];
    }
    return /^Linger workflow step: [^\r\n]*\r?\nDispatch: ([^\r\n]+)\r?\nTask:/.exec(header)?.[1];
  }

  function workflowReplyFooter(step) {
    if (step.kind !== 'text') return null;
    const text = String(step.detail || '');
    const fence = /^```linger-workflow-result[ \t]*(?:\r?\n|$)/gm;
    const start = fence.exec(text);
    if (!start || fence.exec(text)) return null;
    const answer = text.slice(0, start.index).trimEnd();
    const tail = text.slice(start.index + start[0].length).trimEnd();
    const end = /^```[ \t]*$/m.exec(tail);
    if (end) {
      if (end.index + end[0].length !== tail.length) return null;
      let result;
      try { result = JSON.parse(tail.slice(0, end.index)); } catch { return null; }
      if (result?.version !== 1 || typeof result.dispatchId !== 'string' || !result.dispatchId ||
          typeof result.summary !== 'string' || !result.summary.trim() ||
          !['completed', 'needs_input', 'failed', 'retry_evidence'].includes(result.status)) return null;
      return { detail: answer || result.summary.trim(), dispatchId: result.dispatchId };
    }
    // The native feed may stream the executor's footer before the stored chat reply arrives.
    if (!step.live && step.status !== 'loading' && !text.endsWith('…') && !step.preview?.truncated) return null;
    return { detail: answer, dispatchId: /"dispatchId"\s*:\s*"([^"\r\n]+)"/.exec(tail)?.[1], incomplete: true };
  }

  function workflowTruncatedResultMatches(detail, dispatch) {
    const footer = workflowReplyFooter({ kind: 'text', detail, preview: { truncated: true } });
    return footer?.incomplete === true && footer.dispatchId === dispatch;
  }

  function workflowReplyStep(step, dispatch, footer) {
    if (!dispatch) return step;
    footer ??= workflowReplyFooter(step);
    if (!footer || footer.dispatchId && footer.dispatchId !== dispatch) return step;
    return { ...step, detail: footer.detail };
  }

  function workflowOwnerIndex(step, messages, dispatch) {
    const at = step._ts || Date.parse(step.createdAt);
    const sourceTurnId = step.facet?.sourceTurnId;
    if (sourceTurnId) {
      const sameTurn = [];
      let inTurn = false;
      messages.forEach((row, index) => {
        if (row.role !== 'user') return;
        if (row.chatgptNativeTurnId) inTurn = row.chatgptNativeTurnId === sourceTurnId;
        else if (!row.workflowDispatchId) inTurn = false;
        // A stamped MCP continuation may arrive before its native turn metadata.
        if (inTurn) sameTurn.push(index);
      });
      if (sameTurn.length) {
        const candidates = dispatch ? sameTurn.filter(i => messages[i].workflowDispatchId === dispatch) : sameTurn;
        if (candidates.length === 1) return candidates[0];
        return candidates.findLast(i => at && messages[i].ts <= at) ?? -1;
      }
    }
    const index = messages.findLastIndex(row => row.role === 'user' && at && row.ts <= at);
    const owner = messages[index];
    if (step.kind === 'user') {
      // Older mirrors can omit the native identifiers. Require a nearby delivery
      // with a unique dispatch and no intervening question.
      if (sourceTurnId || step.facet?.sourceUserId || !owner || owner.workflowDispatchId !== dispatch ||
          !(owner.ts > 0 && at - owner.ts <= 2000)) return -1;
      const ambiguous = messages.some((row, i) => i !== index && row.role === 'user' &&
        (row.workflowDispatchId === dispatch || row.ts === owner.ts));
      return ambiguous ? -1 : index;
    }
    const storedTurnId = owner?.chatgptNativeTurnId;
    return sourceTurnId && storedTurnId && sourceTurnId !== storedTurnId ? -1 : index;
  }

  function workflowDesktopStep(step, messages) {
    if (step.kind === 'user') {
      const dispatch = workflowPromptDispatch(step.detail || step.label);
      if (!dispatch) return step;
      const sourceUserId = step.facet?.sourceUserId;
      const sourceTurnId = step.facet?.sourceTurnId;
      const sameUser = messages.some(row => row.role === 'user' &&
        (step.bubbleId && row.id === step.bubbleId || sourceUserId &&
          (row.id === sourceUserId || row.chatgptClientUserMessageId === sourceUserId)) &&
        (!sourceTurnId || !row.chatgptNativeTurnId || row.chatgptNativeTurnId === sourceTurnId));
      if (sameUser) return null;
      const owner = messages[workflowOwnerIndex(step, messages, dispatch)];
      return owner?.workflowDispatchId === dispatch ? null : step;
    }
    if (step.kind !== 'text' || !step.detail?.includes('```linger-workflow-result')) return step;
    const footer = workflowReplyFooter(step);
    if (!footer) return step;
    const index = workflowOwnerIndex(step, messages, footer.dispatchId);
    const projected = workflowReplyStep(step, messages[index]?.workflowDispatchId, footer);
    if (projected === step) return step;
    for (let i = index + 1; i < messages.length && messages[i].role !== 'user'; i++) {
      if (messages[i].role === 'assistant' && messages[i].body.trim() === projected.detail.trim()) return null;
    }
    return projected;
  }

  function request(transport, query, timeoutMs = 10000) {
    let timer;
    return Promise.race([Promise.resolve().then(() => transport(query)), new Promise((_, reject) => {
      timer = setTimeout(() => reject(Error('镜像读取超时，正在重试')), timeoutMs);
    })]).finally(() => clearTimeout(timer));
  }

  // Read literals, never evaluate scripts. Ignore comments, dynamic strings and
  // cmd-looking text inside another string. Only exec_command option objects count.
  function commandScript(script) {
    const tokens = [];
    const source = String(script || '');
    for (let i = 0; i < source.length;) {
      const c = source[i];
      if (/\s/.test(c)) { i++; continue; }
      if (source.startsWith('//', i)) { i = source.indexOf('\n', i); if (i < 0) break; continue; }
      if (source.startsWith('/*', i)) { const end = source.indexOf('*/', i + 2); if (end < 0) break; i = end + 2; continue; }
      if (c === '"' || c === "'" || c === '`') {
        const quote = c; let value = '', literal = true, closed = false; i++;
        while (i < source.length) {
          const next = source[i++];
          if (next === quote) { closed = true; break; }
          if (quote === '`' && next === '$' && source[i] === '{') literal = false;
          if (next !== '\\') { value += next; continue; }
          if (i === source.length) break;
          const escaped = source[i++];
          const escapes = { n: '\n', r: '\r', t: '\t', b: '\b', f: '\f', v: '\v', '0': '\0' };
          if (escaped === '\n') continue;
          if (escaped === '\r') { if (source[i] === '\n') i++; continue; }
          if (escaped === 'u' || escaped === 'x') {
            const length = escaped === 'u' ? 4 : 2, hex = source.slice(i, i + length);
            if (hex.length !== length || !/^[0-9a-f]+$/i.test(hex)) { literal = false; continue; }
            value += String.fromCharCode(parseInt(hex, 16)); i += length;
          } else value += Object.prototype.hasOwnProperty.call(escapes, escaped) ? escapes[escaped] : escaped;
        }
        tokens.push({ kind: 'string', value, literal: literal && closed }); continue;
      }
      const identifier = source.slice(i).match(/^[a-zA-Z_$][\w$]*/);
      if (identifier) { tokens.push({ kind: 'id', value: identifier[0] }); i += identifier[0].length; }
      else { tokens.push({ kind: c, value: c }); i++; }
    }
    const result = [], calls = []; let hasCommand = false;
    for (let i = 0; i < tokens.length; i++) {
      if (tokens[i].kind !== 'id' || tokens[i].value !== 'exec_command' || tokens[i - 1]?.kind !== '.' || tokens[i + 1]?.kind !== '(') continue;
      hasCommand = true;
      if (tokens[i + 2]?.kind !== '{') continue;
      let depth = 1, cmd, shell;
      for (let j = i + 3; j < tokens.length && depth; j++) {
        const token = tokens[j];
        if (depth === 1 && ['id', 'string'].includes(token.kind) && ['cmd', 'shell'].includes(token.value) && tokens[j + 1]?.kind === ':' && tokens[j + 2]?.kind === 'string' && tokens[j + 2].literal && [',', '}'].includes(tokens[j + 3]?.kind)) {
          if (token.value === 'cmd') cmd = tokens[j + 2].value;
          else shell = tokens[j + 2].value;
        }
        if (token.kind === '{') depth++;
        if (token.kind === '}') depth--;
      }
      if (cmd !== undefined) { result.push(cmd); calls.push({command:cmd, shell}); }
    }
    return { values: result, calls, hasCommand };
  }
  function commands(script) { return commandScript(script).values; }

  // Keep one native record in the feed, but give every changed file its own
  // stable presentation/cache key and exact source path for on-demand diffs.
  function fileSteps(step) {
    if (step?.facet?.activity !== 'file' || !Array.isArray(step.facet.files)) return [];
    return step.facet.files.filter(file => typeof file.changePath === 'string').map(file => ({
      ...step, bubbleId: step.bubbleId + ':file:' + encodeURIComponent(file.changePath),
      label: file.op === 'delete' ? 'delete_file' : 'edit_file', detail: file.path,
      added: file.added, removed: file.removed, expandable: true,
      facet: { ...file, type: 'file', bodyKind: 'diff', sourceBubbleId: step.bubbleId },
    }));
  }

  function entries(steps) {
    const list = Array.isArray(steps) ? steps : [];
    const visible = [];
    for (let index = 0; index < list.length; index++) {
      const step = list[index];
      if (!bridge(step)) {
        const files = fileSteps(step);
        visible.push(...(files.length ? files : [step])); continue;
      }
      // exec/wait are transport records, not additional desktop activities.
      if (!busy(step) || step.label === 'wait') continue;
      const parsed = commandScript(command(step)), extracted = parsed.values;
      if (!parsed.hasCommand) continue;
      const finished = list.slice(index + 1).filter(row => row?.facet?.activity === 'command').map(command);
      const pending = parsed.calls.filter(call => {
        const at = finished.findIndex(value => value.trim() === call.command.trim());
        if (at < 0) return true;
        finished.splice(at, 1); return false;
      });
      // While a batch is running its completed native items precede its pending
      // commands, even though the wrapper was written before all of them.
      if (extracted.length && !pending.length) continue;
      const placeholders = (pending.length ? pending : [{command:''}]).map((call, n) => ({ ...step,
        bubbleId: step.bubbleId + ':pending:' + n,
        detail: call.command,
        facet: { type: 'chatgpt', activity: 'command', command: call.command, shell: call.shell },
        _sourceId: step.bubbleId,
      }));
      let at = list.length;
      for (let j = index + 1; j < list.length; j++) if (list[j].kind === 'text' || list[j].kind === 'user' || bridge(list[j])) { at = j; break; }
      // Insert after the native work belonging to this wrapper.
      placeholders.forEach(row => { row._after = at; });
      visible.push(...placeholders);
    }
    const ordered = visible.filter(row => row._after === undefined);
    for (const row of visible.filter(row => row._after !== undefined)) {
      const next = list[row._after];
      const at = next ? ordered.findIndex(value => value.bubbleId === next.bubbleId) : -1;
      ordered.splice(at < 0 ? ordered.length : at, 0, row);
    }
    const result = []; let boundary = 'start', ordinal = 0;
    for (const step of ordered) {
      if (step.facet?.sourceBubbleId) {
        result.push({kind:'file',step,key:step.bubbleId}); boundary=step.bubbleId; ordinal=0; continue;
      }
      if (step.kind !== 'tool') {
        result.push({ kind: step.kind, step, key: step.bubbleId }); boundary = step.bubbleId; ordinal = 0; continue;
      }
      const activity = step.facet?.activity || 'tool';
      const last = result[result.length - 1];
      if (activity === 'command' && last?.kind === 'activity' && last.activity === 'command') last.steps.push(step);
      else result.push({ kind: 'activity', activity, steps: [step], key: boundary + ':activity:' + ordinal++ });
    }
    return result;
  }

  // Exit 1 means no matches only for one plain rg invocation with verified
  // empty output. Compound scripts, missing output and real diagnostics retain
  // their source failure; never infer success from an arbitrary exit code 1.
  function plainSearch(script) {
    if (!/^rg(?:\.exe)?\s+\S/i.test(script) || script.length >= 16000 || /[\r\n`]|\$\(/.test(script)) return false;
    let quote = '';
    for (let i = 0; i < script.length; i++) {
      const c = script[i];
      if (c === '\\' && /["']/.test(script[i + 1] || '')) return false;
      if (quote) { if (c === quote) quote = ''; continue; }
      if (c === '"' || c === "'") { quote = c; continue; }
      if (/[;&|<>()]/.test(c)) return false;
    }
    return !quote;
  }

  function commandOutcome(step, body) {
    const facet = step?.facet || {}, preview = step?.preview;
    const code = body?.exitCode ?? facet.exitCode ?? preview?.exitCode;
    const exitCode = Number.isSafeInteger(code) ? code : null;
    if (step?.status === 'cancelled') return {kind:'cancelled',label:'已停止命令',exitCode};
    if (busy(step) && (step?.status || exitCode === null)) return {kind:'loading',label:'命令未完成',exitCode};
    const outputEmpty = body?.kind === 'term' && typeof body.output === 'string' ? !body.output.trim()
      : typeof facet.outputEmpty === 'boolean' ? facet.outputEmpty
      : typeof preview?.output === 'string' && !preview.truncated && !preview.outputTruncated ? !preview.output.trim() : false;
    if (exitCode === 1 && outputEmpty && plainSearch((body?.command ?? command(step)).trim())) {
      return {kind:'no-match',label:'搜索无匹配 · 退出码 1',exitCode};
    }
    if (step?.status === 'error' || exitCode !== null && exitCode !== 0) {
      return {kind:'error',label:'命令未成功' + (exitCode === null ? '' : ' · 退出码 ' + exitCode),exitCode};
    }
    return {kind:'completed',label:exitCode === 0 ? '命令成功 · 退出码 0' : '命令已完成',exitCode};
  }

  function title(entry, hold) {
    const active = !hold && entry.steps.find(busy);
    const failed = entry.steps.some(step => step.status === 'error');
    const cancelled = entry.steps.some(step => step.status === 'cancelled');
    if (entry.activity === 'command') {
      const outcomes = entry.steps.map(step => commandOutcome(step));
      const counts = kind => outcomes.filter(row => row.kind === kind).length;
      const notes = [['completed','条成功'],['no-match','条搜索无匹配'],['error','条未成功'],['cancelled','条已停止'],['loading','条未完成']]
        .filter(([kind]) => (!active || !['completed','loading'].includes(kind)) && counts(kind))
        .map(([kind,label]) => counts(kind) + ' ' + label);
      if (active) return '正在运行' + (command(active) ? ' ' + command(active) : '命令') + (notes.length ? ' · ' + notes.join(' · ') : '');
      if (outcomes.length === 1) return outcomes[0].kind === 'completed' ? '运行了命令' : outcomes[0].label;
      return outcomes.every(row => row.kind === 'completed') ? '运行了命令' : '运行了 ' + outcomes.length + ' 条命令 · ' + notes.join(' · ');
    }
    const label = entry.steps[0]?.label || '工具';
    if (entry.activity === 'subagent') return entry.steps[0]?.facet?.command || label;
    return active ? '正在调用 ' + label : failed ? '工具调用失败 · ' + label : cancelled ? '已停止 · ' + label : '调用了 ' + label;
  }

  async function fullBody(transport, composerId, bubbleId) {
    // A revision change restarts the whole body; never concatenate two versions.
    for (let attempt = 0; attempt < 3; attempt++) {
      let text = '', offset = 0, revision = '', characters = 0, terminal, presentation;
      try {
        for (;;) {
          const page = await request(transport,{composerId,kind:'body',bubbleId,offset,revision});
          if (!page || page.error || typeof page.text !== 'string') throw Error(page?.error || '正文读取失败');
          if (revision && revision !== page.revision) throw Error('正文版本已更新');
          if (offset === 0) { terminal = page.terminal; presentation = page.presentation; }
          text += page.text; characters += Array.from(page.text).length;
          if (page.nextOffset !== characters || !Number.isSafeInteger(page.totalChars) || page.totalChars < characters) throw Error('正文字数校验失败');
          if (page.done) { if (characters !== page.totalChars) throw Error('正文尚未完整读取'); return {text,revision:page.revision,...(terminal ? {terminal} : {}),...(presentation ? {presentation} : {})}; }
          if (!(page.nextOffset > offset)) throw Error('正文分页没有前进');
          offset = page.nextOffset; revision = page.revision;
        }
      } catch (error) { if (attempt === 2) throw error; }
    }
  }

  function terminalBody(full, step) {
    const meta = full.terminal;
    if (meta) {
      const chars = Array.from(full.text);
      const {commandStart:start, commandChars:count, outputStart:out, outputChars:length} = meta;
      if (![start,count,out,length].every(n => Number.isSafeInteger(n) && n >= 0) || start + count > out || out + length > chars.length) throw Error('命令格式信息无效');
      return {kind:'term',command:chars.slice(start,start+count).join(''),output:chars.slice(out,out+length).join(''),shell:meta.shell,exitCode:meta.exitCode};
    }
    // Older backends expose one text body. Split only at an exact known command
    // boundary: commands themselves may contain blank lines and output markers.
    const raw = step.preview?.command || command(step);
    if (raw && !step.preview?.commandTruncated && full.text.startsWith(raw + '\n\n')) {
      return {kind:'term',command:command(step) || raw,shell:step.facet?.shell,output:full.text.slice(raw.length+2)};
    }
    return {kind:'chatgpt-full',text:full.text};
  }

  function completeFeed(feed, snapshot, transport, publish) {
    const id = snapshot.composerId;
    const missingSource = '尚未找到此会话的执行记录';
    let state = feed.chatgptComplete;
    if (!state || state.id !== id) {
      if (state) clearTimeout(state.timer);
      state = {id,rows:new Map(),cursor:0,total:0,busy:false,dirty:false,error:'',warning:'',loading:true,timer:0,base:snapshot,generation:'',canonical:false,forceFull:false,failures:0,stalled:0,lastStart:0,nextPollAt:0,epoch:0,wakePending:false};
      feed.chatgptComplete = state;
    }
    state.base = snapshot;
    // The detail response (or its cached copy) already contains the complete
    // index and visible text. Seed it synchronously before scheduling deltas.
    if (snapshot.archiveSnapshot === true && Array.isArray(snapshot.steps)
      && Number.isSafeInteger(snapshot.cursor) && snapshot.cursor >= 0
      && snapshot.totalSteps === snapshot.steps.length
      && typeof snapshot.sourceGeneration === 'string' && snapshot.sourceGeneration
      && (!state.canonical || snapshot.sourceGeneration !== state.generation || snapshot.cursor > state.cursor)) {
      state.epoch++;
      state.rows = new Map(snapshot.steps.map(step => [step.bubbleId, step]));
      state.cursor = snapshot.cursor; state.total = snapshot.totalSteps;
      state.generation = snapshot.sourceGeneration; state.canonical = true;
      state.turnStart = Number.isSafeInteger(snapshot.turnStart) ? snapshot.turnStart : null;
      state.turnId = snapshot.turnId || '';
      state.loading = false; state.error = ''; state.warning = snapshot.warning || '';
      state.forceFull = false; state.failures = 0; state.stalled = 0; state.bodyCache = null;
    }
    const active = () => feed.chatgptComplete === state && feed.openId.value === id;
    const eligible = step => /^codex-output-/.test(step.bubbleId || '') || /^codex-item-/.test(step.bubbleId || '') && (step.kind === 'tool' || step.kind === 'text' && step.label === '回复')
      || /^codex-call-/.test(step.bubbleId || '') && step.label === 'exec' && busy(step);
    if (!state.canonical) for (const step of snapshot.steps || []) if (eligible(step) && !state.rows.has(step.bubbleId)) state.rows.set(step.bubbleId,step);
    function value() {
      const rows = state.bodyCache?.size && state.rows.size < state.total ? state.bodyCache : state.rows;
      const steps = (rows.size ? Array.from(rows.values()) : !state.canonical ? (state.base.steps||[]).slice() : []).sort((a,b)=>Number.isFinite(a.sequence)&&Number.isFinite(b.sequence)?a.sequence-b.sequence:
        (a._ts || Date.parse(a.createdAt)||0)-(b._ts || Date.parse(b.createdAt)||0));
      return {...state.base,sourceGeneration:state.generation || state.base.sourceGeneration,steps,order:steps.map(s=>s.bubbleId),totalSteps:state.canonical?state.total:Math.max(state.total,steps.length),
        turnStart:state.turnStart,turnId:state.turnId,
        completeness:{loading:state.loading,error:state.error,failures:state.failures,warning:state.warning,cursor:state.cursor,canonical:state.canonical}};
    }
    const emit = () => { if (active()) publish(value()); };
    const retryDelay = () => Math.min(15000, 1500 * 2 ** (state.failures - 1));
    function schedule(delay) {
      if (!active()) return;
      const at = Math.max(Date.now()+delay,state.lastStart+250);
      if (state.timer && state.nextPollAt<=at) return;
      clearTimeout(state.timer);state.nextPollAt=at;
      state.timer=setTimeout(()=>{state.timer=0;pump();},Math.max(0,at-Date.now()));
    }
    function resync(message) {
      state.forceFull = true;
      state.stalled = 0;
      throw Error(message);
    }
    async function pump() {
      if (!active()) return;
      if (state.busy) { state.dirty=true; return; }
      state.busy=true;state.dirty=false;state.lastStart=Date.now();
      const epoch = state.epoch;
      const current = () => active() && state.epoch === epoch;
      const forceFull = state.forceFull;
      const since = forceFull ? 0 : state.cursor;
      try {
        const page=await request(transport,{composerId:id,kind:'native',since,sourceGeneration:state.generation||undefined})
          .catch(error => {
            // A newer phone shell can still be paired with an older desktop host.
            if (String(error?.message || error) === missingSource) return {sourcePending: true};
            throw error;
          });
        if (!current()) return;
        if (page?.sourcePending === true || page?.error === missingSource) {
          if (state.canonical && state.total > 0) throw Error(missingSource);
          const changed = state.loading || state.error;
          state.loading = false;
          state.error = '';
          state.failures = 0;
          state.dirty = false;
          if (changed) emit();
          return;
        }
        if (!page || page.error || !Array.isArray(page.steps) || !Number.isSafeInteger(page.cursor) || page.cursor<0 || !Number.isSafeInteger(page.totalSteps) || page.totalSteps<0) throw Error(page?.error || '完整执行记录尚未同步');
        const generation=typeof page.sourceGeneration==='string'?page.sourceGeneration:'';
        const changed=!!generation&&generation!==state.generation;
        const reset = page.reset || changed || forceFull || !state.canonical;
        if (!reset && page.cursor < since) resync('执行记录游标已变化，正在重新同步');
        const removed = page.removed ?? [];
        if (!Array.isArray(removed)) resync('执行记录标识无效，正在重新同步');
        // Hold the last verified view while reindexing the same source. A
        // replacement source must never reuse those rows or their full bodies.
        const bodyCache = reset ? (generation && !changed ? state.bodyCache || state.rows : null) : state.bodyCache;
        const rows = reset ? new Map() : removed.length || page.steps.length ? new Map(state.rows) : state.rows;
        const previousCount = rows.size;
        for (const key of removed) rows.delete(key);
        for (const step of page.steps) {
          if (!step || typeof step.bubbleId!=='string' || !step.bubbleId) resync('执行记录标识无效，正在重新同步');
          const previous = rows.get(step.bubbleId) || bodyCache?.get(step.bubbleId);
          const next = { ...step, _ts: Date.parse(step.createdAt) || 0 };
          if (step.revision && previous?._fullRevision === step.revision) {
            next.detail = previous.detail;
            next._fullRevision = previous._fullRevision;
          }
          rows.set(step.bubbleId, next);
        }
        if (rows.size > page.totalSteps) resync('执行记录来源已变化，正在重新同步');
        if (rows.size < page.totalSteps && rows.size <= previousCount && page.cursor <= since) {
          if (++state.stalled>=2) resync('执行记录分页没有前进，正在重新同步');
          throw Error('执行记录尚未完整同步，稍后重试');
        }
        state.stalled = 0;
        state.rows = rows;
        state.bodyCache = bodyCache;
        if (generation) state.generation = generation;
        state.canonical = true;
        state.forceFull = false;
        state.total = page.totalSteps;
        state.turnStart = Number.isSafeInteger(page.turnStart) ? page.turnStart : null;
        state.turnId = page.turnId || '';
        // Publish the verified index before hydrating bodies. A missing body
        // must not freeze new commands, user boundaries or the loading state.
        state.cursor = page.cursor;
        state.warning = page.warning || '';
        const todo=Array.from(state.rows.values()).filter(step=>step.kind==='text' && step.facet?.activity==='text'
          && step.revision && step._fullRevision!==step.revision);
        state.loading=state.rows.size!==state.total || todo.length>0;
        emit();
        let index=0;
        const hydration=await Promise.allSettled(Array.from({length:Math.min(4,todo.length)},async()=>{
          while(index<todo.length && current()){
            const step=todo[index++],body=await fullBody(transport,id,step.bubbleId);
            if (!current()) return;
            if(state.rows.get(step.bubbleId)===step){step.detail=body.text;step._fullRevision=body.revision;step.revision=body.revision;emit();}
          }
        }));
        const failed=hydration.find(result=>result.status==='rejected');if(failed)throw failed.reason;
        if (!current()) return;
        state.loading = state.rows.size !== state.total;
        if (state.loading) {
          state.dirty = true;
        } else {
          state.error = '';
          state.failures = 0;
          state.bodyCache = null;
        }
        emit();
      } catch (error) {
        if (current()) {
          state.loading = false;
          state.error = String(error?.message || error);
          state.failures = Math.min(state.failures + 1, 5);
          state.dirty = false;
          emit();
        }
      }
      finally {
        state.busy = false;
        const wakePending = state.wakePending;
        state.wakePending = false;
        if (active()) schedule(wakePending ? 0 : state.dirty ? 250 : state.failures ? retryDelay() : 1500);
      }
    }
    state.wake = () => {
      if (!active()) return;
      // Multiple connection events share the next read and keep its cursor.
      if (state.busy) state.wakePending = true;
      else schedule(0);
    };
    if (state.busy) state.dirty = true;
    else schedule(state.failures ? retryDelay() : 0);
    return value();
  }
  root.lingerChatgptMirror = { native, busy, commands, fileSteps, entries, title, commandOutcome, fullBody, terminalBody, completeFeed,
    workflowPromptDispatch, workflowReplyStep, workflowTruncatedResultMatches, workflowDesktopStep };
})(typeof window === 'object' ? window : globalThis);
