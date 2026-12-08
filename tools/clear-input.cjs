const { getDevToolsPort } = require('./antigravity-probe.cjs');

async function main() {
  const port = getDevToolsPort();
  const res = await fetch(`http://127.0.0.1:${port}/json/list`);
  const targets = await res.json();
  const target = targets.find(t => t.type === 'page');
  const socket = new WebSocket(target.webSocketDebuggerUrl);

  await new Promise((resolve) => socket.addEventListener('open', resolve));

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

  // Focus
  await sendCmd('Runtime.evaluate', {
    expression: `(() => { const el = document.querySelector('div[contenteditable="true"]'); if (el) el.focus(); return !!el; })()`,
    returnByValue: true
  });

  // Ctrl+A
  await sendCmd('Input.dispatchKeyEvent', {
    type: 'keyDown',
    modifiers: 2, // Ctrl
    key: 'a',
    code: 'KeyA',
    windowsVirtualKeyCode: 65
  });
  await sendCmd('Input.dispatchKeyEvent', {
    type: 'keyUp',
    modifiers: 2,
    key: 'a',
    code: 'KeyA',
    windowsVirtualKeyCode: 65
  });

  // Backspace
  await sendCmd('Input.dispatchKeyEvent', {
    type: 'keyDown',
    key: 'Backspace',
    code: 'Backspace',
    windowsVirtualKeyCode: 8
  });
  await sendCmd('Input.dispatchKeyEvent', {
    type: 'keyUp',
    key: 'Backspace',
    code: 'Backspace',
    windowsVirtualKeyCode: 8
  });

  const check = await sendCmd('Runtime.evaluate', {
    expression: `(() => { const el = document.querySelector('div[contenteditable="true"]'); return el ? el.innerText : ''; })()`,
    returnByValue: true
  });
  console.log('Text after clear all:', JSON.stringify(check?.result?.value));

  socket.close();
}

main().catch(console.error);
