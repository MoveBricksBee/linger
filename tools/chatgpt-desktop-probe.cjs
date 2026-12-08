// Read-only diagnostics for the desktop transport. No messages are submitted.
const fs = require('node:fs');
async function evaluate(expression, timeoutMs = 15000) {
  let targets, lastError;
  for (const host of ['127.0.0.1', '[::1]']) {
    try {
      targets = await (await fetch(`http://${host}:9334/json/list`, { signal: AbortSignal.timeout(2000) })).json();
      break;
    } catch (error) { lastError = error; }
  }
  if (!targets) throw lastError;
  const target = targets.find(t => t.type === 'page' && t.url === 'app://-/index.html');
  if (!target) throw Error('Desktop main page unavailable');
  const socket = new WebSocket(target.webSocketDebuggerUrl);
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => { socket.close(); reject(Error('CDP timeout')); }, timeoutMs);
    socket.addEventListener('open', () => socket.send(JSON.stringify({ id: 1, method: 'Runtime.evaluate',
      params: { expression, awaitPromise: true, returnByValue: true } })));
    socket.addEventListener('error', reject);
    socket.addEventListener('message', event => {
      const message = JSON.parse(event.data);
      if (message.id !== 1) return;
      clearTimeout(timer); socket.close();
      if (message.error || message.result.exceptionDetails) reject(Error(JSON.stringify(message.error || message.result.exceptionDetails)));
      else resolve(message.result.result.value);
    });
  });
}
module.exports = { evaluate };
if (require.main === module) {
  const expression = process.argv[2] ? fs.readFileSync(process.argv[2], 'utf8') : `(() => {
    const selectors = ['main', '[data-codex-history-swipe-page]', '[data-message-author-role]',
      '[data-message-id]', '[data-testid]', '[data-app-action-sidebar-thread-selected="true"]'];
    return selectors.map(selector => ({ selector, nodes: Array.from(document.querySelectorAll(selector)).map(n => ({
      tag: n.tagName, attributes: Array.from(n.attributes).filter(a => a.name.startsWith('data-') || a.name === 'role').map(a => [a.name, a.value]),
      textLength: (n.innerText || '').length, start: (n.innerText || '').slice(0, 120), end: (n.innerText || '').slice(-120)
    })).slice(0, 30) }));
  })()`;
  evaluate(expression).then(value => console.log(JSON.stringify(value, null, 2))).catch(e => { console.error(e); process.exitCode = 1; });
}
