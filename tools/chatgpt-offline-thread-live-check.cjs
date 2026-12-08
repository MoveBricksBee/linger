// Verify native navigation to a persisted older thread. Requests the original
// route; does not type, submit prompts, change models or stop a running turn.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { evaluate } = require('./chatgpt-desktop-probe.cjs');

(async () => {
  const thread = process.argv[2];
  assert.match(thread || '', /^[a-f0-9]{8}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{12}$/i);
  const stored = JSON.parse(fs.readFileSync(path.join(process.env.APPDATA, 'com.linger.app/sessions.json'), 'utf8'));
  const session = stored.sessions.find(s => s.platform === 'chatgpt' &&
    [s.chatgptThreadId, s.pageThreadId].includes(thread));
  assert.ok(session, 'Exact persisted binding exists');
  const source = fs.readFileSync(path.join(__dirname, '../src-tauri/src/platforms/chatgpt_desktop_ui.js'), 'utf8');
  const result = await evaluate(`(async () => {
    const thread = ${JSON.stringify(thread)};
    const visible = node => node && !node.closest("[inert], [aria-hidden='true'], [data-app-shell-active-page='false']") &&
      node.getBoundingClientRect().width > 0;
    const main = () => [...document.querySelectorAll('[data-codex-history-swipe-page]')].find(visible);
    function* ancestors(node) {
      let fiber = node?.[Object.keys(node).find(k => k.startsWith('__reactFiber'))];
      for (let depth = 0; fiber && depth < 400; depth++, fiber = fiber.return) yield fiber.memoizedProps;
    }
    const routerOf = () => {
      for (const props of ancestors(main())) {
        const candidate = props?.value?.router || props?.router;
        if (typeof candidate?.navigate === 'function') return candidate;
      }
      return null;
    };
    const contextOf = () => {
      for (const props of ancestors(main())) if (props?.value?.routeKind) return props.value;
      return null;
    }
    const router = routerOf();
    if (!router) throw Error('Native router unavailable');
    const previous = { ...router.state.location, pathname: contextOf()?.pathname || router.state.location.pathname };
    const drafts = [...document.querySelectorAll('[data-codex-composer]')].map(node => [node, node.value ?? node.innerText]);
    const rows = [...document.querySelectorAll('[data-app-action-sidebar-thread-id]')];
    const absentFromSidebar = !rows.some(row => (row.getAttribute('data-app-action-sidebar-thread-id') || '').includes(thread));
    let inputs = 0;
    const onInput = () => { inputs++; };
    document.addEventListener('input', onInput, true);
    try {
      const ui = ${source};
      const opened = await ui.openThread(thread);
      const context = contextOf();
      return { ok: context?.routeKind === 'local-thread' && context?.conversationId === thread,
        thread, absentFromSidebar, sidebarRows: rows.length, threadOpened: opened.ok === true,
        nativePath: context?.pathname, inputEvents: inputs,
        originalDraftsPreserved: drafts.every(([node, text]) => !node.isConnected || (node.value ?? node.innerText) === text),
        modelPromptsSent: 0 };
    } finally {
      document.removeEventListener('input', onInput, true);
      // If the user navigated elsewhere during the probe, preserve that choice.
      if (contextOf()?.pathname === '/local/' + thread) {
        Promise.resolve(routerOf()?.navigate({ pathname: previous.pathname, search: previous.search, hash: previous.hash },
          { replace: true, state: previous.state })).catch(() => {});
      }
    }
  })()`);
  assert.equal(result.ok, true, 'Exact native conversation mounted');
  assert.equal(result.threadOpened, true, 'Exact conversation editor is ready');
  assert.equal(result.inputEvents, 0, 'Navigation did not type into any editor');
  assert.equal(result.originalDraftsPreserved, true, 'Existing drafts retained');
  console.log(JSON.stringify(result));
})().catch(error => { console.error(error.stack); process.exitCode = 1; });
