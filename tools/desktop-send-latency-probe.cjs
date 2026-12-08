// Reversible, content-free timing probe. Does not submit chat messages.
'use strict';
const fs = require('node:fs');
const path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));

(async () => {
  const mode = process.argv[2] || 'report';
  const port = process.env.LINGER_CDP_PORT || '9465';
  const browser = await puppeteer.connect({ browserURL: 'http://127.0.0.1:' + port, defaultViewport: null });
  try {
    const page = (await browser.pages()).find(p => /^http:\/\/tauri\.localhost\/(?:index.html)?$/.test(p.url()));
    if (!page) throw Error('Linger main WebView is unavailable');
    const result = await page.evaluate(async mode => {
      const key = '__lingerDesktopSendTiming';
      if (mode === 'remove') {
        window[key]?.remove();
        return { removed: true };
      }
      if (mode === 'install') {
        window[key]?.remove();
        const events = [];
        const add = (kind, detail = {}) => {
          events.push({ at: Date.now(), kind, ...detail });
          if (events.length > 600) events.splice(0, events.length - 600);
        };
        const original = window.__TAURI_INTERNALS__.invoke;
        const wrapper = async function (cmd, args, options) {
          const tracked = /^(submit_reply(?:_payload)?|get_state|set_active_session)$/.test(cmd);
          const started = performance.now();
          if (tracked) add('invoke-start', { cmd, sessionId: args?.sessionId || args?.id });
          try {
            const value = await original.call(this, cmd, args, options);
            if (tracked) add('invoke-end', { cmd, ms: Math.round(performance.now() - started), accepted: typeof value === 'boolean' ? value : undefined });
            return value;
          } catch (error) {
            if (tracked) add('invoke-error', { cmd, ms: Math.round(performance.now() - started) });
            throw error;
          }
        };
        window.__TAURI_INTERNALS__.invoke = wrapper;
        const onInput = event => {
          const target = event.target instanceof Element ? event.target : null;
          if (!target?.closest('.linger-ui-composer')) return;
          if (event.type === 'keydown' && event.key !== 'Enter') return;
          if (event.type === 'click' && !target.closest('button')) return;
          add(event.type, { key: event.type === 'keydown' ? event.key : undefined });
        };
        document.addEventListener('click', onInput, true);
        document.addEventListener('keydown', onInput, true);
        const observer = new PerformanceObserver(list => {
          for (const entry of list.getEntries()) add('longtask', { ms: Math.round(entry.duration), startedAt: Math.round(performance.timeOrigin + entry.startTime) });
        });
        observer.observe({ type: 'longtask', buffered: false });
        window[key] = {
          events,
          remove() {
            if (window.__TAURI_INTERNALS__.invoke === wrapper) window.__TAURI_INTERNALS__.invoke = original;
            document.removeEventListener('click', onInput, true);
            document.removeEventListener('keydown', onInput, true);
            observer.disconnect();
            delete window[key];
          }
        };
        add('installed');
        return { installed: true, capturesMessageContent: false, sendsMessages: false };
      }
      if (mode === 'baseline') {
        const timings = [];
        let stats;
        for (const cmd of ['get_launch_color_theme', 'get_local_settings', 'get_state']) {
          const start = performance.now();
          const value = await window.__TAURI_INTERNALS__.invoke(cmd);
          const elapsed = Math.round(performance.now() - start);
          if (cmd === 'get_state') {
            const sessions = value.sessions || [];
            stats = { sessions: sessions.length, messages: 0, bodyChars: 0 };
            for (const session of sessions) for (const message of session.messages || []) {
              stats.messages++;
              stats.bodyChars += (message.body || '').length;
            }
          }
          timings.push({ cmd, ms: elapsed });
        }
        return { timings, stats };
      }
      if (mode !== 'report') throw Error('Use install, report, baseline, or remove');
      return { installed: !!window[key], events: window[key]?.events || [] };
    }, mode);
    const output = JSON.stringify(result, null, 2);
    if (process.argv[3]) fs.writeFileSync(path.resolve(process.argv[3]), output + '\n');
    console.log(output);
  } finally {
    browser.disconnect();
  }
})().catch(error => { console.error(error.message); process.exitCode = 1; });
