'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const root = path.resolve(__dirname, '..');
const scriptPath = path.join(root, 'frontend/assets/linger-session-handoff.js');
const scriptSource = fs.readFileSync(scriptPath, 'utf8');

class FakeElement {
  constructor(tag) {
    this.tagName = String(tag || 'div').toUpperCase();
    this.className = '';
    this.id = '';
    this.hidden = false;
    this.disabled = false;
    this.checked = false;
    this.value = '';
    this.title = '';
    this.type = '';
    this.tabIndex = 0;
    this.readOnly = false;
    this.dataset = {};
    this.attributes = new Map();
    this.style = {
      props: new Map(),
      setProperty(k, v) { this.props.set(k, v); },
    };
    this.children = [];
    this.parentElement = null;
    this.listeners = new Map();
    this._text = '';
    this.innerHTML = '';
  }
  get isConnected() { return true; }
  remove() {
    if (this.parentElement) {
      const parent = this.parentElement;
      parent.children = parent.children.filter(child => child !== this);
      this.parentElement = null;
    }
  }
  get childNodes() { return this.children; }
  get textContent() {
    if (this.children.length === 0) return this._text;
    return this._text + this.children.map(c => (typeof c === 'string' ? c : c.textContent)).join('');
  }
  set textContent(v) {
    this._text = String(v ?? '');
    this.children = [];
  }
  setAttribute(k, v) { this.attributes.set(k, String(v)); }
  getAttribute(k) { return this.attributes.get(k) ?? null; }
  append(...nodes) {
    for (const n of nodes) {
      if (n == null) continue;
      if (typeof n === 'object') n.parentElement = this;
      this.children.push(n);
    }
  }
  prepend(...nodes) {
    for (const n of nodes.reverse()) {
      if (n == null) continue;
      if (typeof n === 'object') n.parentElement = this;
      this.children.unshift(n);
    }
  }
  replaceChildren(...nodes) {
    this.children = [];
    this._text = '';
    this.append(...nodes);
  }
  addEventListener(ev, fn) {
    if (!this.listeners.has(ev)) this.listeners.set(ev, []);
    this.listeners.get(ev).push(fn);
  }
  async change(val) {
    if (val !== undefined) this.value = String(val);
    const fns = this.listeners.get('change') || [];
    for (const fn of fns) {
      await fn({ target: this, stopPropagation() {} });
    }
  }
  async click() {
    if (this.disabled) return;
    const fns = this.listeners.get('click') || [];
    for (const fn of fns) {
      await fn({ target: this, stopPropagation() {} });
    }
  }
  queryAll(pred) {
    const out = [];
    const walk = node => {
      if (!node || typeof node !== 'object') return;
      if (pred(node)) out.push(node);
      for (const child of node.children || []) walk(child);
    };
    walk(this);
    return out;
  }
}

function makeSandbox({ desktop = true, invoke, mobileRequest }) {
  const body = new FakeElement('body');
  const mainBody = new FakeElement('div');
  mainBody.className = 'linger-ui-main__body';
  body.append(mainBody);
  const storageMap = new Map();
  const localStorage = {
    getItem: k => (storageMap.has(k) ? storageMap.get(k) : null),
    setItem: (k, v) => storageMap.set(k, String(v)),
    removeItem: k => storageMap.delete(k),
  };
  const document = {
    body,
    createElement: tag => new FakeElement(tag),
    createElementNS: (_ns, tag) => new FakeElement(tag),
    getElementById: id => body.queryAll(n => n.id === id)[0] || null,
    querySelector: sel => {
      if (sel === '.linger-ui-main__body' || sel === '.linger-ui-main' || sel === '#chat-screen .chat-thread') {
        return mainBody;
      }
      return null;
    },
    addEventListener() {},
  };
  const windowObj = {
    document,
    localStorage,
    __TAURI_INTERNALS__: desktop ? { invoke } : undefined,
    __TAURI__: desktop ? { event: { listen: async () => {} } } : undefined,
  };
  const ctx = vm.createContext({
    window: windowObj,
    document,
    localStorage,
    console,
    setInterval: () => 1,
    clearInterval: () => {},
    crypto: { randomUUID: () => 'uuid-test-1' },
  });
  vm.runInContext(scriptSource, ctx);
  return { window: windowObj, document, body, mainBody, localStorage, storageMap };
}

function samplePreview(overrides = {}) {
  return {
    sourceId: 'cursor-src-1',
    sourceTitle: '源任务',
    sourceEngine: 'cursor',
    sourceEngineLabel: 'Cursor',
    sourceAvailable: true,
    sourceUnavailableReason: null,
    exportDir: '/Users/demo/handoffs',
    exportDirIsFallback: false,
    selectedMode: 'native_archive',
    selectedTargetId: overrides.selectedTargetId || null,
    targetMode: overrides.targetMode || 'existing',
    selectedCreateSpec: overrides.selectedCreateSpec || null,
    selectedCreateAvailable: overrides.selectedCreateAvailable ?? false,
    selectedCreateReason: overrides.selectedCreateReason || null,
    defaultWorkspace: '/proj/a',
    workspaceChoices: [
      { path: '/proj/a', name: 'a', source: 'source', hasCursorWindow: false },
      { path: '/proj/b', name: 'b', source: 'cursor_window', hasCursorWindow: true },
    ],
    newClients: [
      {
        id: 'chatgpt',
        label: 'ChatGPT',
        defaultEngine: 'chatgpt',
        defaultTransport: 'desktop',
        available: true,
        unavailableReason: null,
        requiresWorkspace: true,
        autoWritesRules: false,
        supportsModelOptions: true,
        deliveryFormat: 'inline',
        deliveryNote: '已内联',
        rulesPath: null,
        variants: [
          { id: 'desktop', label: 'ChatGPT 桌面版', engine: 'chatgpt', transport: 'desktop', available: true, isDefault: true },
          { id: 'silent', label: 'ChatGPT 静默后台', engine: 'chatgpt', transport: 'silent', available: true, isDefault: false },
        ],
        agents: [],
      },
      { id: 'cursor', label: 'Cursor', defaultEngine: 'cursor', available: false, unavailableReason: '缺少在线 Cursor 窗口', requiresWorkspace: true, autoWritesRules: true, supportsModelOptions: true, deliveryFormat: 'file_ref', deliveryNote: '', variants: [], agents: [] },
      { id: 'grok', label: 'Grok CLI', defaultEngine: 'grok', available: true, requiresWorkspace: true, autoWritesRules: true, supportsModelOptions: true, deliveryFormat: 'file_ref', deliveryNote: '', variants: [], agents: [] },
      { id: 'grok-bot', label: 'Grok Bot', defaultEngine: 'grok-bot', available: false, unavailableReason: '当前账号下 Agent 均已有会话', requiresWorkspace: false, autoWritesRules: false, supportsModelOptions: false, deliveryFormat: 'inline', deliveryNote: '', variants: [], agents: [] },
      { id: 'claude', label: 'Claude Code', defaultEngine: 'claude', available: true, requiresWorkspace: true, autoWritesRules: false, supportsModelOptions: true, deliveryFormat: 'file_ref', deliveryNote: '', variants: [], agents: [] },
      { id: 'antigravity', label: 'Antigravity', defaultEngine: 'antigravity', available: true, requiresWorkspace: true, autoWritesRules: false, supportsModelOptions: true, deliveryFormat: 'file_ref', deliveryNote: '', variants: [], agents: [] },
      { id: 'kiro', label: 'Kiro', defaultEngine: 'kiro', available: true, requiresWorkspace: true, autoWritesRules: false, supportsModelOptions: true, deliveryFormat: 'file_ref', deliveryNote: '', variants: [{ id: 'kiro', label: 'Kiro CLI', engine: 'kiro', available: true, isDefault: true }, { id: 'kiro-ide', label: 'Kiro IDE', engine: 'kiro-ide', available: true, isDefault: false }], agents: [] },
    ],
    deliveryFormat: overrides.deliveryFormat || null,
    deliveryBadge: overrides.deliveryBadge || null,
    inlineRecommendSummary: !!overrides.inlineRecommendSummary,
    inlineChunkCount: overrides.inlineChunkCount || 1,
    rulesPath: overrides.rulesPath || null,
    previewPrompt: overrides.previewPrompt || '',
    summaryPromptPreview: overrides.summaryPromptPreview || null,
    modes: [
      { mode: 'native_archive', title: '整理源会话上下文并接续（离线·推荐）', description: 'desc1', available: true, reason: null, recommended: true },
      { mode: 'context_file', title: '导出 Linger 对话上下文并接续（离线）', description: 'desc2', available: true, reason: null, recommended: false },
      { mode: 'context_file_summarize', title: '先写摘要再转移（由当前助手总结）', description: 'desc3', available: true, reason: null, recommended: false },
    ],
    groups: [
      {
        id: 'chatgpt',
        label: 'ChatGPT',
        engines: ['chatgpt'],
        sessions: [
          {
            id: 'chatgpt-1',
            title: 'ChatGPT 目标',
            engine: 'chatgpt',
            engineLabel: 'ChatGPT 桌面版',
            groupId: 'chatgpt',
            groupLabel: 'ChatGPT',
            workspace: '/proj/a',
            statusKind: 'offline',
            statusText: '空闲',
            available: true,
            unavailableReason: null,
            canWriteRules: false,
            fixableRulesWorkspace: null,
            deliveryFormat: 'inline',
            deliveryNote: '已内联',
            rulesPath: null,
            queuedUntilWait: false,
          },
        ],
      },
      {
        id: 'cursor',
        label: 'Cursor',
        engines: ['cursor'],
        sessions: [
          {
            id: 'cursor-bad',
            title: '缺少规则的 Cursor',
            engine: 'cursor',
            engineLabel: 'Cursor',
            groupId: 'cursor',
            groupLabel: 'Cursor',
            workspace: '/proj/b',
            statusKind: 'offline',
            statusText: '离线',
            available: false,
            unavailableReason: '目标工作区缺少或需更新 Cursor Linger 规则',
            canWriteRules: true,
            fixableRulesWorkspace: '/proj/b',
            deliveryFormat: 'file_ref',
            deliveryNote: '文件引用',
            rulesPath: null,
            queuedUntilWait: true,
          },
        ],
      },
      { id: 'grok', label: 'Grok CLI', engines: ['grok'], sessions: [{ id: 'grok-1', title: 'Grok 会话', engine: 'grok', engineLabel: 'Grok CLI', groupId: 'grok', groupLabel: 'Grok CLI', statusKind: 'offline', statusText: '空闲', available: true, deliveryFormat: 'file_ref', deliveryNote: '' }] },
      { id: 'grok-bot', label: 'Grok Bot', engines: ['grok-bot'], sessions: [{ id: 'grokbot-1', title: 'Bot 未绑定', engine: 'grok-bot', engineLabel: 'Grok Bot', groupId: 'grok-bot', groupLabel: 'Grok Bot', statusKind: 'offline', statusText: '未绑定 Agent', available: false, unavailableReason: 'Grok Bot 会话未绑定 Agent', deliveryFormat: 'inline', deliveryNote: '' }] },
      { id: 'claude', label: 'Claude Code', engines: ['claude'], sessions: [{ id: 'claude-1', title: 'Claude 会话', engine: 'claude', engineLabel: 'Claude Code', groupId: 'claude', groupLabel: 'Claude Code', statusKind: 'online', statusText: '等待回复', available: true, deliveryFormat: 'file_ref', deliveryNote: '' }] },
      { id: 'antigravity', label: 'Antigravity', engines: ['antigravity'], sessions: [{ id: 'antigravity-1', title: 'Antigravity 会话', engine: 'antigravity', engineLabel: 'Antigravity', groupId: 'antigravity', groupLabel: 'Antigravity', statusKind: 'online', statusText: '等待回复', available: true, deliveryFormat: 'file_ref', deliveryNote: '' }] },
      { id: 'kiro', label: 'Kiro', engines: ['kiro', 'kiro-ide'], sessions: [{ id: 'kiro-ide-1', title: 'Kiro IDE 会话', engine: 'kiro-ide', engineLabel: 'Kiro IDE', groupId: 'kiro', groupLabel: 'Kiro', statusKind: 'offline', statusText: '空闲', available: true, deliveryFormat: 'inline', deliveryNote: '' }] },
    ],
  };
}

(async () => {
  // Only acknowledged, unchanged items may leave either copy of the outbox.
  {
    let finish;
    const fixture = makeSandbox({desktop:true, invoke:(_, {request}) =>
      request.op === 'migrate_legacy' ? new Promise(resolve => { finish = resolve; }) : {handoffs:[]}});
    const key = 'linger.desktopOutbox.v1';
    const restore = id => ({type:'restore', _key:id, targetHandoff:{currentId:'s', targetId:'t', systemPromptForTarget:id}});
    const live = {s:[restore('ok'),restore('skipped'),restore('changed'),{draft:'old'},{draft:'withdrawn'}]};
    const save = () => fixture.localStorage.setItem(key, JSON.stringify(live));
    save();
    fixture.window.lingerSessionHandoff.bindDesktop({getOutbox:()=>live,toast(){}});
    live.s[2].targetHandoff.systemPromptForTarget = 'new prompt';
    live.s.splice(3,2,{draft:'edited'},{draft:'added'});
    save();
    finish({ok:true,migratedIndices:[0,2],migrated:[{},{}],skipped:[{reason:'session_missing'}]});
    await new Promise(resolve => setImmediate(resolve));
    const disk = JSON.parse(fixture.localStorage.getItem(key));
    assert.deepEqual(disk.s.map(row=>row._key || row.draft),['skipped','changed','edited','added']);
    assert.equal(JSON.stringify(live), JSON.stringify(disk));
  }

  // 1. Desktop test: 7 client groups, disabled target with write_rules, inline preview, legacy migration, auto-jump
  const desktopCalls = [];
  const jumped = [];
  const toasts = [];
  let handoffList = [];
  const desktopEnv = makeSandbox({
    desktop: true,
    invoke: async (cmd, args) => {
      desktopCalls.push({ cmd, request: args?.request });
      if (cmd !== 'session_handoff_request') return null;
      const req = args.request;
      if (req.op === 'migrate_legacy') return { ok: true, migrated: req.items, skipped: [] };
      if (req.op === 'status') return { ok: true, available: true, handoffs: handoffList, activeCount: handoffList.filter(h => h.phase !== 'completed').length };
      if (req.op === 'write_rules') return { ok: true, path: '/proj/b/.cursor/rules/linger.mdc' };
      if (req.op === 'compose_models') {
        return {
          ok: true,
          models: [{ id: 'gpt-5.4', displayName: 'GPT-5.4', reasoningEfforts: [{ effort: 'high', label: 'High' }] }],
          modes: [{ id: 'agent', name: 'Agent' }],
        };
      }
      if (req.op === 'preview') {
        if (req.targetMode === 'create_new') {
          const spec = req.targetCreate || { engine: 'claude', workspace: '/proj/a' };
          return samplePreview({
            targetMode: 'create_new',
            selectedCreateSpec: spec,
            selectedCreateAvailable: true,
            deliveryFormat: spec.engine === 'chatgpt' ? 'inline' : 'file_ref',
            deliveryBadge: spec.engine === 'chatgpt' ? '已内联' : '文件引用',
            previewPrompt: '[LINGER HANDOFF — AUTO CREATE ' + spec.engine + ']',
          });
        }
        if (req.targetId === 'chatgpt-1') {
          return samplePreview({
            selectedTargetId: 'chatgpt-1',
            deliveryFormat: 'inline',
            deliveryBadge: '已内联（约分 2 段，建议改用「先摘要」）',
            inlineRecommendSummary: true,
            inlineChunkCount: 2,
            previewPrompt: '[LINGER HANDOFF — INLINE PART 1/2]',
          });
        }
        return samplePreview();
      }
      if (req.op === 'start') {
        const isCreate = req.targetMode === 'create_new';
        const done = {
          id: isCreate ? 'handoff-create-1' : 'handoff-1',
          revision: 3,
          sourceId: req.sourceId,
          sourceTitle: '源任务',
          sourceEngine: 'cursor',
          targetId: isCreate ? 'chatgpt-auto-99' : req.targetId,
          targetTitle: isCreate ? '源任务' : 'ChatGPT 目标',
          targetEngine: isCreate ? (req.targetCreate?.engine || 'chatgpt') : 'chatgpt',
          targetMode: isCreate ? 'create_new' : 'existing',
          targetCreated: isCreate,
          phase: 'completed',
          sourceClosed: isCreate,
          error: isCreate ? null : '源会话收尾未确认',
          statusMessage: isCreate ? '已完成转移至「源任务」' : '已投递至「ChatGPT 目标」，但源会话未完成收尾；无需重发',
        };
        handoffList = [done];
        return { ok: true, created: true, handoff: done };
      }
      return { ok: true };
    },
  });

  // Seed legacy outbox with 1 restore item + 1 normal text item
  desktopEnv.localStorage.setItem(
    'linger.desktopOutbox.v1',
    JSON.stringify({
      'mcp-9-2': [
        { type: 'restore', _key: 'ob8', targetHandoff: { currentId: 'mcp-9-2', targetId: 'mcp-9-1', systemPromptForTarget: 'hello' } },
        { type: 'text', _key: 'ob9', draft: '保留普通待发草稿' },
      ],
    })
  );

  const api = desktopEnv.window.lingerSessionHandoff;
  api.bindDesktop({
    openTarget: (id, engine) => jumped.push({ id, engine }),
    toast: (msg, kind) => toasts.push({ msg, kind }),
  });
  await new Promise(r => setTimeout(r, 10));

  // Verify legacy restore item migrated and normal text item preserved
  const migratedCall = desktopCalls.find(c => c.request?.op === 'migrate_legacy');
  assert.ok(migratedCall, 'legacy restore item must be migrated on startup');
  assert.equal(migratedCall.request.items.length, 1);
  assert.equal(migratedCall.request.items[0].targetId, 'mcp-9-1');
  const remainingOutbox = JSON.parse(desktopEnv.localStorage.getItem('linger.desktopOutbox.v1'));
  assert.equal(remainingOutbox['mcp-9-2'].length, 1);
  assert.equal(remainingOutbox['mcp-9-2'][0].draft, '保留普通待发草稿');

  // Open handoff modal and inspect all 7 client groups + greyed-out reasons
  await api.open('cursor-src-1');
  const groups = desktopEnv.body.queryAll(n => n.className === 'lsh-group');
  assert.equal(groups.length, 7, 'modal must render all 7 client groups');

  const disabledTargets = desktopEnv.body.queryAll(n => n.className.includes('lsh-target') && n.className.includes('is-disabled'));
  assert.equal(disabledTargets.length, 2, 'missing-rules Cursor & unbound Grok Bot must be disabled');

  // Click one-click "写入规则" on the disabled Cursor target
  const writeBtn = desktopEnv.body.queryAll(n => n.tagName === 'BUTTON' && n.textContent === '写入规则')[0];
  assert.ok(writeBtn, 'missing-rules Cursor target must offer write_rules button');
  await writeBtn.click();
  assert.ok(desktopCalls.some(c => c.request?.op === 'write_rules' && c.request?.workspace === '/proj/b'));

  // Select ChatGPT target -> preview should show inline warning & prompt
  const chatgptRow = desktopEnv.body.queryAll(n => n.dataset?.targetId === 'chatgpt-1')[0];
  await chatgptRow.click();
  await new Promise(r => setTimeout(r, 15));
  const alerts = desktopEnv.body.queryAll(n => n.className === 'lsh-alert');
  assert.ok(alerts.some(a => a.textContent.includes('80,000')), 'inline >80k warning must display');
  const textareas = desktopEnv.body.queryAll(n => n.tagName === 'TEXTAREA');
  assert.ok(textareas.some(t => t.value.includes('INLINE PART 1/2')), 'preview must render backend prompt');

  // Click "开始转移" -> completes & auto-switches to target session + client engine
  const startBtn = desktopEnv.body.queryAll(n => n.tagName === 'BUTTON' && n.textContent === '开始转移')[0];
  await startBtn.click();
  await new Promise(r => setTimeout(r, 15));
  assert.deepEqual(jumped, [{ id: 'chatgpt-1', engine: 'chatgpt' }], 'completed transfer must switch client and session');
  assert.equal(toasts.at(-1).kind, 'warning', 'source cleanup failure must not show a success toast');
  assert.match(toasts.at(-1).msg, /源会话未完成收尾.*无需重发/);

  // 1b. Desktop auto-create target flow: switch to 自动新建会话, pick ChatGPT silent + workspace + model, start & jump
  await api.open('cursor-src-1');
  const createTabBtn = desktopEnv.body.queryAll(n => n.dataset?.targetMode === 'create_new')[0];
  assert.ok(createTabBtn, 'modal must offer 自动新建会话 segmented button');
  await createTabBtn.click();
  await new Promise(r => setTimeout(r, 15));
  const clientCards = desktopEnv.body.queryAll(n => !!n.dataset?.newClient);
  assert.equal(clientCards.length, 7, 'auto-create grid must render all 7 clients');

  const chatgptCard = desktopEnv.body.queryAll(n => n.dataset?.newClient === 'chatgpt')[0];
  await chatgptCard.click();
  await new Promise(r => setTimeout(r, 15));
  const silentPill = desktopEnv.body.queryAll(n => n.dataset?.variantId === 'silent')[0];
  assert.ok(silentPill, 'ChatGPT auto-create must expose silent variant');
  await silentPill.click();
  await new Promise(r => setTimeout(r, 15));
  const wsSel = desktopEnv.body.queryAll(n => n.dataset?.role === 'target-workspace')[0];
  assert.ok(wsSel, 'workspace selector must render');
  await wsSel.click();
  await desktopEnv.body.queryAll(n => n.dataset?.optionValue === '/proj/b')[0].click();
  await new Promise(r => setTimeout(r, 15));
  const advToggle = desktopEnv.body.queryAll(n => n.className === 'lsh-advanced-toggle')[0];
  assert.ok(advToggle, 'advanced model options toggle must render');
  await advToggle.click();
  await new Promise(r => setTimeout(r, 15));
  const modelSel = desktopEnv.body.queryAll(n => n.dataset?.role === 'target-model')[0];
  assert.ok(modelSel, 'compose_models should populate model select');
  await modelSel.click();
  await desktopEnv.body.queryAll(n => n.dataset?.optionValue === 'gpt-5.4')[0].click();

  const createStartBtn = desktopEnv.body.queryAll(n => n.tagName === 'BUTTON' && n.textContent === '新建会话并转移')[0];
  assert.ok(createStartBtn && !createStartBtn.disabled, '新建会话并转移 button must be enabled');
  await createStartBtn.click();
  await new Promise(r => setTimeout(r, 15));
  const createStartCall = desktopCalls.filter(c => c.request?.op === 'start').pop();
  assert.equal(createStartCall.request.targetMode, 'create_new');
  assert.equal(createStartCall.request.targetCreate.engine, 'chatgpt');
  assert.equal(createStartCall.request.targetCreate.transport, 'silent');
  assert.equal(createStartCall.request.targetCreate.workspace, '/proj/b');
  assert.equal(createStartCall.request.targetCreate.model, 'gpt-5.4');
  assert.deepEqual(jumped[jumped.length - 1], { id: 'chatgpt-auto-99', engine: 'chatgpt' }, 'auto-created transfer must jump to new session');

  // 2. Mobile test: bindMenu + /api/session-handoff request + delivery_unknown banner reconcile
  const mobileCalls = [];
  const mobileToasts = [];
  const mobileEnv = makeSandbox({ desktop: false });
  const mobileApi = mobileEnv.window.lingerSessionHandoff;
  mobileApi.bindPhone({
    request: async req => {
      mobileCalls.push(req);
      if (req.op === 'status') {
        return {
          ok: true,
          handoffs: [{
            id: 'h-unk',
            revision: 2,
            sourceId: 'chatgpt-1',
            sourceTitle: '源',
            sourceEngine: 'chatgpt',
            targetId: 'cursor-1',
            targetTitle: '目标',
            targetEngine: 'cursor',
            phase: 'delivery_unknown',
            statusMessage: '投递结果未知，不会自动重发',
          }],
        };
      }
      if (req.op === 'reconcile') {
        return {
          status: 'confirmed_sent',
          detail: '已确认送达',
          handoff: {
            id: 'h-unk',
            revision: 3,
            sourceId: 'chatgpt-1',
            sourceTitle: '源',
            sourceEngine: 'chatgpt',
            targetId: 'cursor-1',
            targetTitle: '目标',
            targetEngine: 'cursor',
            phase: 'completed',
            sourceClosed: false,
            error: '源会话收尾未确认',
            statusMessage: '已投递，但源会话未完成收尾；无需重发',
          },
        };
      }
      return samplePreview();
    },
    context: () => ({ sessionId: 'chatgpt-1' }),
    openTarget: () => {},
    toast: (msg, kind) => mobileToasts.push({ msg, kind: kind?.kind }),
  });
  mobileApi.setActiveSession('chatgpt-1');
  await mobileApi.refresh();

  const banner = mobileEnv.body.queryAll(n => n.id === 'linger-session-handoff-banner')[0];
  assert.ok(banner && !banner.hidden, 'mobile delivery_unknown banner must appear');
  const recBtn = banner.queryAll(n => n.tagName === 'BUTTON' && n.textContent === '核对回执')[0];
  assert.ok(recBtn, 'delivery_unknown banner must offer reconcile button');
  await recBtn.click();
  assert.ok(mobileCalls.some(c => c.op === 'reconcile' && c.handoffId === 'h-unk'));

  assert.deepEqual(mobileToasts, [{ msg: '已投递，但源会话未完成收尾；无需重发', kind: 'warning' }],
    'manual reconcile must not overwrite the source cleanup warning with a success toast');

  // Mobile ⋯ menu entry
  const menu = new FakeElement('div');
  const entry = mobileApi.bindMenu({ desktop: false, getAutomationContext: () => ({ sessionId: 'chatgpt-1' }) }, menu, () => {});
  assert.ok(entry && entry.textContent.includes('转移恢复'), 'mobile menu must include transfer entry');

  // 3. Retry create target banner action on failed auto-create handoff
  const retryCalls = [];
  const retryEnv = makeSandbox({ desktop: false });
  const retryApi = retryEnv.window.lingerSessionHandoff;
  retryApi.bindPhone({
    request: async req => {
      retryCalls.push(req);
      if (req.op === 'status') {
        return {
          ok: true,
          handoffs: [{
            id: 'h-retry-create',
            revision: 4,
            sourceId: 'claude-src',
            sourceTitle: '架构评审',
            sourceEngine: 'claude',
            targetId: '',
            targetTitle: 'Antigravity（新会话）',
            targetEngine: 'antigravity',
            targetMode: 'create_new',
            targetCreateFailed: true,
            phase: 'failed',
            statusMessage: '摘要已保存，但自动创建 Antigravity 新会话失败',
          }],
        };
      }
      if (req.op === 'reconcile') {
        return {
          status: 'target_created',
          detail: '已重新创建目标会话并继续投递',
          handoff: {
            id: 'h-retry-create',
            revision: 7,
            sourceId: 'claude-src',
            sourceTitle: '架构评审',
            sourceEngine: 'claude',
            targetId: 'antigravity-new-1',
            targetTitle: '架构评审',
            targetEngine: 'antigravity',
            targetMode: 'create_new',
            targetCreated: true,
            targetCreateFailed: false,
            phase: 'completed',
            statusMessage: '已完成转移',
          },
        };
      }
      return { ok: true };
    },
    context: () => ({ sessionId: 'claude-src' }),
    openTarget: () => {},
    toast: () => {},
  });
  retryApi.setActiveSession('claude-src');
  await retryApi.refresh();
  const retryBanner = retryEnv.body.queryAll(n => n.id === 'linger-session-handoff-banner')[0];
  assert.ok(retryBanner && !retryBanner.hidden, 'failed target_create banner must appear');
  const retryBtn = retryBanner.queryAll(n => n.tagName === 'BUTTON' && n.textContent === '重试创建目标会话')[0];
  assert.ok(retryBtn, 'failed target_create banner must offer retry_create_target button');
  await retryBtn.click();
  assert.ok(
    retryCalls.some(c => c.op === 'reconcile' && c.handoffId === 'h-retry-create' && c.confirmAction === 'retry_create_target'),
    'clicking retry button must invoke reconcile retry_create_target'
  );

  console.log(JSON.stringify({ ok: true, desktopGroups: 7, autoCreateClients: 7, retryCreateBanner: true, legacyMigrated: true, mobileMenuAndReconcile: true }));
})();
