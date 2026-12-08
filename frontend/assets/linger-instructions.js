/* Shared session-bound inventory, mounted in the existing conversation menu. */
(() => {
  'use strict';
  if (window.lingerInstructions) return;
  let sequence = 0;
  const clientTag = Math.random().toString(36).slice(2, 10);
  const uiId = () => 'instructions-' + Date.now().toString(36) + '-' + clientTag + '-' + (++sequence);
  const make = (tag, cls, text) => {
    const node = document.createElement(tag);
    if (cls) node.className = cls;
    if (text != null) node.textContent = text;
    return node;
  };
  const sources = { project: '项目', nested: '子目录', ancestor: '父级项目', user: '用户', import: '导入', plugin: '插件', agent_resource: 'Agent 声明', linger: 'Linger 注入' };
  const modes = { always: '始终适用', conditional: '按条件适用', manual: '手动调用', host_managed: '宿主注入配置', unknown: '触发方式待确认' };
  const hostEvidence = {
    native_catalog_enabled: '宿主目录确认：已启用；本回合使用情况待确认',
    native_catalog_disabled: '宿主目录确认：已停用',
    native_catalog_listed: '宿主目录已列出，启用状态待确认',
    native_catalog_absent: '宿主技能目录未列出此技能',
    native_catalog_unverified: '宿主目录覆盖有限，仍待核对',
  };
  const errorText = error => error?.message || String(error);
  const snapshotExpired = '目录快照已过期，请刷新后查看原文';
  async function renderInstructionMarkdown(source) {
    const frontmatter = source.match(/^(?:\uFEFF)?---[ \t]*\r?\n[\s\S]*?\r?\n(?:---|\.\.\.)[ \t]*(?:\r?\n|$)/);
    const template = make('template');
    template.innerHTML = await window.lingerArtifacts.renderMarkdown(frontmatter ? source.slice(frontmatter[0].length) : source);
    // Inventory paths refer to the paired computer, not the WebView's URL.
    // Keep images inert so viewing a document never sends image requests.
    for (const image of template.content.querySelectorAll('img')) image.replaceWith(image.alt);
    for (const link of template.content.querySelectorAll('a[href]')) {
      const href = link.getAttribute('href');
      if (!/^https?:\/\//i.test(href)) {
        link.title = href;
        link.removeAttribute('href');
      }
    }
    if (!template.content.hasChildNodes()) template.content.append('文档没有正文');
    return template.content;
  }
  const displayPath = path => (path || '').replace(/^\\\\\?\\UNC\\/i, '\\\\').replace(/^\\\\\?\\(?=[a-z]:)/i, '');
  const icon = name => {
    const paths = { close: 'm6 6 12 12M6 18 18 6', chevron: 'm8 10 4 4 4-4', search: 'm21 21-4.4-4.4M19 10.5a8.5 8.5 0 1 1-17 0 8.5 8.5 0 0 1 17 0', refresh: 'M20 7v5h-5M4 17v-5h5M6.1 6.1a8 8 0 0 1 13.1 3M4.8 14.9a8 8 0 0 0 13.1 3', catalog: 'M4 4h6l2 2h8v14H4zM8 11h8M8 15h5', layers: 'm12 3 10 5-10 5L2 8zM2 12l10 5 10-5M2 16l10 5 10-5' };
    const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    for (const [key, value] of Object.entries({ viewBox: '0 0 24 24', fill: 'none', stroke: 'currentColor', 'stroke-width': '1.7', 'stroke-linecap': 'round', 'stroke-linejoin': 'round', 'aria-hidden': 'true' })) svg.setAttribute(key, value);
    const path = document.createElementNS(svg.namespaceURI, 'path'); path.setAttribute('d', paths[name]); svg.append(path); return svg;
  };
  window.lingerInstructions = {
    bind(context, menu) {
      const signal = context.life.signal;
      const info = () => context.getAutomationContext?.() || window.lingerAutonomousContext?.() || {};
      const on = (node, event, listener) => node.addEventListener(event, listener, { signal });
      const button = (text, action) => {
        const node = make('button', '', text); node.type = 'button';
        on(node, 'click', action); return node;
      };
      const entry = button('', () => open());
      entry.className = 'instructions-menu-entry chat-action-entry'; entry.setAttribute('aria-haspopup', 'dialog');
      entry.setAttribute('aria-expanded', 'false');
      const entryIcon = make('span', 'instructions-entry-icon chat-action-icon'); entryIcon.append(icon('layers'));
      const entryText = make('span', 'instructions-entry-text chat-action-text');
      const entryLabel = make('span', 'instructions-entry-label chat-action-label', 'Skills / Rules'); entryLabel.id = uiId();
      const entryHint = make('span', 'instructions-entry-hint chat-action-hint', '技能与规则'); entryHint.id = uiId();
      const entryArrow = make('span', 'instructions-entry-arrow chat-action-arrow'); entryArrow.setAttribute('aria-hidden', 'true');
      entryText.append(entryLabel, entryHint); entry.append(entryIcon, entryText, entryArrow);
      entry.setAttribute('aria-labelledby', entryLabel.id); entry.setAttribute('aria-describedby', entryHint.id);
      menu.append(entry);
      const shell = make('dialog', 'linger-instructions');
      if (context.desktop) shell.classList.add('desktop-instructions');
      shell.setAttribute('role', 'dialog');
      shell.id = uiId(); entry.setAttribute('aria-controls', shell.id);
      shell.setAttribute('aria-label', 'Skills / Rules 管理'); shell.setAttribute('aria-modal', 'true');
      const chrome = make('div', 'instructions-chrome');
      const heading = make('header', 'instructions-heading');
      const title = make('h2', '', 'Skills / Rules'); title.tabIndex = -1;
      const project = make('p', 'instructions-project'); project.hidden = true;
      const headingText = make('div', 'instructions-heading-text'); headingText.append(title, project);
      const identity = make('div', 'instructions-identity');
      const mark = make('span', 'instructions-mark'); mark.append(icon('layers'));
      identity.append(mark, headingText);
      const closeButton = button('', () => close()); closeButton.append(icon('close'));
      closeButton.className = 'instructions-close';
      closeButton.setAttribute('aria-label', '关闭');
      closeButton.title = '关闭 · Esc';
      heading.append(identity, closeButton);
      const target = make('p', 'instructions-target');
      const host = make('span', 'instructions-host');
      const workspace = make('span', 'instructions-workspace'); target.append(host, workspace);
      const toolbar = make('div', 'instructions-toolbar');
      const tabs = make('div', 'instructions-tabs'); tabs.setAttribute('role', 'tablist'); tabs.setAttribute('aria-label', '资源类型');
      tabs.append(make('span', 'instructions-tab-indicator'));
      const tabButtons = ['skill', 'rule'].map(kind => {
        const tab = button(kind === 'skill' ? 'Skills' : 'Rules', () => select(kind));
        tab.setAttribute('role', 'tab'); tab.dataset.kind = kind;
        on(tab, 'keydown', event => {
          if (!['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(event.key)) return;
          event.preventDefault(); select(event.key === 'Home' ? 'skill' : event.key === 'End' ? 'rule' : kind === 'skill' ? 'rule' : 'skill');
          tabButtons.find(button => button.dataset.kind === selected).focus();
        });
        tabs.append(tab); return tab;
      });
      const refresh = button('刷新', () => { if (!refresh.disabled) load(); });
      refresh.className = 'instructions-refresh';
      refresh.replaceChildren(icon('refresh'), make('span', 'instructions-tool-label', '刷新'));
      refresh.setAttribute('aria-label', '刷新目录'); refresh.title = '刷新目录';
      const observe = button('', verifyHost);
      observe.className = 'instructions-observe';
      observe.append(icon('catalog'), make('span', '', '核对技能'));
      observe.setAttribute('aria-label', '核对宿主技能目录'); observe.title = '核对宿主技能目录';
      toolbar.append(tabs, refresh, observe);
      const filters = make('div', 'instructions-filters');
      const search = make('input'); search.type = 'search'; search.placeholder = '搜索'; search.setAttribute('aria-label', '搜索资源名称、描述或路径');
      const searchField = make('label', 'instructions-search'); searchField.append(icon('search'), search);
      const source = make('select'); source.setAttribute('aria-label', '资源来源');
      const sourceField = make('label', 'instructions-source'); sourceField.append(source, icon('chevron'));
      filters.append(searchField, sourceField);
      const status = make('p', 'instructions-status'); status.setAttribute('role', 'status'); status.dataset.tone = 'idle'; status.hidden = true;
      const content = make('section', 'instructions-content'); content.setAttribute('role', 'tabpanel');
      const results = make('div', 'instructions-results');
      const resultCount = make('span', 'instructions-result-count'); resultCount.setAttribute('role', 'status');
      const clearFilters = button('清除筛选', () => { search.value = ''; source.value = ''; filter(); search.focus(); });
      clearFilters.hidden = true; results.append(resultCount, clearFilters);
      content.id = uiId();
      for (const tab of tabButtons) { tab.id = uiId(); tab.setAttribute('aria-controls', content.id); }
      const coverage = make('details', 'instructions-coverage');
      coverage.append(make('summary', '', '来源信息'), target);
      coverage.append(make('p', 'instructions-coverage-note', '此处列出已发现的本机来源。本回合是否使用仍需宿主确认。'));
      const gaps = make('ul'); coverage.append(gaps);
      const feedback = make('div', 'instructions-feedback'); feedback.append(status, results);
      chrome.append(heading, toolbar, filters, feedback);
      shell.append(chrome, content, coverage);
      const resizeHandle = context.desktop ? button('', event => { if (event.detail === 0) resetPanelSize(); }) : null;
      if (resizeHandle) {
        resizeHandle.className = 'instructions-resize';
        resizeHandle.setAttribute('aria-label', '调整弹窗大小');
        resizeHandle.title = '拖动调整大小，方向键微调，回车恢复默认';
        shell.append(resizeHandle);
      }
      context.root.append(shell);
      const backdrop = make('div', 'instructions-fallback-backdrop'); backdrop.hidden = true;
      context.root.append(backdrop);
      let opened = false, selected = 'skill', sessionId = '', version = 0, data = null, monitor;
      let historyToken = '', closingHistory = false;
      let pendingScan = null;
      let listingNotice = null, hostNotice = null, verification = null, mutation = null, stale = false;
      let closeTimer = null;
      let panelDrag = null;
      const rowViews = new Map();
      const inertNodes = new Map();
      const reduceMotion = () => window.matchMedia('(prefers-reduced-motion: reduce)').matches || document.documentElement.dataset.perf === 'max';
      const request = request => context.desktop
        ? window.__TAURI_INTERNALS__.invoke('instruction_request', { request })
        : window.lingerMobileApi('/api/instructions', request, { background: true });

      function sameSession(expected) {
        return opened && sessionId === expected && info().sessionId === expected;
      }
      function canUseInventory() {
        return Boolean(data && data.context.bindingStatus !== 'unavailable' && !pendingScan && !mutation && !stale);
      }
      function updateActions() {
        const usable = canUseInventory();
        const supported = data?.capabilities?.observeHost ?? (data?.context.engine === 'chatgpt' && data.context.transport === 'silent');
        refresh.disabled = Boolean(pendingScan || mutation);
        observe.hidden = !supported || selected !== 'skill' || !data?.resources.some(row => row.kind === 'skill');
        observe.disabled = !usable || Boolean(verification);
        observe.setAttribute('aria-busy', String(Boolean(verification)));
        content.setAttribute('aria-busy', String(Boolean(pendingScan)));
        search.disabled = source.disabled = !data;
        for (const control of content.querySelectorAll('.instructions-toggle,.instructions-confirm-apply,.instructions-reader-controls button')) {
          control.disabled = !usable && control.getAttribute('aria-disabled') !== 'true';
        }
      }
      function paintStatus() {
        const notice = listingNotice || (selected === 'skill' && hostNotice);
        status.dataset.tone = notice?.tone || 'idle';
        status.textContent = notice?.text || '';
        status.hidden = !notice;
      }
      function filter() {
        render();
        content.scrollTop = 0;
      }
      function select(kind) {
        const previousKind = selected;
        selected = kind;
        shell.dataset.panel = kind;
        for (const tab of tabButtons) {
          const active = tab.dataset.kind === kind;
          tab.setAttribute('aria-selected', String(active)); tab.tabIndex = active ? 0 : -1;
        }
        content.setAttribute('aria-label', kind === 'skill' ? 'Skills' : 'Rules');
        content.setAttribute('aria-labelledby', tabButtons.find(tab => tab.dataset.kind === kind).id);
        filter();
        window.lingerInteractions?.view?.(content, kind, {
          initial: false, direction: kind === 'skill' ? -1 : 1, distance: 8, duration: 185, force: previousKind !== kind,
        });
      }
      function updateSourceChoices(rows) {
        const available = new Set(rows.map(row => row.sourceKind));
        const choices = [['', '全部来源'], ...Object.entries(sources).filter(([value]) => available.has(value))];
        if (source.options.length !== choices.length || choices.some(([value], index) => source.options[index]?.value !== value)) {
          const previous = source.value;
          source.replaceChildren(...choices.map(([value, label]) => {
            const option = make('option', '', label); option.value = value; return option;
          }));
          source.value = available.has(previous) ? previous : '';
        }
        sourceField.dataset.active = String(Boolean(source.value));
      }
      function updateReaderSize() {
        shell.dataset.reading = String([...rowViews.values()].some(view => view.readerMode));
      }
      function render() {
        const scrollTop = content.scrollTop;
        const activeCard = document.activeElement?.closest('.instructions-resource');
        const focus = activeCard && { id: activeCard.dataset.resourceId, cls: document.activeElement.className, tag: document.activeElement.tagName };
        for (const view of rowViews.values()) view.paintReader = null;
        content.replaceChildren();
        const candidates = data?.resources.filter(row => row.kind === selected) || [];
        const counts = { skill: 0, rule: 0 };
        for (const row of data?.resources || []) if (Object.hasOwn(counts, row.kind)) counts[row.kind]++;
        shell.dataset.compact = String(Math.max(counts.skill, counts.rule) <= 3);
        updateReaderSize();
        updateSourceChoices(candidates);
        const query = search.value.trim().toLocaleLowerCase();
        clearFilters.hidden = !data || (!query && !source.value);
        results.hidden = clearFilters.hidden;
        gaps.replaceChildren();
        paintStatus();
        for (const tab of tabButtons) {
          const kind = tab.dataset.kind;
          const label = kind === 'skill' ? 'Skills' : 'Rules';
          tab.replaceChildren(make('span', '', label));
          tab.removeAttribute('aria-label');
          if (data) {
            const unavailable = data.capabilities?.[kind] === 'unavailable';
            tab.append(make('span', 'instructions-tab-count', unavailable ? ' —' : ' ' + counts[kind]));
            if (unavailable) tab.setAttribute('aria-label', label + '，目录暂不可用');
          }
        }
        if (!data) {
          if (pendingScan) {
            const skeleton = make('div', 'instructions-skeleton'); skeleton.setAttribute('aria-hidden', 'true');
            for (let i = 0; i < 2; i++) skeleton.append(make('div', 'instructions-skeleton-row'));
            content.append(skeleton);
          } else if (listingNotice?.tone === 'error') {
            content.append(make('p', 'instructions-empty', '目录读取失败，请刷新重试。'));
          }
          updateActions();
          return;
        }
        for (const gap of data.coverage?.byKind?.[selected]?.gaps || data.coverage?.gaps || []) gaps.append(make('li', '', gap));
        for (const item of data.coverage?.sources || []) {
          if (item.kind !== selected || (!item.present && !item.errors?.length)) continue;
          const label = item.status === 'complete' ? '候选目录已枚举' : item.status === 'unavailable' ? '候选目录无法枚举' : '候选目录部分枚举';
          gaps.append(make('li', 'instructions-path', (sources[item.sourceKind] || item.sourceKind) + ' · ' + label + ' · ' + item.path));
        }
        const rows = candidates.filter(row => (!source.value || row.sourceKind === source.value)
          && (!query || [row.name, row.description, row.path].join(' ').toLocaleLowerCase().includes(query)));
        resultCount.textContent = rows.length + ' / ' + candidates.length + ' 项';
        if (!rows.length) {
          const empty = data.capabilities?.[selected] === 'unavailable' ? '此类资源目录暂不可用，请展开下方查看原因。' : '当前目录未发现此类资源，可展开下方查看覆盖范围。';
          content.append(make('p', 'instructions-empty', query || source.value ? '没有匹配的资源，请调整筛选。' : empty));
        }
        const names = new Map();
        for (const row of candidates) names.set(row.name, (names.get(row.name) || 0) + 1);
        const projectPath = displayPath(data.context.workspace);
        for (const row of rows) {
          const disabled = row.configuredMode === 'disabled';
          let view = rowViews.get(row.resourceId);
          if (!view || view.revision !== row.contentRevision || view.disabled !== disabled) {
            view = { revision: row.contentRevision, disabled, expanded: view?.expanded || false,
              original: null, readerMode: null, reading: false, readError: '' };
            rowViews.set(row.resourceId, view);
          }
          const card = make('article', 'instructions-resource');
          card.dataset.resourceId = row.resourceId;
          card.dataset.disabled = String(disabled);
          const header = make('span', 'instructions-resource-heading');
          const badge = make('span', 'instructions-readonly instructions-chip' + (disabled ? ' instructions-chip--danger' : row.controllable ? ' instructions-chip--ok' : ''), disabled ? '来源已停用' : row.controllable ? '可管理' : '只读');
          badge.id = uiId();
          badge.title = row.controllable ? '可在详情中管理来源文件' : '此来源仅支持查看';
          const name = make('span', 'instructions-resource-name', row.name); name.id = uiId();
          const tags = make('span', 'instructions-resource-tags');
          const sourceLabel = make('span', 'instructions-resource-source', sources[row.sourceKind] || row.sourceKind);
          sourceLabel.dataset.scope = row.sourceKind;
          sourceLabel.id = uiId(); tags.append(sourceLabel);
          if (disabled) tags.append(badge);
          header.append(name, tags);
          const overview = make('h3', 'instructions-resource-overview'); overview.append(header);
          overview.setAttribute('aria-labelledby', name.id);
          const path = displayPath(row.path);
          const localPath = projectPath && (path.startsWith(projectPath + '/') || path.startsWith(projectPath + '\\'))
            ? path.slice(projectPath.length + 1) : path;
          const preview = names.get(row.name) > 1 ? localPath : row.description;
          const description = preview ? make('span', 'instructions-description', preview) : null;
          if (description && names.get(row.name) > 1) description.id = uiId();
          if (description) overview.append(description);
          const meta = make('p', 'instructions-meta');
          if (!disabled) {
            const modeChip = make('span', 'instructions-chip instructions-chip--mode', modes[row.configuredMode] || row.configuredMode);
            modeChip.dataset.mode = row.configuredMode;
            meta.append(modeChip, badge);
          }
          const evidence = make('p', 'instructions-evidence', hostEvidence[row.observedLoaded] || '加载状态待确认');
          evidence.dataset.state = row.observedLoaded || 'unknown';
          const details = make('details', 'instructions-details');
          details.open = view.expanded;
          const summary = make('summary', 'instructions-resource-summary');
          summary.setAttribute('aria-labelledby', name.id);
          summary.setAttribute('aria-describedby', [sourceLabel.id, disabled && badge.id, description?.id].filter(Boolean).join(' '));
          summary.append(overview);
          const detailBody = make('div', 'instructions-detail-body');
          details.append(summary, detailBody);
          if (meta.childElementCount) detailBody.append(meta);
          let disclosureMotion = null;
          const finishDisclosure = () => {
            details.open = view.expanded;
            detailBody.inert = false;
            summary.removeAttribute('aria-expanded');
            delete card.dataset.revealing;
          };
          on(summary, 'click', event => {
            event.preventDefault();
            const from = card.offsetHeight;
            disclosureMotion?.cancel(); disclosureMotion = null;
            view.expanded = !view.expanded;
            finishDisclosure();
            if (reduceMotion() || !card.animate) return;
            const to = card.offsetHeight;
            if (Math.abs(to - from) < 2) return;
            card.dataset.revealing = view.expanded ? 'opening' : 'closing';
            if (!view.expanded) {
              // Keep the outgoing content painted while the row shrinks.
              details.open = true;
              detailBody.inert = true;
              summary.setAttribute('aria-expanded', 'false');
            }
            const motion = card.animate([{height: from + 'px'}, {height: to + 'px'}], {
              duration: view.expanded ? 240 : 195, easing: 'cubic-bezier(.16,1,.3,1)', fill: 'forwards',
            });
            disclosureMotion = motion;
            const settle = () => {
              if (disclosureMotion !== motion) return;
              disclosureMotion = null;
              finishDisclosure(); motion.cancel();
            };
            motion.finished.then(settle, settle);
          });
          if (row.description) detailBody.append(make('p', 'instructions-full-description', row.description));
          detailBody.append(evidence);
          detailBody.append(make('p', 'instructions-detail-label', '来源文件'));
          detailBody.append(make('p', 'instructions-path', path));
          if (row.controllable) detailBody.append(fileActions(row, summary));
          if (row.reason) detailBody.append(make('p', '', row.reason));
          for (const field of ['paths','globs']) {
            if (row.conditions?.[field]) detailBody.append(make('p','instructions-path','条件声明 '+field+'：'+row.conditions[field]+'；当前是否匹配待宿主确认。'));
          }
          if (row.integrationRole) detailBody.append(make('p', '', '包含 Linger 等待或回传指令，修改时需要核对接管影响。'));
          for (const parent of row.importChain || []) detailBody.append(make('p', 'instructions-path', '导入来源 ' + displayPath(parent)));
          for (const declaration of row.configurationObservations || []) {
            const scope = { user: '用户配置', project: '项目配置', project_local: '项目本地配置' }[declaration.scope] || '配置文件';
            const value = { off: '隐藏', on: '显示', 'name-only': '仅名称', 'user-invocable-only': '仅手动可见', excluded: '排除加载' }[declaration.value] || declaration.value;
            detailBody.append(make('p', 'instructions-meta', scope + '声明：' + value + '；宿主采用情况待确认。'));
            detailBody.append(make('p', 'instructions-path', displayPath(declaration.sourcePath)));
            if (declaration.impact) detailBody.append(make('p', '', declaration.impact));
          }
          detailBody.append(documentReader(row, view));
          card.append(details); content.append(card);
        }
        updateActions();
        content.scrollTop = scrollTop;
        if (focus) {
          const card = [...content.children].find(node => node.dataset.resourceId === focus.id);
          const target = [...(card?.querySelectorAll('button,summary,[tabindex]') || [])].find(node => node.className === focus.cls && node.tagName === focus.tag);
          (target?.getClientRects().length ? target : card?.querySelector('summary'))?.focus({ preventScroll: true });
        }
      }

      function fileActions(row, summary) {
        const restore = row.configuredMode === 'disabled';
        const userSource = row.sourceKind === 'user';
        const group = make('div', 'instructions-file-actions');
        const confirmation = make('div', 'instructions-confirmation'); confirmation.hidden = true;
        const prompt = make('p', '', (restore ? '把备份恢复为原文件。' : '把原文件移到同目录备份，之后可恢复。') +
          (userSource ? '影响使用此用户来源的所有项目。' : '影响此项目。') + '宿主可能需要重新加载。');
        prompt.id = uiId();
        confirmation.setAttribute('role', 'group'); confirmation.setAttribute('aria-labelledby', prompt.id);
        const toggle = button(restore ? '恢复原文件' : userSource ? '停用用户来源' : '停用项目来源', () => {
          if (!canUseInventory()) return;
          toggle.hidden = true; confirmation.hidden = false;
          cancel.focus();
        });
        toggle.className = 'instructions-toggle';
        toggle.dataset.restore = String(restore);
        const cancel = button('取消', () => {
          confirmation.hidden = true; toggle.hidden = false; toggle.focus();
        });
        const apply = button(restore ? '确认恢复' : '确认停用', () => {
          if (!canUseInventory()) return;
          confirmation.hidden = true; toggle.hidden = false; summary.focus({ preventScroll: true });
          changeFile(row, restore);
        });
        apply.className = 'instructions-confirm-apply';
        apply.dataset.restore = String(restore);
        on(confirmation, 'keydown', event => {
          if (event.key !== 'Escape') return;
          event.preventDefault(); event.stopPropagation(); cancel.click();
        });
        const buttons = make('div', 'instructions-confirm-buttons'); buttons.append(cancel, apply);
        confirmation.append(prompt, buttons);
        group.append(toggle, confirmation);
        return group;
      }

      function documentReader(row, view) {
        const reader = make('div', 'instructions-preview');
        const controls = make('div', 'instructions-reader-controls');
        const region = make('div'); region.id = uiId();
        const original = make('pre', 'instructions-original'); original.tabIndex = 0;
        const markdown = make('article', 'instructions-markdown linger-artifact-markdown'); markdown.tabIndex = 0;
        const selectMode = mode => {
          if (!canUseInventory() || view.reading) return;
          if (view.original !== null) {
            view.readerMode = view.readerMode === mode ? null : mode;
            updateReaderSize(); view.paintReader(Boolean(view.readerMode));
            return;
          }
          readOriginal(row, view, mode);
        };
        const preview = button('预览', () => selectMode('preview'));
        preview.className = 'instructions-render';
        const read = button('查看原文', () => selectMode('original'));
        read.className = 'instructions-read';
        for (const control of [preview, read]) control.setAttribute('aria-controls', region.id);
        const paintControl = (control, active, label, retry, close) => {
          control.setAttribute('aria-disabled', String(view.reading));
          control.setAttribute('aria-expanded', String(active));
          control.textContent = active ? (view.reading ? '正在读取…' : view.readError ? retry : close) : label;
        };
        let renderingStarted = false;
        async function paintMarkdown(reveal) {
          renderingStarted = true;
          markdown.setAttribute('aria-busy', 'true');
          markdown.textContent = '正在生成预览…';
          try {
            view.markdown ??= renderInstructionMarkdown(view.original);
            const fragment = await view.markdown;
            markdown.replaceChildren(fragment.cloneNode(true));
          } catch {
            markdown.textContent = '预览加载失败，请查看原文。';
          } finally {
            markdown.setAttribute('aria-busy', 'false');
            if (reveal) revealReader(markdown);
          }
        }
        view.paintReader = (reveal = false) => {
          const mode = view.readerMode;
          const showMarkdown = mode === 'preview' && view.original !== null;
          markdown.hidden = !showMarkdown;
          original.hidden = !mode || showMarkdown;
          original.textContent = view.reading ? '正在读取原文…' : view.original ?? view.readError;
          original.setAttribute('aria-busy', String(view.reading));
          paintControl(preview, mode === 'preview', '预览', '重试预览', '收起预览');
          paintControl(read, mode === 'original', '查看原文', '重试读取', '收起原文');
          if (showMarkdown && !renderingStarted) paintMarkdown(reveal);
          else if (reveal) revealReader(showMarkdown ? markdown : original);
        };
        view.paintReader();
        controls.append(preview, read);
        region.append(original, markdown);
        reader.append(controls, region);
        return reader;
      }
      async function readOriginal(row, view, mode) {
        const inventory = data, expected = sessionId, binding = inventory.context.contextId;
        const resourceId = row.resourceId;
        const bound = () => sameSession(expected) && data?.context.contextId === binding;
        const current = () => bound() && rowViews.get(resourceId) === view;
        const readFrom = (resource, inventoryRevision) => request({ action: 'content', sessionId: expected,
          contextId: binding, resourceId, contentRevision: resource.contentRevision, inventoryRevision });
        const showReading = () => {
          view.reading = true; view.readerMode = mode; view.readError = '';
          updateReaderSize(); view.paintReader?.();
        };
        showReading();
        try {
          let result;
          try {
            result = await readFrom(row, inventory.revision);
          } catch (error) {
            if (errorText(error) !== snapshotExpired) throw error;
            if (!current()) return;
            if (mutation) throw Error('目录正在更新，请稍后重试。');
            const refreshResult = pendingScan?.response || (data === inventory ? load() : null);
            const refreshVersion = version;
            await refreshResult;
            if (version !== refreshVersion || !bound()) return;
            if (!canUseInventory()) throw Error('目录刷新失败，请刷新后重试。');
            const refreshedRow = data.resources.find(resource => resource.resourceId === resourceId);
            if (!refreshedRow) {
              listingNotice = { tone: 'error', text: '此资源已从当前目录移除。' };
              paintStatus();
              return;
            }
            const refreshedView = rowViews.get(resourceId);
            if (refreshedView !== view) {
              if (!refreshedView || refreshedView.reading || refreshedView.original !== null) return;
              view.reading = false;
              view = refreshedView;
              showReading();
            }
            result = await readFrom(refreshedRow, data.revision);
          }
          if (!current()) return;
          if (typeof result?.text !== 'string') throw Error('后端未返回原文，请刷新后重试。');
          view.original = result.text;
        } catch (error) {
          if (current()) view.readError = errorText(error);
        } finally {
          view.reading = false;
          if (current()) {
            if (view.original === null && !view.readError) view.readerMode = null;
            updateReaderSize();
            view.paintReader?.(view.original !== null);
            updateActions();
          }
        }
      }
      async function revealReader(body) {
        const resizes = (shell.getAnimations?.() || []).filter(animation => animation.transitionProperty === 'height');
        await Promise.allSettled(resizes.map(animation => animation.finished));
        if (!opened || body.hidden || !body.getClientRects().length || body.closest('.instructions-detail-body').inert) return;
        const rect = body.getBoundingClientRect();
        const overflow = rect.top + Math.min(rect.height, 112) - content.getBoundingClientRect().bottom + 10;
        if (overflow > 0) content.scrollBy({ top:overflow, behavior:reduceMotion() ? 'auto' : 'smooth' });
      }
      function cancelScan() {
        const scan = pendingScan; pendingScan = null;
        if (scan) Promise.resolve().then(() => request({ action: 'cancel', ...scan.params })).catch(() => {});
      }
      async function verifyHost() {
        if (observe.hidden || observe.disabled) return;
        const inventory = data, expected = sessionId;
        const check = {};
        verification = check;
        listingNotice = null;
        hostNotice = { tone: 'busy', text: '正在核对宿主技能目录…' };
        paintStatus(); updateActions();
        const current = () => sameSession(expected) && data === inventory && verification === check;
        try {
          const result = await request({ action: 'observe_host', sessionId: expected,
            contextId: inventory.context.contextId, inventoryRevision: inventory.revision });
          if (!current()) return;
          if (result?.ok !== true || !Array.isArray(result.rows) ||
              (result.contextId && result.contextId !== inventory.context.contextId)) {
            throw Error('宿主未返回当前项目的技能目录。');
          }
          const partial = result.complete === false || Boolean(result.errors?.length);
          const evidence = new Map(result.rows.map(item => [item.resourceId, item.state]));
          for (const row of inventory.resources) {
            if (row.kind !== 'skill') continue;
            const state = evidence.get(row.resourceId);
            row.observedLoaded = partial && state === 'native_catalog_absent' ? 'native_catalog_unverified' : state;
          }
          hostNotice = partial
            ? { tone: 'warning', text: '宿主目录只核对了部分来源，展开条目查看结果。' }
            : { tone: 'ok', text: '宿主技能目录已核对，展开条目查看结果。' };
          render();
        } catch (error) {
          if (current()) hostNotice = { tone: 'error', text: '宿主目录核对失败。' + errorText(error) };
        } finally {
          if (verification === check) {
            verification = null; paintStatus(); updateActions();
          }
        }
      }

      async function changeFile(row, enabled) {
        if (!canUseInventory() || !sameSession(sessionId)) return;
        const expected = sessionId, binding = data.context.contextId, openVersion = version;
        const operation = { action: 'toggle', sessionId: expected, contextId: binding, resourceId: row.resourceId,
          contentRevision: row.contentRevision, inventoryRevision: data.revision, enabled, operationId: uiId() };
        mutation = operation;
        verification = hostNotice = null;
        listingNotice = { tone: 'busy', text: enabled ? '正在恢复原文件…' : '正在停用来源文件…' };
        paintStatus(); updateActions();
        let outcome;
        try {
          const result = await request(operation);
          if (result?.ok === true && (result.enabled === undefined || result.enabled === enabled)) {
            outcome = { tone: 'ok', text: enabled ? '原文件已恢复，宿主加载待确认。' : '来源文件已停用，宿主加载待确认。' };
          } else {
            outcome = { tone: 'error', text: result?.conflict ? '原文件或备份存在冲突，已保留现有文件。' : '文件操作未确认，请查看刷新后的文件状态。' };
          }
        } catch (error) {
          const message = errorText(error);
          const reasons = {
            instruction_snapshot_expired: '目录快照已过期。',
            instruction_content_changed: '来源文件内容已变更。',
            instruction_source_or_backup_changed: '原文件或备份已变化。',
            instruction_source_read_only: '此来源仅支持查看。',
            offline: '配对电脑暂时离线。',
          };
          outcome = { tone: 'error', text: '文件操作未确认。' + (reasons[message] || message) };
        } finally {
          mutation = null;
        }
        if (sameSession(expected) && (!data || data.context.contextId === binding)) {
          await load(version === openVersion ? { ...outcome, binding } : null);
        } else {
          updateActions();
        }
      }

      async function load(afterChange = null) {
        if (!opened) return;
        cancelScan();
        const token = ++version;
        const expected = sessionId;
        const scan = { params: { requestId: uiId(), sessionId: expected } }; pendingScan = scan;
        verification = hostNotice = null;
        listingNotice = { tone: 'busy', text: data ? '正在刷新目录…' : '正在读取目录…' };
        if (data) { paintStatus(); updateActions(); } else render();
        const current = () => sameSession(expected) && token === version;
        try {
          scan.response = request({ action: 'list', ...scan.params });
          const result = await scan.response;
          if (!current()) return;
          if (!result?.context || !Array.isArray(result.resources)) throw Error('当前后端尚未提供资源目录，请升级后重试。');
          if (data?.context.contextId !== result.context.contextId) rowViews.clear();
          const revisions = new Map(result.resources.map(row => [row.resourceId, row]));
          for (const [id, view] of rowViews) {
            const row = revisions.get(id);
            if (!row) rowViews.delete(id);
            else if (row.contentRevision !== view.revision || (row.configuredMode === 'disabled') !== view.disabled) {
              rowViews.set(id, { revision: row.contentRevision, disabled: row.configuredMode === 'disabled',
                expanded: view.expanded, original: null, readerMode: null, reading: false, readError: '' });
            }
          }
          data = result;
          stale = false;
          host.textContent = (context.desktop ? '此电脑' : '配对电脑') + ' · ' + result.context.engine + ' / ' + result.context.transport;
          const workspacePath = displayPath(result.context.workspace);
          workspace.textContent = workspacePath || '项目归属待确认'; workspace.title = workspace.textContent;
          project.textContent = workspacePath.replace(/[\\/]+$/, '').split(/[\\/]/).at(-1);
          project.title = workspacePath;
          project.hidden = !project.textContent || result.context.bindingStatus === 'unavailable';
          target.title = '执行主机 ' + result.context.hostId;
          listingNotice = result.context.bindingStatus === 'unavailable'
            ? { tone: 'error', text: '项目归属待确认，宿主绑定后请刷新。' }
            : afterChange?.binding === result.context.contextId ? afterChange : null;
        } catch (error) {
          if (current()) {
            stale = true;
            const message = errorText(error);
            const legacy = error?.status === 404 || /unknown command|command.*not found|\b404\b|^not[_ ]found$/i.test(message);
            let text = legacy ? '当前后端尚未提供资源目录，请升级后重试。' :
              message === 'offline' ? '配对电脑暂时离线，连接后请刷新。' : '目录读取失败，请刷新重试。' + message;
            if (afterChange) text = afterChange.text + ' ' + text;
            listingNotice = { tone: 'error', text };
            if (!data) host.textContent = '执行主机信息暂不可用';
          }
        } finally {
          if (pendingScan === scan) pendingScan = null;
          if (current()) render();
        }
      }
      function syncViewport() {
        const viewport = context.desktop ? null : window.visualViewport;
        const height = viewport?.height || window.innerHeight;
        if (!context.desktop) {
          shell.style.setProperty('--instructions-viewport', height + 'px');
          shell.style.setProperty('--instructions-bottom', Math.max(0, window.innerHeight - height - (viewport?.offsetTop || 0)) + 'px');
        }
        shell.dataset.shortHeight = String(height <= 540);
      }
      function setPanelSize(width, height) {
        shell.dataset.resized = 'true';
        shell.style.setProperty('--ins-custom-width', width + 'px');
        shell.style.setProperty('--ins-custom-height', height + 'px');
      }
      function resetPanelSize() {
        delete shell.dataset.resized;
        shell.style.removeProperty('--ins-custom-width');
        shell.style.removeProperty('--ins-custom-height');
      }
      function stopPanelDrag() {
        if (!panelDrag) return;
        const { id } = panelDrag;
        panelDrag = null;
        if (resizeHandle.hasPointerCapture(id)) resizeHandle.releasePointerCapture(id);
        if (shell.dataset.resized) setPanelSize(shell.offsetWidth, shell.offsetHeight);
      }
      function finishClose() {
        clearTimeout(closeTimer); closeTimer = null;
        if (opened) return;
        data = null; rowViews.clear(); content.replaceChildren();
        if (shell.open && shell.close) shell.close();
        backdrop.hidden = true;
        shell.removeAttribute('open'); shell.hidden = true; shell.dataset.state = 'closed';
        if (resizeHandle) resetPanelSize();
        for (const [node, wasInert] of inertNodes) node.inert = wasInert;
        inertNodes.clear();
        if (entry.isConnected && !context.stopped && !signal.aborted) {
          const returnTo = entry.getClientRects().length ? entry : menu.parentElement?.querySelector('.chat-more-entry');
          returnTo?.focus({ preventScroll: true });
        }
      }
      function close(fromHistory = false, immediate = false) {
        if (!opened) { if (immediate) finishClose(); return; }
        stopPanelDrag();
        opened = false; version++; verification = null; clearInterval(monitor);
        cancelScan();
        shell.dataset.state = 'closing'; backdrop.dataset.state = 'closing'; entry.setAttribute('aria-expanded', 'false');
        if (!context.desktop && !fromHistory && history.state?.instructions === historyToken) {
          closingHistory = true; history.back();
        }
        if (immediate || reduceMotion()) finishClose();
        else closeTimer = setTimeout(finishClose, 220);
      }
      function open() {
        if (context.stopped || context.frozen || opened || closingHistory) return;
        sessionId = info().sessionId || '';
        if (!sessionId) return;
        const resuming = !shell.hidden;
        clearTimeout(closeTimer); closeTimer = null;
        opened = true; data = null; stale = false; listingNotice = hostNotice = null;
        rowViews.clear(); content.replaceChildren(); shell.hidden = false; syncViewport();
        project.hidden = true;
        coverage.open = false;
        search.value = ''; source.value = ''; host.textContent = '正在确认执行主机…'; workspace.textContent = ''; workspace.title = ''; target.title = '';
        if (!resuming) shell.dataset.state = 'opening';
        if (shell.showModal) { if (!shell.open) shell.showModal(); }
        else {
          shell.classList.add('instructions-fallback'); backdrop.hidden = false; shell.setAttribute('open', '');
          for (let parent = shell.parentElement, child = shell; parent; child = parent, parent = parent.parentElement) {
            for (const sibling of parent.children) if (sibling !== child && sibling !== backdrop && !inertNodes.has(sibling)) { inertNodes.set(sibling, sibling.inert); sibling.inert = true; }
          }
        }
        shell.getBoundingClientRect(); shell.dataset.state = 'open'; backdrop.dataset.state = 'open';
        entry.setAttribute('aria-expanded', 'true');
        if (!context.desktop) {
          historyToken = uiId();
          history.pushState({ ...history.state, instructions: historyToken }, '', location.href);
        }
        title.focus(); select('skill'); load();
        monitor = setInterval(() => { if (info().sessionId !== sessionId || context.stopped || context.frozen) close(false, true); }, 500);
      }
      if (resizeHandle) {
        on(resizeHandle, 'pointerdown', event => {
          if (panelDrag || !event.isPrimary || event.button !== 0) return;
          panelDrag = { id: event.pointerId, x: event.clientX, y: event.clientY, width: shell.offsetWidth, height: shell.offsetHeight };
          resizeHandle.setPointerCapture(event.pointerId);
          event.preventDefault();
        });
        on(resizeHandle, 'pointermove', event => {
          if (panelDrag?.id !== event.pointerId) return;
          // A centered dialog grows in both directions, so its corner moves by half the size change.
          setPanelSize(panelDrag.width + 2 * (event.clientX - panelDrag.x), panelDrag.height + 2 * (event.clientY - panelDrag.y));
        });
        on(resizeHandle, 'lostpointercapture', event => {
          if (panelDrag?.id === event.pointerId) stopPanelDrag();
        });
        on(resizeHandle, 'keydown', event => {
          const step = 24;
          let width = shell.offsetWidth, height = shell.offsetHeight;
          switch (event.key) {
            case 'ArrowLeft': width -= step; break;
            case 'ArrowRight': width += step; break;
            case 'ArrowUp': height -= step; break;
            case 'ArrowDown': height += step; break;
            default: return;
          }
          event.preventDefault();
          setPanelSize(width, height);
        });
      }
      on(search, 'input', filter); on(source, 'change', filter);
      on(document, 'focusin', event => {
        if (!shell.hidden && !shell.showModal && !shell.contains(event.target)) title.focus();
      });
      on(shell, 'transitionend', event => { if (event.target === shell && event.propertyName === 'opacity' && !opened) finishClose(); });
      on(shell, 'cancel', event => { event.preventDefault(); close(); });
      on(backdrop, 'click', () => close());
      on(shell, 'click', event => { if (event.target === shell) close(); });
      on(shell, 'keydown', event => {
        if (event.key === 'Escape') { event.preventDefault(); event.stopPropagation(); close(); }
        if (event.key === 'Tab') {
          const nodes = [...shell.querySelectorAll('button,input,select,summary,a[href],[tabindex]')]
            .filter(node => !node.disabled && node.getAttribute('tabindex') !== '-1' && node.getClientRects().length);
          const first = nodes[0], last = nodes[nodes.length - 1];
          if (event.shiftKey && (document.activeElement === first || document.activeElement === title)) { event.preventDefault(); last?.focus(); }
          else if (!event.shiftKey && document.activeElement === last) { event.preventDefault(); first?.focus(); }
        }
      });
      on(window, 'popstate', () => {
        if (closingHistory) { closingHistory = false; return; }
        if (opened && history.state?.instructions !== historyToken) close(true);
      });
      on(window, 'resize', syncViewport);
      if (!context.desktop && window.visualViewport) {
        on(window.visualViewport, 'resize', syncViewport);
        on(window.visualViewport, 'scroll', syncViewport);
      }
      signal.addEventListener('abort', () => { close(false, true); shell.remove(); backdrop.remove(); entry.remove(); }, { once: true });
      shell.hidden = true;
      return { open, close };
    },
  };
})();
