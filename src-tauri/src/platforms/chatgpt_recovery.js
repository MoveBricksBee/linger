// Read the already-open desktop sidebar without navigating or sending a prompt.
(async inspectThread => {
  const checkedAt = Date.now();
  const threads = [];
  for (const node of document.querySelectorAll('[data-app-action-sidebar-thread-id]')) {
    const local = node.getAttribute('data-app-action-sidebar-thread-id') || '';
    const host = node.getAttribute('data-app-action-sidebar-thread-host-id');
    if (host && host !== 'local') continue;
    let id = '', cwd = '', state = '';
    let fiber = node[Object.keys(node).find(key => key.startsWith('__reactFiber'))];
    for (let depth = 0; fiber && depth < 20; depth++, fiber = fiber.return) {
      const props = fiber.memoizedProps || {};
      if (!id && typeof props.conversationId === 'string') id = props.conversationId;
      if (!cwd && typeof props.displayCwd === 'string') cwd = props.displayCwd;
      if (!state && typeof props.statusState?.type === 'string') state = props.statusState.type;
    }
    // client-new-thread's UUID is a UI key, never the persisted conversation ID.
    if (!id && /^local:[0-9a-f-]{36}$/i.test(local)) id = local.slice(6);
    if (!id) continue;
    threads.push({ id, clientThreadId: local, cwd, state,
      title: node.getAttribute('data-app-action-sidebar-thread-title') || '' });
  }
  // The sidebar can keep a loading badge after the app-server unloads a
  // completed thread. Confirm the latest turn before clearing that status.
  const checks = new Map();
  await Promise.allSettled(threads.map(async row => {
    if (row.state !== 'loading' || !/^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(row.id)) return;
    if (!checks.has(row.id)) checks.set(row.id, inspectThread(row.id));
    const status = await checks.get(row.id);
    if (status.state === 'idle' && status.turnId) row.nativeIdleAt = checkedAt;
  }));
  return { threads };
})
