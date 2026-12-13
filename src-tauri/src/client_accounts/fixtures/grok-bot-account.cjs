'use strict';

const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const vm = require('node:vm');
const { File } = require('node:buffer');

const [directory, wsModule, metaPath] = process.argv.slice(2);
const { WebSocketServer } = require(wsModule);
const controlFile = path.join(directory, 'fixtures.json');
const callsFile = path.join(directory, 'calls.jsonl');
const slots = ['a', 'b', 'other'];
const label = slot => `${slot}@example.invalid`;
const key = slot => `grok|user_fixture_${slot}`;
const agent = slot => `agent-${slot}`;
const active = () => slots.find(slot => JSON.parse(fs.readFileSync(metaPath, 'utf8')).value === key(slot));
const control = () => JSON.parse(fs.readFileSync(controlFile, 'utf8'));
const log = value => fs.appendFileSync(callsFile, JSON.stringify(value) + '\n');
let menuOpen = false;
let switchOpen = false;
let draft = '';
let foreignDraft = '';
let foreignSelected = false;
let activeEditor;
let attachmentPreview;
let manualRevision;
let dropFallbackAck = false;
let dropInterruptAck = false;
const pageState = {};
const pageLifecycle = new Map();
const interruptedTurns = new Set();
const journalRows = [];
const journals = new Map();
let delayedSend;
let suspendedSend;
const deniedRevocations = new Map();
let documentRevision;

function nativeJournal(slot) {
  if (!journals.has(slot)) journals.set(slot, {
    snapshots: { get: () => control().journal === 'unsupported' ? {} : ({ records: journalRows.map(row => ({
      ...row, phase: control().journal === 'accepted' ? 'accepted-awaiting-echo' : 'dispatching',
    })) }) },
    sendPrompt: async ({ agentId, prompt, attachments }) => {
      if (agentId !== agent(slot) || active() !== slot) throw new Error('Wrong account');
      log({ kind: 'send', slot, agentId, prompt, ...(attachments ? { attachments } : {}) });
      const { journal, receiptNonce } = control();
      if (journal === 'late' || journal === 'retryable') {
        const nonce = receiptNonce || 'fixture-native-nonce';
        journalRows.push({ agentId, input: { prompt, attachments }, nonce,
          ...(journal === 'retryable' ? { failedAtMs: Date.now() } : {}) });
        throw Object.assign(new Error('gateway-transport-failed'), { nonce });
      }
    },
    async resendFailed({ nonce }) { log({ kind: 'resend', slot, nonce }); },
  });
  return journals.get(slot);
}
const picker = { files: [], dispatchEvent(event) {
  if (event.type !== 'change') return;
  const { switchDuringAttachment, blurDuringAttachment } = control();
  log({ kind: 'stage-attachments', files: picker.files.map(file => file.name) });
  if (switchDuringAttachment) {
    foreignSelected = true;
    activeEditor = foreignComposer;
    foreignDraft = switchDuringAttachment;
    log({ kind: 'switch-during-attachment', draft: foreignDraft });
  } else if (blurDuringAttachment) {
    activeEditor = null;
    log({ kind: 'blur-composer', phase: 'attachments' });
  }
} };
class DataTransfer {
  files = [];
  items = { add: file => this.files.push(file) };
}
const composer = { get innerText() { return draft; }, focus() { activeEditor = composer; log({ kind: 'focus-composer' }); } };
const foreignComposer = { get innerText() { return foreignDraft; } };
const form = {
  querySelector: () => picker,
  querySelectorAll: selector => attachmentPreview && selector.includes('attachment-preview') ? [attachmentPreview] : [],
  addEventListener() {},
};

function insertText(text) {
  if (activeEditor === foreignComposer) {
    foreignDraft += text;
    log({ kind: 'type-foreign-composer' });
    return;
  }
  draft += text;
  log({ kind: 'type-composer' });
  const { editStagedFiles: edit, blurAfterTyping } = control();
  if (edit && picker.files.length) {
    const original = picker.files[0];
    picker.files = edit === 'replace'
      ? [new File([Buffer.alloc(original.size, 35)], original.name, { type: original.type })]
      : [];
    log({ kind: 'edit-staged-files', edit, draft });
  }
  if (blurAfterTyping) {
    activeEditor = null;
    log({ kind: 'blur-composer', phase: 'text' });
  }
}

function element(attributes = {}, innerText = '', click = () => {}, children = () => []) {
  return {
    getAttribute: name => attributes[name] ?? null,
    hasAttribute: name => Object.hasOwn(attributes, name),
    getClientRects: () => [true],
    matches: () => false,
    querySelectorAll: children,
    querySelector: () => null,
    click,
    className: '',
    innerText,
  };
}

function renderer(clicking, pauseAttachment, replacementTurn) {
  const slot = active();
  const { busy, wrongSwitch, hideAgent, disableSubmit, selectedAgent: visibleAgent,
    manualDraft, manualFile, manualEdit, loseFallbackAck, driftBeforeFallbackClick,
    addBeforeFallbackClick, nativeTurn: configuredTurn, loseInterruptAck, hideStopIdentity, hideStopTurnId } = control();
  const nativeTurn = replacementTurn || configuredTurn;
  const activeTurn = () => nativeTurn && !interruptedTurns.has(nativeTurn.id) ? nativeTurn : null;
  const visibleTurn = () => {
    const turn = activeTurn();
    return !turn || hideStopIdentity ? null : hideStopTurnId ? { sessionId: turn.sessionId, nonce: turn.nonce } : turn;
  };
  if (manualEdit !== undefined && manualRevision !== manualEdit) {
    manualRevision = manualEdit;
    draft = manualDraft || '';
    picker.files = manualFile ? [{name: manualFile}] : [];
    attachmentPreview = null;
    foreignSelected = false;
    log({ kind: 'manual-draft', draft, file: manualFile || null, agentId: visibleAgent || agent(slot) });
  }
  const selectedAgent = clicking && driftBeforeFallbackClick ||
    foreignSelected && agent('other') || visibleAgent;
  if (clicking && addBeforeFallbackClick) {
    if (addBeforeFallbackClick === 'picker') {
      picker.files = [new File(['manual'], 'late.png', { type: 'image/png' })];
    } else {
      attachmentPreview = element({ 'data-testid': 'attachment-preview', 'data-attachment-id': 'late.png' });
    }
    log({ kind: 'add-before-fallback-click', source: addBeforeFallbackClick, draft });
  }
  const trigger = element({
    'aria-label': 'Account menu',
    ...(control().visibleAccountEmail ? { 'data-account-email': label(slot) } : {}),
  }, '', () => {
    menuOpen = !menuOpen;
    switchOpen = false;
    log({ kind: 'toggle-account-menu', open: menuOpen });
  });
  const profile = element({ 'data-current-account-email': label(slot) });
  const switcher = element({}, 'Switch account', () => { switchOpen = true; });
  const menu = element({}, '', () => {}, selector => selector.includes('current-account-email') ? [profile] : [switcher]);
  const popup = element({}, '', () => {}, () => ['a', 'b'].map(choice => element({ 'data-account-slot': key(choice) }, label(choice), () => {
    const selected = wrongSwitch && choice === 'b' ? 'other' : choice;
    fs.writeFileSync(metaPath + '.next', JSON.stringify({ value: key(selected) }));
    fs.renameSync(metaPath + '.next', metaPath);
    log({ kind: 'switch', slot: selected });
    menuOpen = false;
    switchOpen = false;
  })));
  const services = {
    roster: {
      snapshots: { get: () => ({ agents: { rows: [{ id: agent(slot), activeTurn: visibleTurn(),
        isRunningTurn: nativeTurn ? Boolean(activeTurn()) : busy }] } }) },
      async interruptAgentRun({ agentId, sessionId }) {
        if (agentId !== agent(slot) || sessionId !== '') throw new Error('Wrong native stop target');
        const turn = activeTurn();
        log({ kind: 'interrupt', slot, agentId, sessionId, ...(turn ? { turnId: turn.id } : {}) });
        if (turn) interruptedTurns.add(turn.id);
        dropInterruptAck = Boolean(loseInterruptAck);
        return { hadActiveRun: true };
      },
    },
    selection: { readCurrentAgentId: () => selectedAgent || agent(slot) },
    desktop: { async stageAttachmentPath({ filename }) {
      if (pauseAttachment) await pauseAttachment();
      return '/native/' + filename;
    } },
    sendJournal: nativeJournal(slot),
  };
  const root = { __reactContainerFixture: { dependencies: { firstContext: { memoizedValue: services } } } };
  const agentRow = element({ 'data-agent-id': agent(slot), 'aria-label': `Agent ${slot}`,
    'aria-selected': selectedAgent && selectedAgent !== agent(slot) ? 'false' : 'true' },
    '', () => log({ kind: 'focus-agent', slot }));
  const currentRow = element({ 'data-agent-id': selectedAgent, 'aria-selected': 'true' });
  const sendButton = element({ 'aria-label': '发送消息' }, '', () => {
    const files = picker.files.map(file => file.name);
    log({ kind: 'send', slot, agentId: agent(slot), prompt: draft, route: 'fallback', ...(files.length ? {files} : {}) });
    draft = '';
    picker.files = [];
    attachmentPreview = null;
    dropFallbackAck = !!loseFallbackAck;
  });
  sendButton.disabled = !!disableSubmit;
  return {
    get activeElement() { return activeEditor; },
    getSelection() {
      return { selectAllChildren(field) {
        if (activeEditor !== field) throw new Error('Selection changed to a different composer');
      }, collapseToEnd() {} };
    },
    execCommand(command, _showUi, text) {
      if (command !== 'insertText') throw new Error(`Unexpected command: ${command}`);
      insertText(text);
      return true;
    },
    querySelector(selector) {
      if (selector === '#root') return root;
      if (selector === `.sand-agent-item[data-agent-id="${agent(slot)}"]`) {
        if (hideAgent) log({ kind: 'agent-hidden', slot });
        return hideAgent ? null : agentRow;
      }
      if (selector === '.sand-prompt-field') return foreignSelected ? foreignComposer : composer;
      if (selector === 'form.sand-prompt-form') return form;
      if (selector === 'input.sand-prompt-file-input[type=file]') return picker;
      if (selector === 'button[type=submit][aria-label="发送消息"]') return sendButton;
      return null;
    },
    querySelectorAll(selector) {
      if (selector.includes('[aria-haspopup]')) return [trigger];
      if (selector.includes('[data-testid="account-switcher"]')) return switchOpen ? [popup] : [];
      if (selector.includes('[data-testid="account-menu"]')) return menuOpen ? [menu] : [];
      if (selector.includes('.sand-agent-item')) {
        if (hideAgent) { log({ kind: 'agent-hidden', slot }); return []; }
        return selectedAgent && selectedAgent !== agent(slot) ? [agentRow, currentRow] : [agentRow];
      }
      return [];
    },
  };
}

const server = http.createServer((request, response) => {
  const port = server.address().port;
  const value = request.url === '/json/list' ? [{ id: 'bot', type: 'page', title: 'Grok Bot',
    url: 'file:///test/Grok%20Bot.app/Contents/Resources/app.asar/renderer/index.html',
    webSocketDebuggerUrl: `ws://127.0.0.1:${port}/devtools/page/bot` }] : { Browser: 'Grok Bot fixture' };
  const body = JSON.stringify(value);
  response.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(body) });
  response.end(body);
});
const sockets = new WebSocketServer({ server });
sockets.on('connection', socket => {
  socket.on('message', async message => {
    const { id, method, params } = JSON.parse(message.toString());
    try {
      const { switchBeforeTyping, pauseJournalBeforeSubmit, pauseFallbackBeforeClick,
        holdDelayedSend, releaseDelayedSend, pauseSilentAttachment, pauseJournalRetry, releaseSuspendedSend,
        failRevocations, reloadDocument, failStopCapture, replaceBeforeStopCapture, replaceBeforeStop, nativeTurn } = control();
      if (reloadDocument !== undefined && reloadDocument !== documentRevision) {
        pageLifecycle.get('pagehide')?.();
        pageLifecycle.clear();
        for (const key of Object.getOwnPropertySymbols(pageState)) delete pageState[key];
        documentRevision = reloadDocument;
      }
      if (switchBeforeTyping && (method === 'Input.insertText' ||
          method === 'Runtime.evaluate' && params.expression.includes("document.execCommand('insertText'"))) {
        foreignSelected = true;
        activeEditor = foreignComposer;
        foreignDraft = switchBeforeTyping;
        log({ kind: 'switch-before-typing', draft: foreignDraft });
      }
      if (method === 'Input.dispatchKeyEvent' && params?.key === 'Backspace') {
        draft = ''; log({ kind: 'clear-composer' });
      }
      if (method === 'Input.insertText') {
        insertText(params.text);
      }
      let result = {};
      if (method === 'Page.getFrameTree') {
        result = { frameTree: { frame: { id: 'fixture-frame', loaderId: `loader-${documentRevision ?? 0}` } } };
      }
      if (method === 'Runtime.evaluate') {
        const expression = params.expression;
        const stopCapture = expression.includes('return matches.length === 1 ? lingerNativeStopRun');
        if (stopCapture && failStopCapture) {
          log({ kind: 'stop-capture-disconnected' });
          socket.terminate();
          return;
        }
        const stopRecheck = expression.includes('const target = {') && expression.includes('await roster.interruptAgentRun');
        const replacement = ((stopCapture || stopRecheck) && replaceBeforeStopCapture) || (stopRecheck && replaceBeforeStop);
        const revokeToken = /token = ("[^"]+"), action = "revoke"/.exec(expression)?.[1];
        if (revokeToken && (deniedRevocations.get(revokeToken) || 0) < failRevocations) {
          deniedRevocations.set(revokeToken, (deniedRevocations.get(revokeToken) || 0) + 1);
          log({ kind: 'revoke-disconnected', token: JSON.parse(revokeToken) });
          socket.terminate();
          return;
        }
        const journalToken = /const desktopToken = ("[^"]+");/.exec(expression);
        const fallbackToken = /const fallbackToken = ("[^"]+");/.exec(expression);
        const paused = journalToken && pauseJournalBeforeSubmit && expression.includes(`const prompt = ${JSON.stringify(pauseJournalBeforeSubmit)};`)
          ? ['journal', journalToken[1]] : fallbackToken && pauseFallbackBeforeClick === draft
          ? ['fallback', fallbackToken[1]] : null;
        if (paused) {
          const [route, token] = paused;
          delayedSend = { route, expression };
          log({ kind: `${route}-evaluation-paused`, token: JSON.parse(token) });
          socket.terminate();
          return;
        }
        let evaluation;
        const suspend = phase => new Promise(resume => {
          if (suspendedSend) throw new Error('Multiple native scripts suspended in the same fixture');
          suspendedSend = { phase, resume, result: () => evaluation };
          log({ kind: `${phase}-suspended`, token: JSON.parse(journalToken[1]) });
          socket.terminate();
        });
        const matchesPrompt = prompt => journalToken && prompt && expression.includes(`const prompt = ${JSON.stringify(prompt)};`);
        const inAttachment = matchesPrompt(pauseSilentAttachment) && expression.includes('const foreground = false;');
        const document = Object.assign(renderer(expression.includes('send.click();'),
          inAttachment ? () => suspend('silent-attachment') : null, replacement), pageState);
        if ((replaceBeforeStop || replaceBeforeStopCapture) && (stopCapture || replacement)) {
          log({ kind: stopCapture ? 'stop-captured' : 'stop-rechecked', turnId: (replacement || nativeTurn).id });
        }
        const evaluate = source => vm.runInNewContext(source, {
          document, setTimeout: matchesPrompt(pauseJournalRetry)
            ? callback => { suspend('journal-retry').then(callback); } : setTimeout,
          addEventListener: (event, handler) => pageLifecycle.set(event, handler),
          DataTransfer, File, Event, AbortController, atob,
        });
        evaluation = evaluate(expression);
        const value = await evaluation;
        result = { result: { value } };
        if (delayedSend && ((!holdDelayedSend && value?.started === false && /action = "revoke(?:Unsent)?"/.test(expression))
            || (releaseDelayedSend && expression === 'true'))) {
          const { route, expression: original } = delayedSend;
          const late = await evaluate(original);
          const prefix = route === 'journal' ? 'journal-token' : 'submit-token';
          if (![`${prefix}-revoked`, `${prefix}-unavailable`].includes(late.reason)) {
            throw new Error('The delayed native submission was not revoked');
          }
          delayedSend = undefined;
          log({ kind: `late-${route}-evaluation-blocked` });
        }
        if (suspendedSend && releaseSuspendedSend && expression === 'true') {
          const { phase, resume, result: readResult } = suspendedSend;
          suspendedSend = undefined;
          resume();
          log({ kind: `${phase}-released`, result: await readResult() });
        }
        for (const key of Object.getOwnPropertySymbols(pageState)) delete pageState[key];
        for (const key of Object.getOwnPropertySymbols(document)) pageState[key] = document[key];
        if (dropFallbackAck || dropInterruptAck) {
          dropFallbackAck = dropInterruptAck = false;
          socket.terminate();
          return;
        }
      }
      if (socket.readyState === 1) socket.send(JSON.stringify({ id, result }));
    } catch (error) {
      if (socket.readyState === 1) socket.send(JSON.stringify({ id, error: { message: String(error) } }));
    }
  });
});
server.listen(0, '127.0.0.1', () => fs.writeFileSync(path.join(directory, 'port'), String(server.address().port)));
