/**
 * grok-bot-cdp-probe.cjs
 *
 * Probe Grok Bot desktop via Chrome DevTools Protocol (CDP).
 * Requires Node >= 22 (global WebSocket). No npm deps.
 *
 * =============================================================================
 * Cold-start (PowerShell; use ";" not "&&")
 * =============================================================================
 * Grok Bot uses requestSingleInstanceLock: attaching --remote-debugging-port to
 * an already-running instance fails (second process exits immediately; 9333 never
 * listens). You must quit the running Bot, then start with CDP:
 *
 *   Get-Process -Name "Grok Bot" -ErrorAction SilentlyContinue | Stop-Process -Force
 *   Start-Sleep -Seconds 2
 *   $exe = "$env:LOCALAPPDATA\Programs\Grok Bot\Grok Bot.exe"
 *   Start-Process -FilePath $exe -ArgumentList "--remote-debugging-port=9333" -PassThru
 *
 * Wait until http://127.0.0.1:9333/json/list responds (~30s).
 *
 * IMPORTANT: On hosts where Grok Bot is also the local-exec bridge for agents,
 * Stop-Process drops remote shell connectivity. Prefer a detached restart script
 * or manual quit/relaunch by the user.
 *
 * =============================================================================
 * Usage
 * =============================================================================
 *   node tools/grok-bot-cdp-probe.cjs                 # list targets + DOM/globals
 *   node tools/grok-bot-cdp-probe.cjs --type-only     # insert "linger-cdp-probe" then clear (no submit)
 *   node tools/grok-bot-cdp-probe.cjs --send          # type + click send (LIVE agent; disruptive)
 *   node tools/grok-bot-cdp-probe.cjs --port 9333
 *
 * Send path (2026-09-24 probe on 0.58.0):
 *   1. Focus div.sand-prompt-field[contenteditable][role=textbox] (TipTap/ProseMirror)
 *   2. CDP Input.insertText
 *   3. When non-empty, button[type=submit][aria-label="发送消息"] appears OR form.sand-prompt-form onSubmit
 *   window.sendPrompt / createAgent / electronAPI are NOT exposed on the renderer.
 *   Full --send was NOT exercised against the live agent in the cold-start round;
 *   type-only proved the DOM path is reversible.
 */
'use strict';

const http = require('http');

const PORT = (() => {
  const i = process.argv.indexOf('--port');
  return i >= 0 ? Number(process.argv[i + 1]) : 9333;
})();
const DO_SEND = process.argv.includes('--send');
const TYPE_ONLY = process.argv.includes('--type-only') || DO_SEND;
const TEST_STRING = 'linger-cdp-probe';

function getJson(path) {
  return new Promise((resolve, reject) => {
    http
      .get(`http://127.0.0.1:${PORT}${path}`, (res) => {
        let d = '';
        res.on('data', (c) => (d += c));
        res.on('end', () => {
          try {
            resolve(JSON.parse(d));
          } catch (e) {
            reject(e);
          }
        });
      })
      .on('error', reject);
  });
}

function cdpSession(wsUrl) {
  return new Promise((resolve, reject) => {
    const WS = globalThis.WebSocket;
    if (!WS) return reject(new Error('No global WebSocket (need Node >= 22)'));
    const ws = new WS(wsUrl);
    let id = 0;
    const pending = new Map();
    ws.addEventListener('open', () => {
      resolve({
        ws,
        send(method, params = {}) {
          const msgId = ++id;
          return new Promise((res, rej) => {
            pending.set(msgId, { res, rej });
            ws.send(JSON.stringify({ id: msgId, method, params }));
          });
        },
        close() {
          ws.close();
        },
      });
    });
    ws.addEventListener('error', (e) => reject(e.error || e));
    ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(String(ev.data));
      if (msg.id && pending.has(msg.id)) {
        const { res, rej } = pending.get(msg.id);
        pending.delete(msg.id);
        if (msg.error) rej(new Error(JSON.stringify(msg.error)));
        else res(msg.result);
      }
    });
  });
}

async function evaluate(session, expression) {
  const r = await session.send('Runtime.evaluate', {
    expression,
    returnByValue: true,
    awaitPromise: true,
  });
  if (r.exceptionDetails) {
    return { error: r.exceptionDetails.text || JSON.stringify(r.exceptionDetails) };
  }
  return { value: r.result && r.result.value, type: r.result && r.result.type };
}

async function clearField(session) {
  await session.send('Input.dispatchKeyEvent', {
    type: 'keyDown',
    modifiers: 2,
    key: 'a',
    code: 'KeyA',
    windowsVirtualKeyCode: 65,
  });
  await session.send('Input.dispatchKeyEvent', {
    type: 'keyUp',
    modifiers: 2,
    key: 'a',
    code: 'KeyA',
    windowsVirtualKeyCode: 65,
  });
  await session.send('Input.dispatchKeyEvent', {
    type: 'keyDown',
    key: 'Backspace',
    code: 'Backspace',
    windowsVirtualKeyCode: 8,
  });
  await session.send('Input.dispatchKeyEvent', {
    type: 'keyUp',
    key: 'Backspace',
    code: 'Backspace',
    windowsVirtualKeyCode: 8,
  });
}

async function main() {
  console.log(`CDP probe port=${PORT} typeOnly=${TYPE_ONLY} send=${DO_SEND}`);
  let version;
  try {
    version = await getJson('/json/version');
  } catch (e) {
    console.error('CDP_DOWN', String(e.message || e));
    console.error('Cold-start Grok Bot with --remote-debugging-port=' + PORT);
    process.exit(2);
  }
  console.log('VERSION', JSON.stringify(version, null, 2));
  const list = await getJson('/json/list');
  console.log('TARGETS', list.length);
  for (const t of list) {
    console.log(`- type=${t.type} title=${JSON.stringify(t.title)} url=${t.url}`);
    console.log(`  id=${t.id}`);
    console.log(`  ws=${t.webSocketDebuggerUrl}`);
  }

  const pages = list.filter((t) => t.type === 'page' && t.webSocketDebuggerUrl);
  if (!pages.length) {
    console.log('No page targets');
    return;
  }

  const page = pages[0];
  const session = await cdpSession(page.webSocketDebuggerUrl);
  await session.send('Runtime.enable');

  const title = await evaluate(session, 'document.title');
  console.log('DOC_TITLE', title);

  const map = await evaluate(
    session,
    `(() => {
      const field = document.querySelector('.sand-prompt-field[contenteditable], [role="textbox"]');
      const form = document.querySelector('form.sand-prompt-form');
      const file = document.querySelector('input.sand-prompt-file-input, input[type=file]');
      function reactProps(el) {
        if (!el) return null;
        const pk = Object.keys(el).find((k) => k.startsWith('__reactProps'));
        if (!pk) return { hasProps: false };
        const p = el[pk];
        return {
          hasProps: true,
          keys: Object.keys(p || {}).slice(0, 40),
          fnKeys: Object.keys(p || {}).filter((k) => typeof p[k] === 'function').slice(0, 30),
        };
      }
      const dockBtns = [...document.querySelectorAll('.sand-chat-input-dock button, .sand-prompt-form button')].map((b) => ({
        aria: b.getAttribute('aria-label'),
        type: b.getAttribute('type'),
        disabled: !!b.disabled,
      }));
      const interesting = Object.getOwnPropertyNames(window)
        .filter((n) => /send|prompt|agent|compos|chat|submit|create|grok|ipc|electron|api/i.test(n))
        .sort();
      const probeTypes = {};
      for (const p of ['sendPrompt', 'createAgent', 'submitPrompt', 'sendMessage', 'openAgent', 'electronAPI', 'api', '__GROK__', '__APP__', 'require']) {
        try { probeTypes[p] = typeof window[p]; } catch (_) { probeTypes[p] = 'error'; }
      }
      return {
        field: field && {
          className: String(field.className || '').slice(0, 120),
          ariaLabel: field.getAttribute('aria-label'),
          ariaPlaceholder: field.getAttribute('aria-placeholder'),
          contentEditable: field.isContentEditable,
          textLen: (field.innerText || '').length,
        },
        formProps: reactProps(form),
        hasFileInput: !!file,
        dockBtns,
        probeTypes,
        interestingWindow: interesting.slice(0, 40),
        bodySample: (document.body && document.body.innerText || '').slice(0, 240),
      };
    })()`
  );
  console.log('COMPOSER_MAP', JSON.stringify(map, null, 2));

  if (TYPE_ONLY) {
    await evaluate(
      session,
      `(() => { const el = document.querySelector('.sand-prompt-field'); if (!el) return false; el.focus(); return true; })()`
    );
    await session.send('Input.insertText', { text: TEST_STRING });
    await new Promise((r) => setTimeout(r, 400));
    const afterType = await evaluate(
      session,
      `(() => {
        const el = document.querySelector('.sand-prompt-field');
        const send = document.querySelector('button[type=submit][aria-label="发送消息"], button[type=submit]');
        return {
          text: el ? el.innerText : null,
          sendVisible: !!(send && send.offsetParent !== null),
          sendDisabled: send ? !!send.disabled : null,
          sendAria: send ? send.getAttribute('aria-label') : null,
        };
      })()`
    );
    console.log('AFTER_TYPE', JSON.stringify(afterType, null, 2));

    if (DO_SEND) {
      console.log('SEND_LIVE: clicking submit — this delivers to the focused agent');
      const clicked = await evaluate(
        session,
        `(() => {
          const send = document.querySelector('button[type=submit][aria-label="发送消息"]') ||
            document.querySelector('form.sand-prompt-form button[type=submit]');
          if (!send) return { ok: false, reason: 'no-submit-button' };
          send.click();
          return { ok: true, aria: send.getAttribute('aria-label') };
        })()`
      );
      console.log('SEND_CLICK', JSON.stringify(clicked, null, 2));
    } else {
      await clearField(session);
      await new Promise((r) => setTimeout(r, 200));
      const cleared = await evaluate(
        session,
        `(document.querySelector('.sand-prompt-field') || {}).innerText`
      );
      console.log('CLEARED', JSON.stringify(cleared));
      console.log('SEND_NOT_REQUESTED (pass --send to click submit; disruptive to live agent)');
    }
  }

  session.close();
  console.log('DONE');
  const formFns = (map.value && map.value.formProps && map.value.formProps.fnKeys) || [];
  console.log(
    JSON.stringify(
      {
        summary: {
          cdpUp: true,
          pageTitle: title.value,
          composer: 'div.sand-prompt-field TipTap contenteditable',
          formOnSubmit: formFns.includes('onSubmit'),
          windowSendHelpers: false,
          typePathProven: TYPE_ONLY,
          submitPath:
            'button[type=submit][aria-label=发送消息] appears when field non-empty; or form.onSubmit / Enter',
          lingerWiring: 'sketch only until --send observed in UI/persistence',
        },
      },
      null,
      2
    )
  );
}

main().catch((e) => {
  console.error('FATAL', e);
  process.exit(1);
});
