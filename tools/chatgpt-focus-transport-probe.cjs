// Check native CDP's temporary focus emulation without editing or submitting.
'use strict';
const { evaluate } = require('./chatgpt-desktop-probe.cjs');
(async () => {
  const before = await evaluate('({hidden:document.hidden,focused:document.hasFocus()})');
  let list;
  for (const host of ['127.0.0.1', '[::1]']) {
    try { list = await (await fetch(`http://${host}:9334/json/list`, { signal: AbortSignal.timeout(3000) })).json(); break; } catch (_) {}
  }
  const target = list.find(row => row.type === 'page' && row.url === 'app://-/index.html');
  const socket = new WebSocket(target.webSocketDebuggerUrl);
  await new Promise((resolve, reject) => { socket.addEventListener('open', resolve, {once:true}); socket.addEventListener('error', reject, {once:true}); });
  let id = 0;
  const call = (method, params) => new Promise((resolve, reject) => {
    const current = ++id;
    const listener = event => {
      const value = JSON.parse(event.data);
      if (value.id !== current) return;
      socket.removeEventListener('message', listener);
      if (value.error) reject(Error(JSON.stringify(value.error))); else resolve(value.result);
    };
    socket.addEventListener('message', listener);
    socket.send(JSON.stringify({id:current,method,params}));
  });
  let during;
  try {
    await call('Emulation.setFocusEmulationEnabled', {enabled:true});
    during = (await call('Runtime.evaluate', {expression:'({hidden:document.hidden,focused:document.hasFocus()})',returnByValue:true})).result.value;
    if (process.argv.includes('--draft-check')) {
      const { execFile } = require('node:child_process');
      const path = require('node:path');
      const output = await new Promise((resolve, reject) => execFile(process.execPath,
        [path.join(__dirname, 'chatgpt-draft-send-live-check.cjs')], { windowsHide: true, timeout: 45000 },
        (error, stdout, stderr) => error ? reject(Error(stderr || error.message)) : resolve(stdout.trim())));
      console.log(output);
    }
  } finally {
    await call('Emulation.setFocusEmulationEnabled', {enabled:false}).catch(() => {});
    socket.close();
  }
  const after = await evaluate('({hidden:document.hidden,focused:document.hasFocus()})');
  console.log(JSON.stringify({before,during,after,promptsSent:0}));
})().catch(error => { console.error(error.message); process.exitCode = 1; });
