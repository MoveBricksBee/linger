const { getDevToolsPort } = require('./antigravity-probe.cjs');

async function main() {
  const port = getDevToolsPort();
  const res = await fetch(`http://127.0.0.1:${port}/json/list`);
  const targets = await res.json();
  const target = targets.find(t => t.type === 'page');
  const socket = new WebSocket(target.webSocketDebuggerUrl);

  await new Promise((resolve, reject) => {
    socket.addEventListener('open', resolve);
    socket.addEventListener('error', reject);
  });

  function sendCmd(method, params = {}) {
    return new Promise((resolve) => {
      const id = Math.floor(Math.random() * 100000);
      const handler = (event) => {
        const msg = JSON.parse(event.data);
        if (msg.id === id) {
          socket.removeEventListener('message', handler);
          resolve(msg.result);
        }
      };
      socket.addEventListener('message', handler);
      socket.send(JSON.stringify({ id, method, params }));
    });
  }

  // 1. Focus input
  await sendCmd('Runtime.evaluate', {
    expression: `(() => { const el = document.querySelector('div[contenteditable="true"]'); if (el) el.focus(); return !!el; })()`,
    returnByValue: true
  });

  // 2. Input.insertText
  await sendCmd('Input.insertText', { text: 'hello-from-cdp' });

  // 3. Check input.innerText
  const check = await sendCmd('Runtime.evaluate', {
    expression: `(() => { const el = document.querySelector('div[contenteditable="true"]'); return el ? el.innerText : ''; })()`,
    returnByValue: true
  });
  console.log('Text after Input.insertText:', check?.result?.value);

  // 4. Clear it out using Backspace or lexical clear
  await sendCmd('Runtime.evaluate', {
    expression: `(() => {
      const el = document.querySelector('div[contenteditable="true"]');
      if (el && el.__lexicalEditor) {
        el.__lexicalEditor.update(() => {
          const root = el.__lexicalEditor.getRootElement();
          // clear via selection or lexical
        });
      }
      // Or select all and Backspace
      document.execCommand('selectAll', false, null);
    })()`,
    returnByValue: true
  });
  await sendCmd('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Backspace', code: 'Backspace', windowsVirtualKeyCode: 8 });
  await sendCmd('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Backspace', code: 'Backspace', windowsVirtualKeyCode: 8 });

  const afterClear = await sendCmd('Runtime.evaluate', {
    expression: `(() => { const el = document.querySelector('div[contenteditable="true"]'); return el ? el.innerText : ''; })()`,
    returnByValue: true
  });
  console.log('Text after clear:', afterClear?.result?.value);

  socket.close();
}

main().catch(console.error);
