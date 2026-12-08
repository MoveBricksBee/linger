// Opt-in real submission with content-free native input/submit timing.
'use strict';
const fs = require('node:fs');
const path = require('node:path');
const assert = require('node:assert/strict');
const { evaluate } = require('./chatgpt-desktop-probe.cjs');
if (!process.argv.includes('--send-probe')) throw Error('Use --send-probe to submit the isolated timing prompt');
const settings = JSON.parse(fs.readFileSync(path.join(process.env.APPDATA, 'com.linger.app/settings.json'), 'utf8'));
const origin = 'http://127.0.0.1:' + settings.mobileSyncPort;
const api = async (route, body) => {
  const response = await fetch(origin + route + '?k=' + encodeURIComponent(settings.mobileSyncToken), {
    method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body),
    signal: AbortSignal.timeout(60000),
  });
  const value = await response.json();
  if (!response.ok || !value.ok) throw Error(value.error || 'HTTP ' + response.status);
  return value;
};
(async () => {
  const reuseIndex = process.argv.indexOf('--session');
  const { sessionId } = reuseIndex >= 0 ? { sessionId: process.argv[reuseIndex + 1] }
    : await api('/api/chatgpt/create', { cwd: path.resolve(__dirname, '..') });
  const nativeBefore = await evaluate(`(() => {
    window.__lingerSendLatency?.remove();
    const events = [];
    const record = event => {
      if (event.type === 'input' && event.target.closest?.('[data-codex-composer]')) events.push({ kind: 'input', at: Date.now() });
      if (event.type !== 'click') return;
      const node = event.target.closest?.('button');
      const label = node?.getAttribute('aria-label') || node?.getAttribute('title') || node?.textContent || '';
      if (/发送|send/i.test(label) && !/停止|stop/i.test(label)) events.push({ kind: 'submit', at: Date.now() });
    };
    document.addEventListener('input', record, true);
    document.addEventListener('click', record, true);
    window.__lingerSendLatency = { events, remove() {
      document.removeEventListener('input', record, true);
      document.removeEventListener('click', record, true);
      delete window.__lingerSendLatency;
    } };
    return { hidden: document.hidden, focused: document.hasFocus() };
  })()`);
  const started = Date.now();
  const result = await api('/api/reply', { sessionId, text: 'Linger 发送耗时探针 ' + started + '：只回复 OK，不调用工具。' });
  const ended = Date.now();
  assert.equal(!!result.queued, false);
  const events = await evaluate('window.__lingerSendLatency.events');
  const input = events.find(event => event.kind === 'input');
  const submit = events.find(event => event.kind === 'submit');
  assert.ok(input && submit, 'The exact native composer input and submit were observed');
  const summary = { apiReplyMs: ended - started, beforeInputMs: input.at - started,
    inputToSubmitMs: submit.at - input.at, afterSubmitMs: ended - submit.at, promptsSent: 1, sessionId,
    nativeBefore, nativeAfter: await evaluate('({hidden:document.hidden,focused:document.hasFocus()})') };
  const index = process.argv.indexOf('--output');
  if (index >= 0) fs.writeFileSync(path.resolve(process.argv[index + 1]), JSON.stringify(summary, null, 2));
  console.log(JSON.stringify(summary));
})().catch(error => { console.error(error.message); process.exitCode = 1; }).finally(async () => {
  await evaluate('window.__lingerSendLatency?.remove()').catch(() => {});
});
