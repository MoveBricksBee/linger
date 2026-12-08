/* Shared PC/phone full execution viewer with typed bodies and exact raw records. */
(function (global) {
  'use strict';
  let active = null;
  const el = (tag, text, cls) => {
    const node = document.createElement(tag);
    if (text != null) node.textContent = text;
    if (cls) node.className = cls;
    return node;
  };
  function open(composerId, transport, options) {
    if (active) active.close();
    if (!document.getElementById('linger-archive-style')) {
      const style = el('style'); style.id = 'linger-archive-style';
      style.textContent = '.linger-archive{color-scheme:light dark;background:Canvas;color:CanvasText;border:1px solid #8888;border-radius:14px;width:min(960px,calc(100vw - 24px));height:min(90vh,900px);padding:0;font:14px system-ui;box-sizing:border-box}.linger-archive[open]{display:flex;flex-direction:column}.linger-archive::backdrop{background:#0009}.linger-archive header{display:flex;gap:8px;align-items:center;flex-wrap:wrap;padding:14px;border-bottom:1px solid #8885}.linger-archive header strong{flex:1}.linger-archive button{font:inherit;padding:7px 12px;border:1px solid #8887;border-radius:7px;background:transparent;color:inherit;cursor:pointer}.linger-archive button:disabled{opacity:.5}.linger-archive main{overflow:auto;flex:1;padding:12px;min-height:0;overscroll-behavior:contain}.linger-archive details{border-bottom:1px solid #8884;padding:10px 2px}.linger-archive summary{cursor:pointer;overflow-wrap:anywhere}.linger-archive .archive-note{padding:8px 14px;color:GrayText}.linger-archive .archive-preview{white-space:pre-wrap;color:GrayText;margin:8px 0;overflow-wrap:anywhere}.linger-archive pre{white-space:pre-wrap;overflow-wrap:anywhere;font:13px/1.55 ui-monospace,monospace;tab-size:4;user-select:text}.linger-archive .archive-body-status{color:GrayText;margin:8px 0}.linger-archive .archive-older{display:block;margin:0 auto 12px}';
      document.head.append(style);
    }
    const dialog = el('dialog', null, 'linger-archive');
    dialog.dataset.composerId = composerId;
    const head = el('header');
    const title = el('strong', '完整执行记录');
    const refresh = el('button', '刷新最新'); refresh.type = 'button';
    const liveLabel=el('label',' 自动刷新');
    const live=el('input',null,'archive-live'); live.type='checkbox'; live.checked=!options || options.live!==false;
    liveLabel.prepend(live);
    const close = el('button', '关闭'); close.type = 'button';
    head.append(title, liveLabel, refresh, close);
    const note = el('div', '正在读取执行记录…', 'archive-note');
    const main = el('main');
    const older = el('button', '加载更早记录', 'archive-older'); older.type = 'button'; older.hidden = true;
    const list = el('div', null, 'archive-list'); main.append(older, list);
    dialog.append(head, note, main); document.body.append(dialog);
    let alive = true, busy = false, timer, total = 0, hasEarlier = false, sourceGeneration = '';
    const rows = new Map();
    const request = async body => {
      if (body.kind === 'history') body.watch=Array.from(rows.values()).filter(row=>row.node.open).slice(-32).map(row=>row.step.bubbleId);
      const result = await transport(Object.assign({ composerId, sourceGeneration: body.kind === 'history' && !body.before ? undefined : sourceGeneration || undefined }, body));
      if (!result || result.ok === false) throw Error(result && result.error || '执行记录读取失败');
      return result;
    };
    const ordered = () => Array.from(rows.values()).sort((a,b) => a.step.sequence - b.step.sequence);
    const updateCount = () => {
      note.textContent = '已加载 ' + rows.size + ' / 共 ' + total + ' 条 · 点开任意记录查看正文';
      older.hidden = !hasEarlier;
    };
    function createRow(step) {
      const node = el('details'); node.dataset.stepId = step.bubbleId;
      const summary = el('summary');
      const preview = el('div', null, 'archive-preview');
      const output = el('pre'); output.hidden = true;
      const formatted = el('div', null, 'archive-formatted');
      const rawToggle=el('button','查看原始记录','archive-raw-toggle');rawToggle.type='button';rawToggle.hidden=true;
      rawToggle.onclick=()=>{output.hidden=!output.hidden;rawToggle.textContent=output.hidden?'查看原始记录':'收起原始记录';};
      let presentation;
      const state = el('div', null, 'archive-body-status');
      const more = el('button', '继续读取正文', 'archive-body-more'); more.type = 'button'; more.hidden = true;
      const reload = el('button', '重新读取正文', 'archive-body-reload'); reload.type = 'button'; reload.hidden = true;
      node.append(summary, preview, formatted, rawToggle, output, state, more, reload);
      const row = { step, node, summary, preview, output, state, more, reload, offset:0, revision:'', loaded:false, reading:false };
      async function load(reset) {
        if (row.reading) return;
        if (reset) { row.offset=0; row.revision=''; row.output.textContent=''; row.loaded=false; formatted.replaceChildren(); presentation=null; }
        row.reading=true; more.disabled=true; reload.hidden=true; state.textContent='正在读取正文…';
        try {
          const page = await request({kind:'body',bubbleId:row.step.bubbleId,offset:row.offset,revision:row.revision});
          if (!alive || !node.isConnected) return;
          if (page.sourceGeneration && sourceGeneration && page.sourceGeneration !== sourceGeneration) throw Error('执行记录来源已更新，请刷新后重试');
          if (typeof page.text !== 'string' || !Number.isSafeInteger(page.nextOffset) || page.nextOffset < row.offset || !page.done && page.nextOffset === row.offset || row.revision && page.revision !== row.revision) throw Error('正文分页或版本已变化，请重新读取');
          row.output.hidden=false; row.output.textContent += page.text;
          if (row.offset === 0) presentation={terminal:page.terminal,presentation:page.presentation};
          row.offset=page.nextOffset; row.revision=page.revision; row.loaded=true;
          row.step.revision=page.revision;
          more.hidden=page.done; preview.hidden=true;
          state.textContent='已读取 '+row.offset+' / '+page.totalChars+' 字符'+(page.done?' · 正文已完整读取':'');
          if (page.done && global.lingerFormat) {
            const options={composerId,request:q=>request(q)};
            const full={text:row.output.textContent,...presentation};
            formatted.replaceChildren(global.lingerFormat.content(row.step, row.step.kind==='text'?{kind:'markdown',text:full.text}:global.lingerFormat.body(full,row.step),options));
            row.output.hidden=true;
            rawToggle.hidden=false;
          }
          if (row.offset === 0) row.output.textContent='（无文本内容）';
        } catch (error) { if (alive) { state.textContent=String(error.message || error); reload.hidden=false; } }
        finally { row.reading=false; more.disabled=false; }
      }
      node.addEventListener('toggle', () => { if (node.open && !row.loaded) load(false); });
      more.addEventListener('click', () => load(false));
      reload.addEventListener('click', () => load(true));
      return row;
    }
    function merge(page) {
      if (!Array.isArray(page.steps) || !Number.isSafeInteger(page.totalSteps) || page.totalSteps < 0) throw Error('执行记录分页信息无效');
      const generation = typeof page.sourceGeneration === 'string' ? page.sourceGeneration : '';
      let reset = !!page.reset || !!generation && generation !== sourceGeneration;
      const clear = () => { rows.clear(); list.replaceChildren(); hasEarlier = !!page.hasMore; };
      if (reset) clear();
      if (generation) sourceGeneration = generation;
      total=page.totalSteps;
      for (const step of (page.steps || []).concat(page.watched || [])) {
        if (!step || typeof step.bubbleId !== 'string' || !step.bubbleId) throw Error('执行记录标识无效');
        let row=rows.get(step.bubbleId);
        if (!row) { row=createRow(step); rows.set(step.bubbleId,row); }
        if (row.loaded && row.step.revision !== step.revision) {
          row.state.textContent='内容已更新，可重新读取'; row.reload.hidden=false;
        }
        row.step=step;
        const date = new Date(step.createdAt);
        row.summary.textContent=(Number.isNaN(date.getTime())?'':date.toLocaleString()+' · ')+(step.label || '执行记录')+(step.status?' · '+step.status:'');
        row.preview.textContent=step.detail || '';
      }
      if (rows.size > total) {
        clear(); reset = true;
        for (const step of page.steps) {
          const row = createRow(step); rows.set(step.bubbleId, row);
          row.summary.textContent = step.label || '执行记录'; row.preview.textContent = step.detail || '';
        }
        if (rows.size > total) { clear(); throw Error('执行记录条数不一致，请刷新重试'); }
      }
      for (const row of ordered()) list.append(row.node);
      updateCount();
      return reset;
    }
    async function history(before, initial) {
      if (busy || !alive) return;
      busy=true; older.disabled=true; refresh.disabled=true;
      const height=main.scrollHeight, top=main.scrollTop;
      const follow=initial || height-top-main.clientHeight < 80;
      try {
        const wasEmpty=rows.size===0;
        const newest=ordered().at(-1);
        let page=await request({kind:'history',before:before || ''});
        if (!alive) return;
        if (before || initial || wasEmpty) hasEarlier=page.hasMore;
        const reset = merge(page);
        const seen = new Set(); let pages = 0;
        if (before && page.hasMore && (!page.before || page.before === before)) throw Error('历史分页没有前进，请刷新重试');
        // A burst larger than one page must not leave a hole between live updates.
        while (!reset && !before && newest && page.hasMore && page.steps.length
          && page.steps[0].sequence > newest.step.sequence && !page.steps.some(s=>s.bubbleId===newest.step.bubbleId)) {
          if (!page.before || seen.has(page.before) || ++pages > 64) throw Error('历史分页没有前进，请刷新重试');
          seen.add(page.before);
          const previousRows = rows.size;
          page=await request({kind:'history',before:page.before});
          if (!alive) return;
          if (merge(page)) break;
          if (rows.size <= previousRows) throw Error('历史分页没有新增记录，请刷新重试');
        }
        if (before) main.scrollTop=top+(main.scrollHeight-height);
        else if (follow) main.scrollTop=main.scrollHeight;
        else main.scrollTop=top;
      } catch (error) { if (alive) { if (String(error.message || error).includes('来源已更新')) {sourceGeneration=''; rows.clear(); list.replaceChildren(); hasEarlier=false;} note.textContent=String(error.message || error); } }
      finally { busy=false; older.disabled=false; refresh.disabled=false; }
    }
    older.addEventListener('click', () => history(ordered()[0]?.step.bubbleId));
    refresh.addEventListener('click', () => history(null));
    function polling(on){clearInterval(timer);if(on)timer=setInterval(()=>{if(alive&&!document.hidden)history(null);},2000);}
    live.addEventListener('change',()=>{polling(live.checked);if(options&&options.onLiveChange)options.onLiveChange(live.checked);if(live.checked)history(null);});
    close.addEventListener('click', () => dialog.close());
    dialog.addEventListener('close', () => { alive=false; clearInterval(timer); dialog.remove(); if(active===dialog)active=null; });
    active=dialog; dialog.showModal(); history(null,true);
    polling(live.checked);
    return dialog;
  }
  function closeFor(composerId) {
    if (active?.dataset.composerId === composerId) active.close();
  }
  global.lingerMirrorArchive={open,closeFor};
})(window);
