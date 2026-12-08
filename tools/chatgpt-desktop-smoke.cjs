// Offline behavior checks for the actual helper embedded in the Rust transport.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const source = fs.readFileSync(path.join(__dirname, '../src-tauri/src/platforms/chatgpt_desktop_ui.js'), 'utf8');

function fixture(options = {}) {
  let dialogOpen = !!options.dialogOpen, accessClicks = 0, closeAt = 0;
  let selected = options.selected ?? 'old-thread';
  let clicks = 0, navigationClicks = 0, sends = 0, inputEvents = 0, ticks = 0, sentAt = 0;
  const sentTexts = [];
  let projectSelection = { type: 'local', projectId: 'hellome-id' }, pendingProject = null;
  const projectClicks = [], sentProjects = [];
  const covered = selector => options.dialogCoversPage && dialogOpen && selector.includes('aria-hidden') ? {} : null;
  const emptyShell = { getBoundingClientRect: () => ({ width: 2560, height: 1392 }),
    closest: covered, hasAttribute: () => false, querySelectorAll: () => [] };
  class Textarea {
    constructor() {
      this.tagName = options.contenteditable ? 'DIV' : 'TEXTAREA'; this.raw = options.text || ''; this.tracked = this.raw;
      this.isContentEditable = !!options.contenteditable;
      this.classList = { contains: name => options.contenteditable && name === 'ProseMirror' };
      this.disabled = false; this.readOnly = false;
      // Reproduce React's instance tracker: assigning .value directly makes the
      // following input event look unchanged to React.
      Object.defineProperty(this, 'value', {
        configurable: true,
        get: () => this.raw,
        set: value => { this.raw = value; this.tracked = value; },
      });
    }
    get value() { return this.raw; }
    set value(value) { this.raw = value; }
    closest(selector) {
      if (selector.startsWith('[inert]')) return options.inactiveComposer ? {} : covered(selector);
      if (selector.startsWith('[data-composer-placement=')) return options.homeComposer && clicks && (!sends || selected === 'old-thread') ? surface : null;
      if (selector === '[data-codex-composer-root]' && this.projectRoot) return this.projectRoot;
      return surface;
    }
    getBoundingClientRect() { return { width: clicks && ticks < (options.mountAfterTicks || 0) ? 0 : 100, height: 40 }; }
    getAttribute() { return ''; } // data-codex-composer="", no descriptive aria.
    querySelectorAll() { return []; }
    focus() {}
    dispatchEvent() {
      inputEvents++;
      if (this.tracked !== this.raw) {
        this.tracked = this.raw;
        pendingEnable = true;
      }
    }
    get childNodes() {
      return this.raw.split('\n').map(text => ({ tagName: 'P', childNodes: text
        ? [{ nodeType: 3, nodeValue: text }]
        : [{ tagName: 'BR', classList: { contains: name => name === 'ProseMirror-trailingBreak' &&
          (!options.delayedTrailingBreak || ticks > 1) } }] }));
    }
    get innerText() { return this.raw.split('\n').join('\n\n'); }
  }
  let pendingEnable = false;
  let box = new Textarea();
  if (options.contenteditable) Object.defineProperty(box, 'value', { get: () => undefined });
  const node = (label, click, attributes = {}) => ({
    disabled: false,
    innerText: label,
    closest: () => null,
    getBoundingClientRect: () => ({ width: 30, height: 30 }),
    getAttribute: name => name === 'aria-label' ? label : attributes[name] || '',
    click,
  });
  const send = node(options.sendLabel || 'Send', () => {
    sends++; sentAt = ticks;
    sentTexts.push(box.raw);
    sentProjects.push(projectSelection?.projectId);
    if (!options.delayedBinding && (!selected || (options.homeComposer && clicks))) selected = 'new-thread';
    if (!options.delayedClear) box.raw = '';
    if (options.onSend) options.onSend();
  });
  send.disabled = true;
  const create = node('新聊天', () => {
    clicks++;
    if (!options.staleNavigation) { selected = ''; box.raw = ''; }
  });
  create.disabled = !!options.disabledCreate;
  const hidden = node('新聊天', () => { throw Error('clicked hidden control'); });
  hidden.getBoundingClientRect = () => ({ width: 0, height: 0 });
  const row = (id = selected) => ({ ...node('Current', () => {
    navigationClicks++;
    if (!options.staleThreadNavigation) selected = id;
  }, { 'data-app-action-sidebar-thread-id': id }),
    closest: covered,
    __reactFiberTest: { memoizedProps: {
      ...(options.backendId ? { conversationId: options.backendId } : {}),
      ...(options.threadStates?.[id] ? { statusState: { type: options.threadStates[id] } } : {}),
    } },
    getAttribute: name => name === 'data-app-action-sidebar-thread-host-id'
      ? options.threadHosts?.[id] || 'local' : name === 'data-app-action-sidebar-thread-id' ? id : '',
  });
  const projectRows = (options.projects || []).map(project => {
    const button = node('在 ' + (project.label || 'linger') + ' 中开始新聊天', () => {
      projectClicks.push(project.id); create.click();
      if (!options.rejectProject) {
        if (options.delayedProject) pendingProject = project.id;
        else projectSelection = { type: 'local', projectId: project.id };
      }
    });
    return { ...node('', () => {}, {
      'data-app-action-sidebar-project-id': project.id,
      'data-app-action-sidebar-project-label': project.label || 'linger',
    }), querySelectorAll: () => options.noProjectButton ? [] : [button],
      __reactFiberTest: { memoizedProps: { project: { source: project.source || 'codex',
        group: { projectId: project.id, projectKind: 'local', path: project.path } } } },
    };
  });
  const busy = node(options.busyLabel || 'Stop', () => { throw Error('Must never click Stop or Queue to send'); });
  const surface = { querySelectorAll: () => options.busyComposer || options.busyAfterTicks && ticks >= options.busyAfterTicks ? [busy, send] : [send],
    querySelector: () => options.attachments ? { children: [{}] } : null,
    __reactFiberTest: { get memoizedProps() { return { selectedProject: projectSelection }; } } };
  const document = {
    createRange: () => ({ selectNodeContents() {} }),
    execCommand(command, _ui, text) {
      assert.ok(['insertText', 'insertHTML', 'delete'].includes(command));
      box.raw = command === 'delete' ? '' : options.truncateInput ? text.slice(0, -1) : text;
      return true;
    },
    querySelectorAll(selector) {
      if (selector === "[role='dialog'], [role='alertdialog']") return [
        ...(options.nonModalDialog ? [{
          ...node('你的 dot 的个人资料', () => { throw Error('Never click or dismiss the nonmodal profile'); }),
          getAttribute: name => name === 'aria-modal' ? 'false' : null,
        }] : []),
        ...(options.hintPopover ? [node('Conversation preview', () => { throw Error('Never click the preview'); },
          { role: 'dialog', popover: 'hint' })] : []),
        ...(options.coachmark ? [{
          ...node('试用注释模式', () => { throw Error('Never dismiss the coachmark while sending'); },
            { role: 'dialog', 'data-slot': 'popover-content' }),
          classList: { contains: name => name === 'bg-coachmark' },
        }] : []),
        ...(dialogOpen ? [{
          closest: () => null, getBoundingClientRect: () => ({ width: 400, height: 200 }),
          getAttribute: name => ({ role: options.dialogRole || 'dialog', 'aria-modal': options.dialogModal,
            popover: options.dialogPopover, 'data-slot': options.dialogSlot })[name] ?? null,
          classList: { contains: name => name === options.dialogClass },
          querySelector: () => ({ innerText: options.dialogTitle || (options.ultraDialog ? '是否启用 Ultra 搭配完整访问权限？' : 'Other confirmation') }),
          querySelectorAll: () => [node(options.accessLabel || '使用完整访问权限', () => {
            accessClicks++;
            if (options.stuckDialog) return;
            if (options.delayedDialogClose) closeAt = ticks + 3;
            else dialogOpen = false;
            options.onFullAccess?.();
          }), node('继续', () => { throw Error('Must select Full access, not restricted Ultra'); })],
          click: () => { throw Error('Never automatically approve or dismiss a native confirmation'); },
        }] : []),
      ];
      if (selector === '[data-app-action-sidebar-project-row]') return projectRows;
      if (selector === '[data-codex-history-swipe-page], main') return [emptyShell, ...(options.mains || [])];
      if (selector === "[data-codex-intelligence-trigger], [data-composer-navigation-target='reasoning']") return options.pickerTrigger && ticks >= (options.pickerAfterTicks || 0)
        ? [options.pickerTrigger] : [];
      if (selector === '[data-codex-composer]') return options.noComposer ? [] : options.nestedComposer
        ? [{ ...node('Editor root', () => {}), querySelectorAll: () => [box] }] : [box];
      if (selector.includes('selected=')) return selected ? [row()] : [];
      if (selector.includes('sidebar-thread-id')) return [
        ...(selected ? [row()] : []), ...(options.otherThreads || []).filter(id => id !== selected).map(id => row(id)),
      ];
      if (selector.startsWith('button')) return options.noButton ? [] : [hidden, create];
      if (selector.startsWith('textarea')) return [];
      throw Error('Unexpected selector ' + selector);
    },
  };
  const window = options.api ? { __lingerChatgpt: options.api } : {};
  window.getSelection = () => ({ removeAllRanges() {}, addRange() {} });
  const context = { window, globalThis: window, document, HTMLTextAreaElement: Textarea, HTMLInputElement: Textarea,
    Date: class extends Date { static now() { return ticks * 100; } },
    Event: class {}, InputEvent: class {}, setTimeout: callback => {
      if (options.clampTimers) throw Error('Background renderer timers are unavailable');
      tick();
      callback();
    },
  };
  const tick = () => {
      ticks++;
      if (closeAt && ticks >= closeAt) { dialogOpen = false; closeAt = 0; }
      if (options.delayedBinding && sends && ticks >= sentAt + 5) selected = 'new-thread';
      if (options.delayedClear && sends && ticks === sentAt + 3) box.raw = '';
      // Enable after React has committed, not synchronously in dispatchEvent.
      if (pendingEnable && !options.blockSend) send.disabled = false;
      if (pendingProject && ticks >= 3) {
        if (options.remountProject) {
          box.projectRoot = { __reactFiberTest: { memoizedProps: { selectedProject: projectSelection } } };
          box = new Textarea();
        }
        projectSelection = { type: 'local', projectId: pendingProject }; pendingProject = null;
      }
      options.onTick?.({ box, selectThread: id => { selected = id; }, ticks,
        selectProject: id => { projectSelection = { type: 'local', projectId: id }; } });
  };
  return { ui: vm.runInNewContext(source, context), get box() { return box; }, window, selectThread: id => { selected = id; },
    openDialog: () => { dialogOpen = true; },
    surface,
    tick,
    stats: () => ({ selected, clicks, navigationClicks, sends, inputEvents, ticks, sentTexts, projectClicks, sentProjects, accessClicks }) };
}

function pickerFixture({ rejectChange = false } = {}) {
  let opened = false, expanded = false, selected = 'Model A', changes = 0;
  const base = {
    closest: () => null,
    getBoundingClientRect: () => ({ width: 30, height: 30 }),
    hasAttribute: () => false,
  };
  const trigger = { ...base, id: 'picker', click: () => { opened = !opened; },
    getAttribute: () => '' };
  const toggle = { ...base, click: () => { expanded = true; }, getAttribute: () => '',
    getBoundingClientRect: () => ({ width: expanded ? 0 : 30, height: 30 }) };
  const rows = ['Model A', 'Model B'].map(name => ({ ...base, innerText: name,
    getBoundingClientRect: () => ({ width: expanded && opened ? 30 : 0, height: 30 }),
    getAttribute: key => key === 'aria-checked' ? String(selected === name) : '',
    click: () => { changes++; if (!rejectChange) selected = name; opened = false; expanded = false; },
  }));
  const menu = { ...base,
    getBoundingClientRect: () => ({ width: opened ? 100 : 0, height: 100 }),
    getAttribute: key => key === 'aria-labelledby' ? 'picker' : '',
    querySelector: () => toggle,
    querySelectorAll: () => rows,
    dispatchEvent: () => { opened = false; expanded = false; },
  };
  const document = { querySelectorAll: selector => {
    if (selector === "[role='dialog'], [role='alertdialog']") return [];
    if (selector === "[data-codex-intelligence-trigger], [data-composer-navigation-target='reasoning']") return [trigger];
    if (selector === "[role='menu']") return [menu];
    throw Error('Unexpected picker selector: ' + selector);
  } };
  const ui = vm.runInNewContext(source, { window: {}, document,
    KeyboardEvent: class {}, setTimeout: callback => callback() });
  return { ui, stats: () => ({ opened, selected, changes }) };
}

function parameterPicker(options = {}) {
  const { rejectEffort = false, rejectTier = false, coerceEffort = false } = options;
  let model = 'model-a', effort = 'high', tier = null, f, pendingEffort, fullAccessGranted = false;
  const setters = { model: 0, effort: 0, tier: 0 };
  const pendingSetters = [];
  const commit = (name, apply) => {
    if (options.delayedModelCommits) pendingSetters.push(apply);
    else apply();
    if (options.driftAfter === name) f.selectThread('unrelated-thread');
  };
  const modelOptions = ['model-a', 'model-b'].map(id => ({ model: { id, displayName: id,
    defaultServiceTier: null, defaultReasoningEffort: 'low', supportedReasoningEfforts: [{ reasoningEffort: 'low' }, { reasoningEffort: 'high' },
      { reasoningEffort: 'ultra', disabled: !options.ultraDialog }],
    serviceTiers: [{ id: 'priority', name: 'Fast', description: '2x speed, increased usage' }],
  } }));
  const catalogFiber = { get memoizedProps() { return { model, reasoningEffort: effort,
    models: modelOptions.map(option => option.model), modelOptions,
    onSelectModel: next => { setters.model++; commit('model', () => { model = next; effort = 'low'; tier = null; }); },
  }; } };
  const controlFiber = { return: catalogFiber, get memoizedProps() { return {
    powerSelections: ['low', 'high', ...(options.ultraDialog ? ['ultra'] : [])].map(reasoningEffort => ({ model, reasoningEffort })),
    onSelectPower: choice => { setters.effort++; if (options.confirmEffort || options.ultraDialog && !fullAccessGranted) {
      pendingEffort = choice.reasoningEffort; f.openDialog();
      if (options.driftAtDialog) f.selectThread('unrelated-thread');
    }
      else commit('effort', () => { if (!rejectEffort) effort = choice.reasoningEffort; }); },
    selectedServiceTier: tier, serviceTierOptions: [{ value: null, label: { defaultMessage: 'Standard' } }, {
      value: 'priority', label: { defaultMessage: 'Fast' },
      description: { defaultMessage: '1.5x speed, increased usage' }, speedMultiplier: 1.5,
      tier: { description: '2x speed, increased usage' }, disabled: !!options.disabledTier,
    }, { value: 'locked', label: 'Unavailable', isLocked: true }],
    serviceTierOptionsLoading: !!options.loadingTiers || !!options.tiersAfterTicks && f.stats().ticks < options.tiersAfterTicks,
    serviceTierSelectionDisabled: !!options.disabledTierSelection,
    powerSelectionDisabled: !!options.disabledEfforts,
    onSelectServiceTier: value => { setters.tier++; commit('tier', () => { if (!rejectTier) tier = value; if (coerceEffort) effort = 'low'; }); },
  }; } };
  if (options.localized) controlFiber.dependencies = {firstContext:{memoizedValue:{
    locale:'zh-CN',messages:{'serviceTier.fast.label':'快速'},
    formatMessage: value => ({Standard:'标准',Fast:'快速','1.5x speed, increased usage':'1.5 倍速，增加使用量'}[value.defaultMessage] || (value.id==='serviceTier.fast.label'?'快速':value.defaultMessage)),
  }}};
  let pickerFiber = controlFiber;
  for (let depth = 0; depth < (options.pickerWrapperDepth || 0); depth++) pickerFiber = { memoizedProps: {}, return: pickerFiber };
  const trigger = { get __reactFiberTest() { return f.stats().ticks >= (options.pickerPropsAfterTicks || 0) ? pickerFiber : null; },
    get disabled() { return f.stats().ticks < (options.pickerEnabledAfterTicks || 0); },
    closest: selector => selector === '[data-codex-composer-root]' ? f.surface : null,
    getBoundingClientRect: () => ({ width: 100, height: 30 }),
    querySelectorAll: () => ['low', 'high'].map(id => ({ getAttribute: () => id, textContent: options.localized ? ({low:'轻度',high:'高'}[id]) : id })),
  };
  f = fixture({ ...options, pickerTrigger: trigger, onFullAccess: () => {
    fullAccessGranted = true;
    if (!rejectEffort) effort = pendingEffort || 'ultra';
  }, onTick: info => {
    pendingSetters.splice(0).forEach(apply => apply());
    options.onTick?.(info);
  } });
  return { ...f, setters, selected: () => ({ model, effort, tier }) };
}

function conversation(prompt, replies, { hidden = false, stopped = false, stuckStop = false, statusLeaves = [], userId, legacyIds = false } = {}) {
  let user, stopClicks = 0, userVersion = 0;
  const messages = replies.map(reply => {
    const { text, phase, id, finalMarker = false } = typeof reply === 'string'
      ? { text: reply, phase: 'final_answer' } : reply;
    return { innerText: text, textContent: text,
      closest: () => finalMarker ? {} : null,
      __reactFiberTest: { memoizedProps: {}, return: { memoizedProps: {
        item: { type: 'assistant-message', phase, [legacyIds ? 'id' : 'searchItemId']: id },
      } } },
    };
  });
  const turn = { querySelectorAll: () => messages };
  const timeline = { querySelectorAll: () => statusLeaves.map(leaf => {
    const { text, quoted = false, beforeUser = false } = typeof leaf === 'string' ? { text: leaf } : leaf;
    return { textContent: text, childElementCount: 0, beforeUser, closest: () => quoted ? {} : null };
  }) };
  const main = {
    isConnected: true,
    hasAttribute: key => key === 'data-codex-history-swipe-page',
    closest: selector => selector.includes('active-page') && hidden ? {} : null,
    getBoundingClientRect: () => ({ width: hidden ? 0 : 100, height: hidden ? 0 : 100 }),
    querySelectorAll(selector) {
      if (selector.includes('user-message')) return [user];
      if (selector === 'button') return stopped ? [{ disabled: false, closest: () => null,
        getBoundingClientRect: () => ({ width: 30, height: 30 }),
        getAttribute: () => '停止', click: () => { stopClicks++; if (!stuckStop) stopped = false; } }] : [];
      throw Error('Unexpected main selector ' + selector);
    },
    querySelector: () => timeline,
  };
  const newUser = (text, id = 'user-' + ++userVersion) => ({ textContent: text, closest: () => turn,
    __reactFiberTest: { memoizedProps: { item: { type: 'user-message', [legacyIds ? 'id' : 'searchItemId']: id } } },
    compareDocumentPosition: node => node.beforeUser ? 2 : 4 });
  user = newUser(prompt, userId);
  return { main, messages, replaceUser: (text, id) => { user = newUser(text, id); }, user: () => user, stops: () => stopClicks };
}

(async () => {
  let picker = pickerFixture();
  let catalog = await picker.ui.models();
  assert.equal(catalog.model, 'Model A');
  assert.deepEqual(Array.from(catalog.models, row => row.id), ['Model A', 'Model B']);
  assert.equal(picker.stats().changes, 0);
  assert.equal(picker.stats().opened, false);
  assert.equal((await picker.ui.models({ readOnly: true })).reason, 'model-controls-unavailable');
  assert.equal(picker.stats().opened, false);
  assert.equal((await picker.ui.models({ model: 'Model B' })).model, 'Model B');
  assert.equal(picker.stats().selected, 'Model B');
  assert.equal((await picker.ui.models({ model: 'missing' })).reason, 'unknown-model');
  assert.equal(picker.stats().changes, 1);
  assert.equal(picker.stats().opened, false);
  picker = pickerFixture({ rejectChange: true });
  assert.equal((await picker.ui.models({ model: 'Model B' })).reason, 'model-not-applied');
  assert.equal(picker.stats().opened, false);
  let params = parameterPicker();
  assert.equal((await params.ui.models({ readOnly: true })).ok, true);
  assert.equal((await params.ui.models({ readOnly: true, model: 'model-b' })).reason, 'read-only-picker');
  const actualCatalog = await params.ui.models();
  assert.equal(actualCatalog.models[0].params[0].values[1].label, 'Fast',
    'The selected desktop picker overrides stale 2x catalog and nested tier descriptions');
  assert.equal(actualCatalog.models[0].params[0].values[1].speedMultiplier, 1.5);
  assert.equal(actualCatalog.models[0].params[0].values[1].description, '1.5x speed, increased usage');
  assert.equal(actualCatalog.models[1].params[0].values[1].label, 'Fast',
    'An inactive model cannot borrow another model\'s speed or advertise a stale multiplier');
  assert.equal(actualCatalog.source, 'desktop');
  assert.equal(actualCatalog.sourceRevision, 2);
  assert.equal(actualCatalog.threadId, 'old-thread');
  assert.equal(actualCatalog.localThreadId, 'old-thread');
  assert.deepEqual(params.setters, { model: 0, effort: 0, tier: 0 });
  const localized = await parameterPicker({localized:true}).ui.models({readOnly:true});
  assert.deepEqual(localized.models[0].efforts.map(row=>row.label),['轻度','高']);
  assert.deepEqual(localized.models[0].params[0].values.map(row=>row.label),['标准','快速']);
  assert.equal(localized.models[0].params[0].values[1].description,'1.5 倍速，增加使用量');
  assert.equal(localized.models[1].params[0].values[1].label,'快速');
  assert.equal(params.stats().navigationClicks, 0, 'Read-only catalog does not navigate or select controls');
  assert.equal(params.stats().inputEvents, 0);
  params = parameterPicker({ clampTimers: true, delayedModelCommits: true });
  params.ui.setScheduler({ pause: async () => params.tick() });
  const backgroundApplied = await params.ui.applyModelOptions({ threadId: 'old-thread', model: 'model-b', effort: 'high', serviceTier: 'priority' });
  assert.equal(backgroundApplied.ok, true, 'Background model changes work without renderer timers');
  assert.deepEqual(params.selected(), { model: 'model-b', effort: 'high', tier: 'priority' });
  assert.equal(params.stats().sends, 0);
  params = parameterPicker();
  params.ui.setScheduler({ canSubmit: () => false });
  assert.equal((await params.ui.applyModelOptions({ threadId: 'old-thread', model: 'model-b' })).reason, 'model-change-expired');
  assert.deepEqual(params.setters, { model: 0, effort: 0, tier: 0 }, 'Expired operations cannot apply settings later');
  assert.equal(params.stats().sends, 0);
  assert.ok(!actualCatalog.models[0].efforts.some(row => row.id === 'ultra'));
  assert.ok(!actualCatalog.models[0].params[0].values.some(row => row.value === 'locked'));
  assert.equal((await params.ui.models({ model: 'model-b', effort: 'high', serviceTier: 'priority' })).ok, true);
  assert.deepEqual(params.selected(), { model: 'model-b', effort: 'high', tier: 'priority' });
  assert.equal((await params.ui.models({ serviceTier: 'standard' })).ok, true);
  assert.equal(params.selected().tier, null);
  assert.equal((await params.ui.models({ effort: 'ultra' })).reason, 'unknown-effort');
  assert.equal((await params.ui.models({ serviceTier: 'unknown' })).reason, 'unknown-service-tier');
  for (const options of [{ disabledTier: true }, { loadingTiers: true }, { disabledTierSelection: true }]) {
    const unavailable = parameterPicker(options);
    const catalog = await unavailable.ui.models({ readOnly: true });
    assert.ok(!catalog.models[0].params.some(def => def.values.some(row => row.value === 'priority')));
    assert.equal((await unavailable.ui.models({ serviceTier: 'priority' })).reason, 'unknown-service-tier');
    assert.equal(unavailable.setters.tier, 0);
  }
  const noEfforts = parameterPicker({ disabledEfforts: true });
  assert.equal((await noEfforts.ui.models({ readOnly: true })).models[0].efforts.length, 0);
  assert.equal((await noEfforts.ui.models({ effort: 'low' })).reason, 'unknown-effort');
  assert.equal(noEfforts.setters.effort, 0);

  // Setting an idle, exact target applies and verifies immediately without
  // submitting a prompt or stopping another response.
  params = parameterPicker();
  let applied = await params.ui.applyModelOptions({ threadId: 'old-thread',
    model: 'model-b', effort: 'high', serviceTier: 'priority' });
  assert.equal(applied.ok, true);
  assert.equal(applied.threadId, 'old-thread');
  assert.equal(applied.model, 'model-b');
  assert.equal(applied.effort, 'high');
  assert.equal(applied.serviceTier, 'priority');
  assert.deepEqual(params.selected(), { model: 'model-b', effort: 'high', tier: 'priority' });
  assert.equal(params.stats().sends, 0);
  assert.equal(params.stats().inputEvents, 0);
  params = parameterPicker({ homeComposer: true, staleNavigation: true });
  assert.equal((await params.ui.create()).draft, true);
  const staleHome = await params.ui.applyModelOptions({ threadId: 'old-thread',
    model: 'model-b', effort: 'high', serviceTier: 'priority' });
  assert.equal(staleHome.reason, 'thread-not-active', 'A stale sidebar selection does not identify the home composer');
  assert.deepEqual(params.setters, { model: 0, effort: 0, tier: 0 });
  assert.equal(params.stats().sends, 0);
  params = parameterPicker({ otherThreads: ['target-thread'] });
  assert.equal((await params.ui.applyModelOptions({ threadId: 'target-thread', model: 'model-b' })).ok, true);
  assert.equal(params.stats().selected, 'target-thread');
  assert.equal(params.stats().navigationClicks, 1);
  for (const [options, request, reason] of [
    [{ text: 'unsent draft' }, 'old-thread', 'composer-not-empty'],
    [{}, '', 'no-thread'], [{}, 'missing', 'no-thread'],
    [{ noComposer: true }, 'old-thread', 'no-control'],
  ]) {
    const blocked = parameterPicker(options);
    assert.equal((await blocked.ui.applyModelOptions({ threadId: request, model: 'model-b' })).reason, reason);
    assert.deepEqual(blocked.setters, { model: 0, effort: 0, tier: 0 });
    assert.equal(blocked.stats().navigationClicks, 0);
    assert.equal(blocked.stats().sends, 0);
  }
  const busyTurn = conversation('existing reply', [], { stopped: true });
  params = parameterPicker({ mains: [busyTurn.main], otherThreads: ['target-thread'] });
  assert.equal((await params.ui.applyModelOptions({ threadId: 'target-thread', model: 'model-b' })).reason, 'thread-busy');
  assert.equal(busyTurn.stops(), 0, 'Applying settings never stops the current response');
  assert.equal(params.stats().navigationClicks, 0);
  assert.equal(params.stats().sends, 0);
  for (const driftAfter of ['model', 'effort', 'tier']) {
    params = parameterPicker({ driftAfter });
    const drifted = await params.ui.applyModelOptions({ threadId: 'old-thread',
      model: 'model-b', effort: 'high', serviceTier: 'priority' });
    assert.equal(drifted.reason, 'thread-not-active', 'Recheck exact thread after every desktop setting commit');
    if (driftAfter === 'model') assert.equal(params.setters.effort, 0);
    if (driftAfter !== 'tier') assert.equal(params.setters.tier, 0);
    assert.equal(params.stats().sends, 0);
    assert.equal(params.stats().inputEvents, 0);
  }
  for (const [options, reason] of [[{ rejectEffort: true }, 'effort-not-applied'],
    [{ rejectTier: true }, 'service-tier-not-applied'], [{ coerceEffort: true }, 'model-options-not-applied']]) {
    params = parameterPicker(options);
    const rejected = await params.ui.send({ threadId: 'old-thread', phone: true, focus: 'thread', text: 'do not send',
      model: 'model-b', effort: 'high', serviceTier: 'priority' });
    assert.equal(rejected.reason, reason);
    assert.equal(params.stats().sends, 0);
    assert.equal(params.stats().inputEvents, 0);
  }
  // Desktop changes remain authoritative for an ordinary continuation. Only an
  // explicit pending selection or new-draft selection may change it on send.
  let sentOptions;
  params = parameterPicker({ onSend: () => { sentOptions = params.selected(); } });
  assert.equal((await params.ui.models({ model: 'model-b', effort: 'high', serviceTier: 'priority' })).ok, true);
  const settersBeforeContinuation = { ...params.setters };
  assert.equal((await params.ui.send({ threadId: 'old-thread', phone: true, focus: 'thread',
    text: 'continue using current desktop settings' })).ok, true);
  assert.deepEqual(sentOptions, { model: 'model-b', effort: 'high', tier: 'priority' });
  assert.deepEqual(params.setters, settersBeforeContinuation,
    'An ordinary continuation does not reapply stale saved model options');
  for (const focus of ['thread', 'new']) {
    params = parameterPicker({ onSend: () => { sentOptions = params.selected(); } });
    assert.equal((await params.ui.models({ model: 'model-b' })).ok, true);
    assert.equal((await params.ui.send({ threadId: focus === 'new' ? 'pending-draft' : 'old-thread',
      phone: true, focus, text: 'apply explicitly requested settings before send',
      model: 'model-a', effort: 'high', serviceTier: 'priority' })).ok, true);
    assert.deepEqual(sentOptions, { model: 'model-a', effort: 'high', tier: 'priority' },
      'The exact requested model, effort and speed are verified before submission');
  }
  // Project editors can become usable before the picker mounts or hydrates.
  for (const phone of [false, true]) {
    for (const delay of [{ pickerAfterTicks: 8 }, { pickerEnabledAfterTicks: 8 }, { pickerPropsAfterTicks: 8 }, { pickerWrapperDepth: 41 }, { tiersAfterTicks: 12 }]) {
      params = parameterPicker({ ...delay, clampTimers: true, homeComposer: true,
        projects: [{ id: 'linger-id', path: 'C:/lcc/workspace/empty/linger' }] });
      params.ui.setScheduler({ pause: async () => params.tick() });
      const sent = await params.ui.send({ threadId: 'project-draft', focus: 'new', phone,
        cwd: 'C:/lcc/workspace/empty/linger', text: 'first project prompt',
        model: 'model-b', effort: 'high', serviceTier: 'priority' });
      assert.equal(sent.ok, true, JSON.stringify({ delay, sent }));
      assert.equal(params.stats().sends, 1);
      assert.deepEqual(params.stats().sentProjects, ['linger-id']);
      assert.deepEqual(params.selected(), { model: 'model-b', effort: 'high', tier: 'priority' });
    }
  }
  params = parameterPicker({ pickerAfterTicks: 200 });
  assert.equal((await params.ui.send({ threadId: 'old-thread', focus: 'thread', text: 'keep this prompt', model: 'model-b' })).reason,
    'no-model-picker');
  assert.equal(params.stats().sends, 0);
  assert.equal(params.stats().inputEvents, 0);
  for (const cancel of [false, true]) {
    params = parameterPicker({ pickerAfterTicks: 8,
      onTick: ({ ticks, selectThread }) => { if (!cancel && ticks === 4) selectThread('other-thread'); } });
    const blocked = await params.ui.send({ threadId: 'old-thread', focus: 'thread', text: 'do not send',
      model: 'model-b', canSubmit: () => !cancel || params.stats().ticks < 4 });
    assert.equal(blocked.reason, cancel ? 'send-expired' : 'thread-not-active');
    assert.deepEqual(params.setters, { model: 0, effort: 0, tier: 0 });
    assert.equal(params.stats().sends, 0);
  }
  let f = fixture({ noButton: true });
  const oldTurn = conversation('previous prompt', [], { stopped: true });
  const change = fixture({ mains: [oldTurn.main] });
  assert.equal((await change.ui.prepareModelChange({ threadId: 'missing' })).reason, 'no-thread');
  assert.equal(oldTurn.stops(), 0, 'Changing models must not stop an unrelated thread');
  assert.equal((await change.ui.prepareModelChange({ threadId: 'old-thread' })).ok, true);
  assert.equal(oldTurn.stops(), 1, 'A changed model starts a new turn after stopping the old wait');
  assert.equal(change.stats().sends, 0, 'Preparation never submits or duplicates user text');
  const stuck = fixture({ mains: [conversation('previous', [], { stopped: true, stuckStop: true }).main] });
  assert.equal((await stuck.ui.prepareModelChange({ threadId: 'old-thread' })).reason, 'model-change-not-stopped');
  assert.equal(stuck.stats().sends, 0, 'A failed stop never sends a new message under the old model');
  const draftChange = fixture({ text: 'my draft', mains: [oldTurn.main] });
  assert.equal((await draftChange.ui.prepareModelChange({ threadId: 'old-thread' })).ok, true);
  assert.equal(draftChange.box.value, 'my draft', 'Stopping the old turn preserves its composer draft');
  assert.equal((await f.ui.create()).reason, 'no-new-chat');
  assert.equal(f.stats().clicks, 0);

  f = fixture({ disabledCreate: true });
  assert.equal((await f.ui.create()).reason, 'no-new-chat');
  assert.equal(f.stats().clicks, 0);

  f = fixture({ noComposer: true });
  assert.equal((await f.ui.create()).ok, false);

  f = fixture({ staleNavigation: true });
  assert.equal((await f.ui.create()).reason, 'new-chat-not-ready');
  assert.equal(f.stats().inputEvents, 0);

  f = fixture({ inactiveComposer: true });
  assert.equal((await f.ui.send({ text: 'must not touch cached editor', focus: 'new' })).reason, 'new-chat-not-ready');
  assert.equal(f.stats().inputEvents, 0);
  assert.equal(f.stats().sends, 0);

  f = fixture({ mountAfterTicks: 45 });
  assert.equal((await f.ui.send({ text: 'slow new chat with image path\n[Image #1: C:/test/image.png]', focus: 'new' })).ok, true);
  assert.ok(f.stats().ticks >= 45, 'Wait beyond the former three-second navigation limit');
  assert.equal(f.stats().clicks, 1, 'Slow mounting never clicks new chat twice');
  assert.equal(f.stats().sends, 1);

  f = fixture({ mountAfterTicks: 95 });
  assert.equal((await f.ui.send({ text: 'late new chat mount', focus: 'new' })).ok, true);
  assert.equal(f.stats().clicks, 1, 'A late mount must not create another conversation');
  assert.equal(f.stats().sends, 1);

  f = fixture({ staleNavigation: true, homeComposer: true });
  const home = await f.ui.create();
  assert.equal(home.ok, true, 'Explicit home surface proves draft readiness despite stale sidebar selection');
  assert.equal(home.threadId, '', 'Never bind a draft to the stale selected thread');
  assert.equal(home.draft, true);
  assert.equal((await f.ui.send({ text: 'image and text\n[Image #1: C:/test/image.png]', focus: 'new' })).threadId, 'new-thread');
  assert.equal(f.stats().sends, 1);

  f = fixture({ staleNavigation: true, homeComposer: true, delayedBinding: true });
  assert.equal((await f.ui.send({ text: 'wait for real new thread binding', focus: 'new' })).threadId, 'new-thread');
  assert.ok(f.stats().ticks >= 5, 'Binding waits for the old sidebar selection to commit');
  assert.equal(f.stats().sends, 1);

  f = fixture({ staleNavigation: true, homeComposer: true, text: 'unsent user draft' });
  assert.equal((await f.ui.send({ text: 'new prompt', focus: 'new' })).ok, true);
  assert.equal(f.box.value, 'unsent user draft');
  assert.deepEqual(f.stats().sentTexts, ['new prompt']);

  f = fixture();
  let result = await f.ui.create();
  assert.equal(result.ok, true);
  assert.equal(result.draft, true);
  assert.equal(result.threadId, ''); // never bind the previously selected thread
  assert.equal(f.stats().clicks, 1);

  for (const result of [null, {}, { ok: false, threadId: 'old' }]) {
    f = fixture({ api: { create: async () => result } });
    assert.notEqual((await f.ui.create()).ok, true);
  }
  f = fixture({ api: { create: async () => ({ threadId: 'api-created' }) } });
  assert.equal((await f.ui.create()).threadId, 'api-created');

  f = fixture();
  result = await f.ui.send({ threadId: 'draft-1', text: 'test prompt', focus: 'new', phone: false });
  assert.equal(result.ok, true);
  assert.equal(result.threadId, 'new-thread');
  assert.equal(f.stats().inputEvents, 1);
  assert.equal(f.stats().sends, 1);
  assert.ok(f.stats().ticks >= 2); // navigation and asynchronous send enablement

  for (const phone of [false, true]) {
    for (const text of ['first\nsecond', 'first\n\nsecond', '首句\r\n路径 C:/test/image.png', '  spacing\n\n\nlast  ']) {
      f = fixture({ contenteditable: true });
      result = await f.ui.send({ threadId: 'draft-multiline', text, focus: 'new', phone });
      assert.equal(result.ok, true, 'ProseMirror paragraphs preserve multiline input for PC and phone');
      assert.equal(f.stats().sends, 1);
    }
  }
  f = fixture({ contenteditable: true, truncateInput: true });
  assert.equal((await f.ui.send({ text: 'first\nsecond', focus: 'new' })).reason, 'input-not-accepted');
  assert.equal(f.stats().sends, 0, 'A truncated editor value must still be rejected');
  f = fixture({ contenteditable: true, delayedTrailingBreak: true });
  assert.equal((await f.ui.send({ text: 'first\n\nsecond', focus: 'new' })).ok, true,
    'Wait for ProseMirror to normalize empty paragraphs before validating');

  f = fixture({ nestedComposer: true });
  assert.equal((await f.ui.send({ text: 'nested editor', focus: 'new' })).ok, true);
  assert.equal(f.stats().sends, 1);

  for (const phone of [false, true]) {
    for (const busyLabel of ['Stop', '停止', 'Queue', '排队', '排队发送', 'Send to queue']) {
      f = fixture({ text: 'keep desktop draft', busyComposer: true, busyLabel });
      assert.equal((await f.ui.send({ threadId: 'old-thread', text: 'pending prompt', phone, focus: 'thread' })).reason, 'thread-busy');
      assert.equal(f.stats().sends, 0); assert.equal(f.stats().inputEvents, 0);
      assert.equal(f.box.raw, 'keep desktop draft');
    }
    f = fixture({ text: 'preserve prior draft', blockSend: true, busyAfterTicks: 2 });
    assert.equal((await f.ui.send({ threadId: 'old-thread', text: 'pending prompt', phone, focus: 'thread' })).reason, 'thread-busy');
    assert.equal(f.stats().sends, 0); assert.equal(f.box.raw, 'preserve prior draft');
  }
  f = fixture({ sendLabel: 'Queue', text: 'original' });
  assert.equal((await f.ui.send({ threadId: 'old-thread', text: 'pending', focus: 'thread' })).reason, 'thread-busy');
  assert.equal(f.stats().sends, 0); assert.equal(f.box.raw, 'original');

  f = fixture({ blockSend: true });
  assert.equal((await f.ui.send({ text: 'blocked', focus: 'new' })).reason, 'send-not-ready');
  assert.equal(f.stats().sends, 0);
  assert.equal(f.box.value, '', 'A failed injection is rolled back instead of becoming a blocking draft');


  f = fixture();
  assert.equal((await f.ui.send({ threadId: 'missing', text: 'test', focus: 'thread' })).reason, 'no-thread');
  assert.equal(f.stats().inputEvents, 0);

  f = fixture({ noButton: true });
  assert.equal((await f.ui.send({ text: 'test', focus: 'new' })).ok, false);
  assert.equal(f.stats().sends, 0);
  assert.equal(f.stats().inputEvents, 0);

  f = fixture({ text: 'unsent user draft' });
  assert.equal((await f.ui.send({ text: 'test', focus: '' })).ok, true);
  assert.equal(f.box.value, 'unsent user draft');
  assert.deepEqual(f.stats().sentTexts, ['test']);

  for (const phone of [false, true]) {
    for (const contenteditable of [false, true]) {
      f = fixture({ text: '电脑草稿\n\n保留空行和空格  ', contenteditable });
      result = await f.ui.send({ threadId: 'old-thread', text: '手机端如何使用', phone, focus: 'thread' });
      assert.equal(result.ok, true);
      assert.deepEqual(f.stats().sentTexts, ['手机端如何使用']);
      assert.equal(f.box.raw, '电脑草稿\n\n保留空行和空格  ');
      assert.equal(f.window.__lingerChatgptDraftBackups.size, 0);
      f = fixture({ text: 'preserve my draft', contenteditable, blockSend: true });
      assert.equal((await f.ui.send({ threadId: 'old-thread', text: 'blocked', phone, focus: 'thread' })).reason, 'send-not-ready');
      assert.equal(f.box.raw, 'preserve my draft');
      assert.equal(f.stats().sends, 0);
    }
  }
  f = parameterPicker({ text: 'desktop draft', rejectEffort: true });
  assert.equal((await f.ui.send({ threadId: 'old-thread', text: 'phone prompt', phone: true, focus: 'thread', effort: 'low' })).reason,
    'effort-not-applied');
  assert.equal(f.box.raw, 'desktop draft', 'A model-setting failure restores the original draft');
  assert.equal(f.stats().sends, 0);
  f = fixture({ text: 'draft before delayed native commit', delayedClear: true });
  assert.equal((await f.ui.send({ threadId: 'old-thread', text: 'send only this', phone: true, focus: 'thread' })).ok, true);
  assert.equal(f.box.raw, 'draft before delayed native commit');
  assert.deepEqual(f.stats().sentTexts, ['send only this']);
  f = fixture({ attachments: true, text: 'attachment caption' });
  assert.equal((await f.ui.send({ threadId: 'old-thread', text: 'remote question', phone: true, focus: 'thread' })).reason,
    'composer-has-attachments');
  assert.equal(f.box.raw, 'attachment caption');
  assert.equal(f.stats().inputEvents, 0);
  assert.equal(f.stats().sends, 0);
  const attachmentTurn = conversation('existing turn', [], { stopped: true });
  f = fixture({ attachments: true, mains: [attachmentTurn.main] });
  assert.equal((await f.ui.prepareModelChange({ threadId: 'old-thread' })).reason, 'composer-has-attachments');
  assert.equal(attachmentTurn.stops(), 0, 'An attachment conflict must be detected before stopping the old turn');
  f = fixture({ blockSend: true, onTick: ({ box, ticks }) => { if (ticks === 2) box.raw = 'new user edit'; } });
  assert.equal((await f.ui.send({ threadId: 'old-thread', text: 'blocked', phone: true, focus: 'thread' })).reason, 'send-not-ready');
  assert.equal(f.box.raw, 'new user edit', 'Cleanup never clears a newer user edit');
  f = fixture({ onTick: ({ box, selectThread }) => { if (box.raw === 'stay on target') selectThread('another-thread'); } });
  assert.equal((await f.ui.send({ threadId: 'old-thread', text: 'stay on target', phone: true, focus: 'thread' })).reason,
    'thread-not-active');
  assert.equal(f.stats().sends, 0);

  f = fixture();
  assert.equal((await f.ui.send({ text: 'test', phone: true })).reason, 'no-by-id');
  assert.equal(f.stats().clicks, 0);

  f = fixture();
  assert.equal((await f.ui.send({ threadId: 'draft-phone', text: 'phone first message', phone: true, focus: 'new' })).ok, true);
  assert.equal(f.stats().sends, 1);
  f = fixture({ selected: 'new-thread' });
  assert.equal((await f.ui.send({ threadId: 'new-thread', text: 'phone followup', phone: true, focus: 'thread' })).ok, true);
  assert.equal(f.stats().sends, 1);
  assert.equal(f.stats().navigationClicks, 0, 'An already active exact thread does not navigate again');
  f = fixture({ selected: 'local:client-new-thread:local-key', backendId: 'backend-thread' });
  assert.equal(f.ui.resolveThread({ threadId: 'local:client-new-thread:local-key' }).threadId, 'backend-thread');
  assert.equal(f.ui.resolveThread({ threadId: 'wrong-thread' }).ok, false);
  assert.equal((await f.ui.send({ threadId: 'backend-thread', text: 'phone resumed conversation', phone: true, focus: 'thread' })).ok, true);
  assert.equal(f.stats().sends, 1);
  f = fixture();
  assert.equal((await f.ui.send({ threadId: 'missing', text: 'phone followup', phone: true, focus: 'thread' })).reason, 'no-thread');
  assert.equal(f.stats().inputEvents, 0);
  f = fixture({ noButton: true });
  assert.equal((await f.ui.send({ threadId: 'draft-phone', text: 'phone first message', phone: true, focus: 'new' })).ok, false);
  assert.equal(f.stats().inputEvents, 0);

  f = fixture({ api: { send: async () => ({ ok: true, threadId: 'api-bound' }) } });
  assert.equal((await f.ui.send({ threadId: 'draft-1', text: 'test', phone: true })).threadId, 'api-bound');
  for (const response of [null, undefined, false, {}, {threadId:'unconfirmed'}]) {
    f = fixture({api:{send:async () => response}});
    let started = 0;
    assert.equal((await f.ui.send({threadId:'old-thread',text:'test',phone:true,onSubmissionStarted:()=>started++})).reason,'delivery-unknown',
      'Missing API acceptance must not be reported as a successful delivery');
    assert.equal(started,1,'Mark the API dispatch before awaiting its receipt');
    assert.equal(f.stats().sends,0,'An ambiguous API response must not fall through to the native Send button');
  }
  f = fixture({api:{send:async () => { throw Error('API response lost after submission'); }}});
  assert.equal((await f.ui.send({threadId:'old-thread',text:'test',phone:true})).reason,'delivery-unknown');
  f = fixture({api:{send:async () => ({ok:false,reason:'native-dialog-open'})}});
  assert.equal((await f.ui.send({threadId:'old-thread',text:'test',phone:true})).reason,'native-dialog-open',
    'An explicit API rejection remains a definite rejection');
  let apiAllowed = true, apiDispatches = 0;
  f = fixture({api:{send:async () => {apiDispatches++;return {ok:true,threadId:'old-thread'};}}});
  const cancelledApi = f.ui.send({threadId:'old-thread',text:'cancel before dispatch',phone:true,canSubmit:()=>apiAllowed});
  apiAllowed = false;
  assert.equal((await cancelledApi).reason,'send-expired');
  assert.equal(apiDispatches,0,'Cancellation during permission preparation must prevent a late API call');

  let allowed = true, receipt;
  f = fixture({ contenteditable: true });
  const decorated = f;
  f.box.pmViewDesc = { node: { content: { size: 0 }, textBetween: () => decorated.box.raw } };
  Object.defineProperty(f.box, 'childNodes', { get: () => [{ tagName: 'P', childNodes: [{ nodeType: 3, nodeValue: 'placeholder decoration' }] }] });
  assert.equal((await f.ui.send({ threadId: 'old-thread', text: 'native document prompt', phone: true, focus: 'thread' })).ok, true);
  assert.deepEqual(f.stats().sentTexts, ['native document prompt'], 'DOM placeholders are not treated as native draft text');
  assert.equal(f.box.raw, '', 'An empty document must not restore decorative placeholder text as a draft');
  f = fixture({ clampTimers: true });
  f.ui.setScheduler({ pause: async () => f.tick() });
  assert.equal((await f.ui.send({ threadId: 'old-thread', text: 'background send', phone: true, focus: 'thread' })).ok, true);
  assert.equal(f.stats().sends, 1, 'Background sends must not depend on throttled renderer timers');
  f = fixture({ text: 'native draft', onTick: () => { allowed = false; } });
  result = await f.ui.send({ threadId: 'old-thread', text: 'expired phone send', phone: true,
    focus: 'thread', canSubmit: () => allowed });
  assert.equal(result.reason, 'send-expired');
  assert.equal(f.stats().sends, 0, 'A delayed task cannot submit after cancellation');
  assert.equal(f.box.value, 'native draft', 'Cancellation restores the native draft');
  f = fixture();
  result = await f.ui.send({ threadId: 'old-thread', text: 'receipt probe', phone: true,
    focus: 'thread', onSubmitted: value => { receipt = value; } });
  assert.equal(receipt.ok, true);
  assert.equal(receipt.threadId, result.threadId);
  assert.equal(f.stats().sends, 1);

  const stale = conversation('unrelated question', ['wrong answer'], { hidden: true });
  const current = conversation('same question', ['first paragraph', '完全访问 is valid reply content']);
  f = fixture({ selected: 'new-thread', mains: [stale.main, current.main] });
  result = await f.ui.read({ threadId: 'new-thread', text: 'same question' });
  assert.equal(result.matched, true);
  assert.equal(result.assistantText, 'first paragraph\n\n完全访问 is valid reply content');
  assert.equal(result.stop, false);
  assert.equal((await f.ui.read({ threadId: 'other-thread', text: 'same question' })).matched, false);
  assert.equal((await f.ui.read({ threadId: 'new-thread', text: 'different question' })).matched, false);

  // Repair may recreate the renderer without the watched background page.
  // Its exact sidebar status remains readable; another thread cannot end it.
  f = fixture({ selected: 'other-thread', otherThreads: ['repaired-thread'],
    threadStates: { 'other-thread': 'loading', 'repaired-thread': 'idle' } });
  result = await f.ui.read({ threadId: 'repaired-thread', text: 'submitted before repair' });
  assert.equal(result.matched, false);
  assert.equal(result.threadState, 'idle');
  assert.equal((await f.ui.read({ threadId: 'missing-thread', text: 'missing' })).threadState, '');
  f = fixture({ selected: 'other-thread', otherThreads: ['repaired-thread'],
    threadStates: { 'repaired-thread': 'paused' }, threadHosts: { 'repaired-thread': 'remote' } });
  assert.equal((await f.ui.read({ threadId: 'repaired-thread', text: 'remote' })).threadState, '',
    'Remote owner status cannot settle a local watcher');
  f = fixture({ selected: 'local-key', backendId: 'exact-backend', threadStates: { 'local-key': 'interrupted' } });
  assert.equal((await f.ui.read({ threadId: 'exact-backend', text: 'same turn' })).threadState, 'interrupted');

  for (const marker of ['工作 15 秒后暂停了', '执行 15 秒后停止了', 'Paused after 15s', 'Stopped after 15s', 'Interrupted']) {
    const paused = conversation('unfinished work', [], { statusLeaves: [marker] });
    f = fixture({ mains: [paused.main] });
    result = await f.ui.read({ threadId: 'old-thread', text: 'unfinished work' });
    assert.equal(result.stopped, true, 'Native pause marker: ' + marker);
    assert.equal(result.stop, false, 'Repair has already removed the old Stop control');
  }
  const quotedPause = conversation('说明工作后暂停了以及 Reconnecting', ['Paused after 15s'], {
    statusLeaves: [{text:'工作 15 秒后停止了',beforeUser:true}, {text:'Paused after 15s',quoted:true},
      {text:'Reconnecting',quoted:true}],
  });
  f = fixture({ mains: [quotedPause.main] });
  result = await f.ui.read({ threadId: 'old-thread', text: '说明工作后暂停了以及 Reconnecting' });
  assert.equal(result.stopped, false, 'Old-turn and message text are not native status');
  assert.equal(result.reconnecting, false);
  assert.equal(result.assistantText, 'Paused after 15s');

  // The native final-assistant wrapper also surrounds a live commentary item.
  // Only its actual message phase distinguishes progress from the answer.
  const progress = conversation('review workflow', [
    { text: '先把实现和现有检查摸清，再查功能缺口、交互和 UI。', phase: 'commentary', finalMarker: true },
    { text: '还在执行检查', phase: 'analysis' },
    { text: '尚未获得消息类型的文字' },
  ], { stopped: true });
  f = fixture({ mains: [progress.main] });
  result = await f.ui.read({ threadId: 'old-thread', text: 'review workflow' });
  assert.equal(result.matched, true);
  assert.equal(result.assistantText, '', 'Progress must not create an assistant reply bubble');
  assert.equal(result.stop, true, 'Filtering progress must keep generation tracking active');
  progress.messages.push(...conversation('', [
    '先检查文件，然后运行检查。', '修复已完成。',
  ]).messages);
  progress.messages.push(...conversation('', [
    { text: '检查仍在进行', phase: 'commentary' },
  ]).messages);
  result = await f.ui.read({ threadId: 'old-thread', text: 'review workflow' });
  assert.equal(result.assistantText, '先检查文件，然后运行检查。\n\n修复已完成。',
    'Keep every final answer paragraph without matching text keywords or taking the last message');
  progress.main.closest = () => ({});
  f.window.__lingerChatgptReplyTargets.set('background-thread', { main: progress.main, previousUser: null });
  assert.equal((await f.ui.read({ threadId: 'background-thread', text: 'review workflow' })).assistantText,
    result.assistantText, 'Cached background pages must apply the same phase filter');
  const continued = conversation('continued turn', [
    { text: '阶段提示', phase: 'final_answer', id: 'early' },
    { text: '正式回复第一段', phase: 'final_answer', id: 'last' },
    { text: '正式回复第二段', phase: 'final_answer', id: 'last' },
  ]);
  f = fixture({ mains: [continued.main] });
  assert.equal((await f.ui.read({ threadId: 'old-thread', text: 'continued turn' })).assistantText,
    '正式回复第一段\n\n正式回复第二段', 'Earlier final-phase items must stay separate from the terminal reply');

  // Reading the captured page continues after navigation, including its stop
  // state, without borrowing the active thread's message or composer chrome.
  const captured = conversation('same question', ['x'.repeat(12000)], { hidden: true, stopped: true });
  f.window.__lingerChatgptReplyTargets.set('other-thread', { main: captured.main, previousUser: null });
  result = await f.ui.read({ threadId: 'other-thread', text: 'same question' });
  assert.equal(result.assistantText.length, 12000);
  assert.equal(result.stop, true);
  assert.equal((await f.ui.stop({ threadId: 'other-thread' })).ok, true);
  assert.equal(captured.stops(), 1);
  assert.equal((await f.ui.stop({ threadId: 'new-thread' })).ok, false);
  assert.equal((await f.ui.stop({ threadId: 'missing' })).ok, false);
  assert.equal(captured.stops(), 1);
  captured.main.isConnected = false;
  assert.equal((await f.ui.read({ threadId: 'other-thread', text: 'same question' })).matched, false);

  // Identical successive prompts must not reuse the previous turn while React
  // is still mounting the new one. Capture the page through the real send path.
  const repeated = conversation('repeat', ['old answer']);
  f = fixture({ mains: [repeated.main] });
  await f.ui.send({ threadId: 'draft-1', text: 'repeat', focus: 'new' });
  assert.equal((await f.ui.read({ threadId: 'new-thread', text: 'repeat' })).matched, false);
  repeated.replaceUser('repeat');
  repeated.messages[0].innerText = 'new answer';
  assert.equal((await f.ui.read({ threadId: 'new-thread', text: 'repeat' })).assistantText, 'new answer');

  result = await f.ui.recover({ threadId: 'new-thread', text: 'repeat' });
  assert.equal(result.ok, true);
  assert.equal(f.stats().sends, 1); // recovery only observes the existing turn
  assert.equal((await f.ui.recover({ threadId: 'missing', text: 'repeat' })).ok, false);
  assert.equal(f.stats().sends, 1);

  // The by-id path must establish the same boundary before awaiting native
  // acceptance. Identical text, remounted nodes and retained old paragraphs
  // must not manufacture a new assistant bubble.
  for (const phone of [false, true]) {
    const prompt = '将当前所有会话文件需要提交的全部提交并推送，发布线上和中继';
    const oldText = '已全部提交、推送并发布线上与中继。';
    const same = conversation(prompt, [{ text: oldText, phase: 'final_answer', id: 'old-final' }], { userId: 'old-user' });
    let apiCalls = 0;
    f = fixture({ mains: [same.main], api: { send: async () => {
      apiCalls++;
      return { ok: true, threadId: 'old-thread' };
    } } });
    assert.equal((await f.ui.send({ threadId: 'old-thread', text: prompt, focus: 'thread', phone })).how, 'by-id');
    for (let tick = 0; tick < 4; tick++) {
      assert.equal((await f.ui.read({ threadId: 'old-thread', text: prompt })).matched, false,
        'By-id acceptance cannot make the previous identical prompt current');
    }
    same.replaceUser(prompt, 'old-user');
    assert.equal((await f.ui.read({ threadId: 'old-thread', text: prompt })).matched, false,
      'Remounting the old native item does not create a new turn');
    same.replaceUser(prompt, 'new-user');
    assert.equal((await f.ui.read({ threadId: 'old-thread', text: prompt })).assistantText, '',
      'Old final paragraphs retained while the new user mounts stay excluded');
    same.messages.splice(0, same.messages.length, ...conversation('', [{ text: oldText, phase: 'final_answer', id: 'new-final' }]).messages);
    result = await f.ui.read({ threadId: 'old-thread', text: prompt });
    assert.equal(result.assistantText, oldText, 'A new native answer may legitimately repeat exactly the same text');
    assert.equal(result.userItemId, 'new-user');
    assert.equal(result.assistantItemId, 'new-final');
    same.main.closest = () => ({});
    f.selectThread('unrelated-thread');
    assert.equal((await f.ui.read({ threadId: 'old-thread', text: prompt })).assistantText, oldText,
      'The accepted exact page continues to work in the background');
    assert.equal(apiCalls, 1);
    assert.equal(f.stats().sends, 0, 'By-id sends never fall through to clicking Send');
  }

  const remounted = conversation('repeat during acceptance', [{ text: 'old result', phase: 'final_answer', id: 'old-result' }], { userId: 'old-user' });
  f = fixture({ mains: [remounted.main], api: { send: async () => {
    remounted.replaceUser('repeat during acceptance', 'old-user');
    return { ok: true, threadId: 'old-thread' };
  } } });
  await f.ui.send({ threadId: 'old-thread', text: 'repeat during acceptance', phone: true, focus: 'thread' });
  assert.equal((await f.ui.read({ threadId: 'old-thread', text: 'repeat during acceptance' })).matched, false,
    'The old user identity is captured before the asynchronous native send');

  const reusedNode = conversation('reused native user node', [{ text: 'old result', phase: 'final_answer', id: 'reused-old' }], { userId: 'reused-old-user' });
  f = fixture({ mains: [reusedNode.main], api: { send: async () => {
    reusedNode.user().__reactFiberTest.memoizedProps.item.searchItemId = 'reused-new-user';
    reusedNode.messages.splice(0, reusedNode.messages.length, ...conversation('', [{ text: 'new result', phase: 'final_answer', id: 'reused-new' }]).messages);
    return { ok: true, threadId: 'old-thread' };
  } } });
  await f.ui.send({ threadId: 'old-thread', text: 'reused native user node', phone: true, focus: 'thread' });
  assert.equal((await f.ui.read({ threadId: 'old-thread', text: 'reused native user node' })).assistantText, 'new result',
    'New native identities stay usable when React reuses the exact user DOM node');

  const oldPage = conversation('page remount repeat', [{ text: 'old page answer', phase: 'final_answer', id: 'page-old-answer' }], { userId: 'page-old-user' });
  const mountedPages = [oldPage.main];
  f = fixture({ mains: mountedPages, api: { send: async () => ({ ok: true, threadId: 'old-thread' }) } });
  await f.ui.send({ threadId: 'old-thread', text: 'page remount repeat', phone: true, focus: 'thread' });
  const remountedPage = conversation('page remount repeat', [{ text: 'old page answer', phase: 'final_answer', id: 'page-old-answer' }], { userId: 'page-old-user' });
  oldPage.main.isConnected = false;
  mountedPages.splice(0, mountedPages.length, remountedPage.main);
  assert.equal((await f.ui.read({ threadId: 'old-thread', text: 'page remount repeat' })).matched, false,
    'Replacing the entire page must not erase the accepted send boundary');
  remountedPage.replaceUser('page remount repeat', 'page-new-user');
  remountedPage.messages.splice(0, remountedPage.messages.length, ...conversation('', [{ text: 'new page answer', phase: 'final_answer', id: 'page-new-answer' }]).messages);
  assert.equal((await f.ui.read({ threadId: 'old-thread', text: 'page remount repeat' })).assistantText, 'new page answer');

  const legacyPage = conversation('legacy item identity', [{ text: 'legacy answer', phase: 'final_answer', id: 'legacy-answer' }],
    { userId: 'legacy-user', legacyIds: true });
  f = fixture({ mains: [legacyPage.main] });
  result = await f.ui.read({ threadId: 'old-thread', text: 'legacy item identity' });
  assert.equal(result.userItemId, 'legacy-user');
  assert.equal(result.assistantItemId, 'legacy-answer');

  const composerRepeat = conversation('ordinary composer repeat', [{ text: 'old composer result', phase: 'final_answer', id: 'composer-old-answer' }],
    { userId: 'composer-old-user' });
  f = fixture({ mains: [composerRepeat.main] });
  await f.ui.send({ threadId: 'old-thread', text: 'ordinary composer repeat', phone: true, focus: 'thread' });
  composerRepeat.replaceUser('ordinary composer repeat', 'composer-old-user');
  assert.equal((await f.ui.read({ threadId: 'old-thread', text: 'ordinary composer repeat' })).matched, false,
    'The actual composer path rejects an old user remounted with the same searchItemId');
  composerRepeat.replaceUser('ordinary composer repeat', 'composer-new-user');
  assert.equal((await f.ui.read({ threadId: 'old-thread', text: 'ordinary composer repeat' })).assistantText, '');
  composerRepeat.messages.splice(0, composerRepeat.messages.length,
    ...conversation('', [{ text: 'new composer result', phase: 'final_answer', id: 'composer-new-answer' }]).messages);
  assert.equal((await f.ui.read({ threadId: 'old-thread', text: 'ordinary composer repeat' })).assistantText, 'new composer result');

  // A cached exact background page must not borrow the selected chat's user.
  const background = conversation('background repeat', [{ text: 'old background', phase: 'final_answer', id: 'bg-old' }], { hidden: true, userId: 'bg-user' });
  const foreground = conversation('background repeat', [{ text: 'unrelated final', phase: 'final_answer', id: 'fg-final' }]);
  f = fixture({ selected: 'foreground-thread', mains: [background.main, foreground.main],
    api: { send: async () => ({ ok: true, threadId: 'background-thread' }) } });
  f.window.__lingerChatgptReplyTargets.set('background-thread', { main: background.main, previousUser: null });
  await f.ui.send({ threadId: 'background-thread', text: 'background repeat', phone: true, focus: 'thread' });
  assert.equal((await f.ui.read({ threadId: 'background-thread', text: 'background repeat' })).matched, false);
  background.replaceUser('background repeat', 'bg-new-user');
  background.messages.splice(0, background.messages.length, ...conversation('', [{ text: 'new background', phase: 'final_answer', id: 'bg-new' }]).messages);
  assert.equal((await f.ui.read({ threadId: 'background-thread', text: 'background repeat' })).assistantText, 'new background');
  assert.equal(f.stats().navigationClicks, 0);

  // The home surface may be replaced on Send. A cached old page cannot be
  // used for the new draft, even if it remains connected in the renderer.
  const beforeSend = conversation('previous question', ['previous answer']);
  const afterSend = conversation('fresh question', ['fresh answer']);
  const replacedPages = [beforeSend.main];
  f = fixture({ mains: replacedPages, onSend: () => replacedPages.splice(0, 1, afterSend.main) });
  assert.equal((await f.ui.send({ threadId: 'draft-replaced', text: 'fresh question', focus: 'new' })).ok, true);
  f.selectThread('another-thread');
  assert.equal((await f.ui.read({ threadId: 'draft-replaced', text: 'fresh question' })).assistantText, 'fresh answer');
  assert.equal((await f.ui.read({ threadId: 'late-backend-id', aliasThreadId: 'draft-replaced', text: 'fresh question' })).assistantText, 'fresh answer',
    'A late backend binding retains the captured page while another chat is selected');
  assert.equal(f.stats().sends, 1, 'Page replacement does not resend the prompt');

  // Another send can reuse the same connected page while its previous watcher
  // runs in the background. Equal prompts are not proof of thread identity.
  const reused = conversation('identical prompt', ['old thread answer']);
  f = fixture({ mains: [reused.main] });
  f.window.__lingerChatgptReplyTargets.set('previous-thread', { main: reused.main, previousUser: null });
  assert.equal((await f.ui.read({ threadId: 'previous-thread', text: 'identical prompt' })).matched, true);
  await f.ui.send({ threadId: 'next-draft', text: 'identical prompt', focus: 'new' });
  reused.replaceUser('identical prompt');
  reused.messages[0].innerText = 'new thread answer';
  assert.equal((await f.ui.read({ threadId: 'previous-thread', text: 'identical prompt' })).matched, false);
  assert.equal((await f.ui.read({ threadId: 'next-draft', text: 'identical prompt' })).assistantText, 'new thread answer');
  assert.equal((await f.ui.read({ threadId: 'new-thread', text: 'identical prompt' })).assistantText, 'new thread answer');
  const clicksBeforeRecovery = f.stats().clicks;
  assert.equal((await f.ui.recover({ threadId: 'previous-thread', text: 'identical prompt', navigate: false })).reason, 'thread-not-active');
  assert.equal((await f.ui.recover({ threadId: 'new-thread', text: 'different prompt', navigate: false })).reason, 'turn-not-ready');
  assert.equal((await f.ui.recover({ threadId: 'new-thread', text: 'identical prompt', navigate: false })).ok, true);
  assert.equal(f.stats().clicks, clicksBeforeRecovery, 'Startup recovery does not switch conversations');
  // First sends must select the full path even when the client remembers
  // hellome and multiple projects share the visible folder label.
  const projects = [{ id: 'hellome-id', label: 'hellome', path: 'C:/work/hellome' },
    { id: 'linger-id', label: 'linger', path: 'C:/work/linger' },
    { id: 'other-linger', label: 'linger', path: 'D:/work/linger' }];
  f = fixture({ projects, homeComposer: true, delayedProject: true, remountProject: true });
  result = await f.ui.send({ threadId: 'remounted-project-draft', text: 'use the current editor',
    focus: 'new', cwd: 'C:/work/linger' });
  assert.equal(result.ok, true, 'Project selection can replace the original editor');
  assert.deepEqual(f.stats().sentProjects, ['linger-id']);
  assert.equal(f.stats().sends, 1);
  for (const phone of [false, true]) {
    for (const projectWait of [false, true]) {
      f = fixture({ projects, homeComposer: true, mountAfterTicks: projectWait ? 0 : 50,
        rejectProject: projectWait, onTick: ({ ticks }) => { if (ticks === 3) f.openDialog(); } });
      result = await f.ui.send({ threadId: 'draft-delayed-modal', text: 'keep unsent', phone,
        focus: 'new', cwd: 'C:/work/linger' });
      assert.equal(result.reason, 'native-dialog-open', 'Navigation and project waits must report the blocking confirmation');
      assert.ok(f.stats().ticks <= 3, 'Stop waiting as soon as a confirmation appears');
      assert.equal(f.stats().sends, 0); assert.equal(f.stats().inputEvents, 0);
      assert.equal(f.stats().clicks, 1);
    }
    f = fixture({ noComposer: true });
    result = await f.ui.send({ threadId: 'draft-cancelled-mount', text: 'keep unsent', phone,
      focus: 'new', canSubmit: () => f.stats().ticks < 3 });
    assert.equal(result.reason, 'send-expired');
    assert.ok(f.stats().ticks <= 3, 'A cancelled navigation does not wait for the mount timeout');
    assert.equal(f.stats().sends, 0); assert.equal(f.stats().inputEvents, 0);
    f = fixture({ noComposer: true, onTick: ({ ticks }) => {
      if (ticks === 3) f.window.__lingerTeamWindowLease = { owner: 'another-controller' };
    } });
    assert.equal((await f.ui.create()).reason, 'team-window-owned');
    assert.ok(f.stats().ticks <= 3);
    assert.equal(f.stats().inputEvents, 0);
  }
  for (const phone of [false, true]) {
    for (const focus of ['thread', 'new']) {
      for (const overlay of [{ nonModalDialog: true }, { hintPopover: true }, { coachmark: true }]) {
        f = fixture({ projects, ...overlay, homeComposer: focus === 'new' });
        result = await f.ui.send({ threadId: focus === 'thread' ? 'old-thread' : 'draft-with-preview',
          text: 'Send while an informational popover is open', phone, focus, cwd: focus === 'new' ? 'C:/work/linger' : '' });
        assert.equal(result.ok, true, `Informational popover blocked the send: ${JSON.stringify({ overlay, result })}`);
        assert.equal(f.stats().sends, 1);
        assert.equal(f.stats().accessClicks, 0);
      }
    }
    for (const dialog of [{}, { dialogModal: 'true', dialogPopover: 'hint' }, { dialogRole: 'alertdialog', dialogPopover: 'hint' },
      { dialogSlot: 'popover-content' }, { dialogModal: 'true', dialogSlot: 'popover-content', dialogClass: 'bg-coachmark' }]) {
      f = fixture({ projects, homeComposer: true, nonModalDialog: true, hintPopover: true, coachmark: true,
        dialogOpen: true, ...dialog, text: 'keep the desktop draft' });
      result = await f.ui.send({ threadId: 'draft-modal', text: 'unsent', phone, focus: 'new', cwd: 'C:/work/linger' });
      assert.equal(result.reason, 'native-dialog-open');
      assert.equal(result.dialogTitle, 'Other confirmation');
      assert.equal((await f.ui.create({ cwd: 'C:/work/linger' })).reason, 'native-dialog-open');
      assert.equal(f.stats().clicks, 0); assert.equal(f.stats().inputEvents, 0); assert.equal(f.stats().sends, 0);
      assert.equal(f.box.raw, 'keep the desktop draft');
    }
    f = parameterPicker({ confirmEffort: true });
    result = await f.ui.send({ threadId: 'old-thread', text: 'unsent', phone, focus: 'thread', effort: 'low' });
    assert.equal(result.reason, 'native-dialog-open');
    assert.equal(f.stats().sends, 0); assert.equal(f.stats().inputEvents, 0);
    assert.ok(f.stats().ticks < 20, 'A newly opened confirmation is surfaced without waiting for a model timeout');
  }
  f = fixture({ coachmark: true });
  result = await f.ui.prepareModelChange({ threadId: 'old-thread', effort: 'max' });
  assert.equal(result.ok, true, 'The annotation tip must allow Max preparation for a waiting conversation');
  assert.equal(f.stats().sends, 0);
  for (const phone of [false, true]) for (const delayedDialogClose of [false, true]) {
    f = parameterPicker({ ultraDialog: true, nonModalDialog: true, delayedDialogClose, dialogCoversPage: true });
    result = await f.ui.send({ threadId: 'old-thread', text: 'Ultra send', phone, focus: 'thread', effort: 'ultra', serviceTier: 'priority' });
    assert.equal(result.ok, true, JSON.stringify(result));
    assert.equal(f.stats().accessClicks, 1);
    assert.equal(f.stats().sends, 1);
    assert.equal(f.selected().effort, 'ultra');
    assert.equal(f.selected().tier, 'priority');
  }
  f = parameterPicker({ ultraDialog: true, dialogOpen: true });
  result = await f.ui.applyModelOptions({ threadId: 'old-thread', effort: 'ultra' });
  assert.equal(result.ok, true, JSON.stringify(result));
  assert.equal(f.stats().accessClicks, 1);
  f = parameterPicker({ ultraDialog: true, dialogOpen: true, dialogCoversPage: true });
  result = await f.ui.send({ threadId: 'old-thread', text: 'Retry pending Ultra', phone: true, focus: 'thread', effort: 'ultra' });
  assert.equal(result.ok, true, JSON.stringify(result));
  assert.equal(f.stats().accessClicks, 1);
  assert.equal(f.stats().sends, 1);
  f = parameterPicker({ ultraDialog: true, dialogOpen: true, dialogCoversPage: true });
  result = await f.ui.prepareModelChange({ threadId: 'old-thread', effort: 'ultra' });
  assert.equal(result.ok, true, JSON.stringify(result));
  assert.equal(f.stats().accessClicks, 1);
  assert.equal(f.stats().sends, 0);
  f = parameterPicker({ ultraDialog: true, dialogTitle: 'Enable Ultra with Full access?', accessLabel: 'Use full access' });
  result = await f.ui.applyModelOptions({ threadId: 'old-thread', effort: 'ultra' });
  assert.equal(result.ok, true, JSON.stringify(result));
  assert.equal(f.stats().accessClicks, 1);
  for (const options of [
    { dialogTitle: 'Unrelated permission confirmation' },
    { accessLabel: 'Continue' }, { driftAtDialog: true }, { stuckDialog: true }, { rejectEffort: true },
  ]) {
    f = parameterPicker({ ultraDialog: true, ...options });
    result = await f.ui.send({ threadId: 'old-thread', text: 'must not send', phone: true, focus: 'thread', effort: 'ultra' });
    assert.equal(result.ok, false, JSON.stringify(options));
    assert.equal(f.stats().sends, 0);
    assert.ok(f.stats().accessClicks <= 1);
    if (options.dialogTitle || options.accessLabel || options.driftAtDialog) assert.equal(f.stats().accessClicks, 0);
  }
  f = parameterPicker({ ultraDialog: true, dialogOpen: true });
  result = await f.ui.applyModelOptions({ threadId: 'different-thread', effort: 'ultra' });
  assert.equal(result.reason, 'thread-not-active');
  assert.equal(f.stats().accessClicks, 0);
  f = parameterPicker({ ultraDialog: true });
  f.ui.setScheduler({ canSubmit: () => f.stats().ticks < 1 });
  result = await f.ui.applyModelOptions({ threadId: 'old-thread', effort: 'ultra' });
  assert.equal(result.reason, 'model-change-expired');
  assert.equal(f.stats().accessClicks, 0);
  f = parameterPicker({ ultraDialog: true, dialogOpen: true });
  result = await f.ui.models({ readOnly: true });
  assert.equal(f.stats().accessClicks, 0, 'Catalog reads never approve permissions');
  for (const phone of [false, true]) for (const delayedProject of [false, true]) {
    f = fixture({ projects, homeComposer: true, delayedProject,
      api: { create() { throw Error('unscoped API create'); }, send() { throw Error('unscoped API send'); } } });
    result = await f.ui.send({ threadId: 'draft-project', text: 'correct project', phone, focus: 'new', cwd: 'c:\\WORK\\linger\\' });
    assert.equal(result.ok, true, JSON.stringify(result));
    assert.deepEqual(f.stats().projectClicks, ['linger-id']);
    assert.deepEqual(f.stats().sentProjects, ['linger-id']);
    assert.equal(f.stats().sends, 1);
  }
  for (const [options, cwd, reason] of [
    [{ projects }, 'C:/missing/linger', 'project-not-found'],
    [{ projects: [...projects, { id: 'duplicate', path: 'C:/work/linger' }] }, 'C:/work/linger', 'project-ambiguous'],
    [{ projects, noProjectButton: true }, 'C:/work/linger', 'project-create-unavailable'],
    [{ projects, rejectProject: true }, 'C:/work/linger', 'project-not-selected'],
    [{ projects: [{ id: 'cloud', path: 'C:/work/linger', source: 'chatgpt' }] }, 'C:/work/linger', 'project-not-found'],
    [{ projects: [{ id: 'unix', path: '/work/Linger' }] }, '/work/linger', 'project-not-found'],
  ]) {
    f = fixture({ ...options, homeComposer: true, text: 'existing desktop draft' });
    result = await f.ui.send({ threadId: 'draft-project', text: 'unsent prompt', phone: true, focus: 'new', cwd });
    assert.equal(result.reason, reason);
    assert.equal(f.stats().sends, 0);
    assert.equal(f.stats().inputEvents, 0);
    if (reason === 'project-not-found' || reason === 'project-ambiguous') {
      assert.equal(f.stats().clicks, 0, 'no fallback to generic New Chat');
      assert.equal(f.box.raw, 'existing desktop draft');
    }
  }
  f = fixture({ projects, homeComposer: true, onTick: ({ box, selectProject }) => {
    if (box.raw === 'project drift') selectProject('hellome-id');
  } });
  result = await f.ui.send({ threadId: 'draft-project', text: 'project drift', focus: 'new', cwd: 'C:/work/linger' });
  assert.equal(result.reason, 'project-not-selected');
  assert.equal(f.stats().sends, 0);
  assert.equal(f.box.raw, 'project drift', 'project drift does not clear another project draft');
  f = fixture({ projects, homeComposer: true });
  result = await f.ui.send({ threadId: 'draft-project', text: 'cancelled', focus: 'new', cwd: 'C:/work/linger',
    canSubmit: () => f.stats().ticks < 1 });
  assert.equal(result.reason, 'send-expired');
  assert.equal(f.stats().sends, 0);
  assert.equal(f.stats().inputEvents, 0);
  for (const [path, cwd] of [['C:/', 'c:\\'], ['/', '/']]) {
    f = fixture({ projects: [{ id: 'root-id', path }], homeComposer: true });
    result = await f.ui.send({ threadId: 'root-draft', text: 'root project', focus: 'new', cwd });
    assert.equal(result.ok, true);
    assert.deepEqual(f.stats().sentProjects, ['root-id']);
  }
  // Existing threads retain their own workspace and never enter project selection.
  f = fixture();
  result = await f.ui.send({ threadId: 'old-thread', text: 'continue', focus: 'thread', cwd: 'C:/ignored' });
  assert.equal(result.ok, true);
  assert.deepEqual(f.stats().projectClicks, []);
  // Shared-window ownership is checked before any navigation, typing or send.
  f = fixture(); f.window.__lingerTeamWindowLease = { owner: 'team-one' };
  for (const action of [() => f.ui.send({threadId:'old-thread',text:'blocked'}), () => f.ui.create(), () => f.ui.openThread('old-thread'), () => f.ui.stop({threadId:'old-thread'}), () => f.ui.prepareModelChange({threadId:'old-thread'})]) {
    assert.equal((await action()).reason, 'team-window-owned');
  }
  assert.equal(f.stats().sends,0); assert.equal(f.stats().inputEvents,0); assert.equal(f.stats().navigationClicks,0);
  f.ui.setScheduler({teamOwner:'team-one'});
  assert.equal((await f.ui.send({threadId:'old-thread',text:'owned send'})).ok,true);
  f = fixture({onTick: () => { f.window.__lingerTeamWindowLease={owner:'new-owner'}; }});
  f.window.__lingerTeamWindowLease={owner:'team-one'};f.ui.setScheduler({teamOwner:'team-one'});
  assert.equal((await f.ui.send({threadId:'old-thread',text:'late owner change'})).ok,false);
  assert.equal(f.stats().sends,0,'An old in-flight controller cannot submit after ownership changes');
  console.log('ChatGPT desktop behavior checks passed (model options, exact threads, draft guards, scoped replies, recovery, full-path first-send project binding, duplicate labels, missing/ambiguous projects, selection drift and cancellation).');
})().catch(error => { console.error(error); process.exitCode = 1; });
