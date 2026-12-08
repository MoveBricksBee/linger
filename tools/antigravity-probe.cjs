// Read-only diagnostics for Antigravity desktop transport.
const fs = require('node:fs');
const path = require('node:path');

function getDevToolsPort() {
  const appData = process.env.APPDATA || path.join(process.env.USERPROFILE, 'AppData', 'Roaming');
  const portFile = path.join(appData, 'Antigravity', 'DevToolsActivePort');
  if (!fs.existsSync(portFile)) throw new Error('DevToolsActivePort not found: ' + portFile);
  const lines = fs.readFileSync(portFile, 'utf8').trim().split(/\r?\n/);
  return parseInt(lines[0], 10);
}

async function evaluate(expression) {
  const port = getDevToolsPort();
  const res = await fetch(`http://127.0.0.1:${port}/json/list`);
  const targets = await res.json();
  const pages = [];
  for (const target of targets) {
    if (target.type !== 'page' || !target.webSocketDebuggerUrl) continue;
    const url = URL.parse(target.url);
    if (!url || !['http:', 'https:'].includes(url.protocol) || !['127.0.0.1', '[::1]', 'localhost'].includes(url.hostname)) continue;
    pages.push({ target, pathname: url.pathname });
  }
  const target = (pages.find(page => page.pathname.startsWith('/c/')) || pages.find(page => page.pathname === '/'))?.target;
  if (!target) throw Error('Antigravity main page unavailable');
  const socket = new WebSocket(target.webSocketDebuggerUrl);
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => { socket.close(); reject(Error('CDP timeout')); }, 15000);
    socket.addEventListener('open', () => socket.send(JSON.stringify({
      id: 1,
      method: 'Runtime.evaluate',
      params: { expression, awaitPromise: true, returnByValue: true }
    })));
    socket.addEventListener('error', reject);
    socket.addEventListener('message', event => {
      const message = JSON.parse(event.data);
      if (message.id !== 1) return;
      clearTimeout(timer);
      socket.close();
      if (message.error || message.result.exceptionDetails) {
        reject(Error(JSON.stringify(message.error || message.result.exceptionDetails)));
      } else {
        resolve(message.result.result.value);
      }
    });
  });
}

module.exports = { getDevToolsPort, evaluate };

if (require.main === module) {
  const mode = process.argv[2] || 'overview';
  let expr = '';
  if (mode === 'overview') {
    expr = `(() => {
      return {
        title: document.title,
        url: location.href,
        bodyClasses: document.body.className,
        inputs: Array.from(document.querySelectorAll('textarea, input, [contenteditable="true"]')).map(el => ({
          tag: el.tagName,
          id: el.id,
          className: el.className,
          placeholder: el.placeholder || '',
          contentEditable: el.contentEditable
        }))
      };
    })()`;
  } else if (mode === 'buttons') {
    expr = `(() => {
      return Array.from(document.querySelectorAll('button, [role="button"], a')).map(b => ({
        text: (b.innerText || b.getAttribute('aria-label') || '').trim().slice(0, 60),
        tag: b.tagName,
        ariaLabel: b.getAttribute('aria-label'),
        href: b.getAttribute('href')
      })).filter(b => b.text).slice(0, 50);
    })()`;
  } else if (mode === 'db') {
    const { DatabaseSync } = require('node:sqlite');
    const userProfile = process.env.USERPROFILE || 'C:\\Users\\Administrator';
    const dbPath = path.join(userProfile, '.gemini', 'antigravity', 'conversation_summaries.db');
    const db = new DatabaseSync(dbPath, { readOnly: true });
    const tables = db.prepare("SELECT tbl_name, sql FROM sqlite_master WHERE type='table'").all();
    console.log('Tables in db:', JSON.stringify(tables, null, 2));
    for (const t of tables) {
      if (t.tbl_name.startsWith('sqlite_')) continue;
      const count = db.prepare(`SELECT COUNT(*) as c FROM "${t.tbl_name}"`).get();
      console.log(`Count in ${t.tbl_name}:`, count.c);
      const rows = db.prepare(`SELECT * FROM "${t.tbl_name}" ORDER BY rowid DESC LIMIT 2`).all();
      console.log(`Rows from ${t.tbl_name}:`, JSON.stringify(rows, null, 2));
    }
    return;
  } else {
    expr = process.argv[2];
  }
  evaluate(expr)
    .then(v => console.log(JSON.stringify(v, null, 2)))
    .catch(e => { console.error(e); process.exitCode = 1; });
}
