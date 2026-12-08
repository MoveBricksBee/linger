// Read-only inventory of renderer contexts; never calls decision callbacks.
const { evaluate } = require('./chatgpt-desktop-probe.cjs');
evaluate(`(() => {
  const out = [], seen = new Set();
  for (const node of document.querySelectorAll('main, [data-app-action-sidebar-thread-id]')) {
    let fiber = node[Object.keys(node).find(key => key.startsWith('__reactFiber'))];
    for (let depth = 0; fiber && depth < 100; depth++, fiber = fiber.return) {
      if (seen.has(fiber)) continue; seen.add(fiber);
      const props = fiber.memoizedProps;
      if (!props || typeof props !== 'object') continue;
      const values = Object.entries(props).filter(([key]) => key !== 'children').map(([key, value]) => ({
        key, type: typeof value, keys: value && typeof value === 'object' ? Object.keys(value).slice(0, 20) : [],
        scope: !!value && typeof value.get === 'function' && typeof value.watch === 'function'
      }));
      const relevant = values.filter(row => row.scope || /^(scope|manager|store|request|requests)$/.test(row.key));
      if (relevant.length && out.length < 12) out.push(relevant);
    }
  }
  return out;
})()`).then(value => console.log(JSON.stringify(value, null, 2))).catch(error => { console.error(error); process.exitCode = 1; });
