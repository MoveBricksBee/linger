// Opt-in end-to-end diagnostic: creates one real desktop chat and sends one
// harmless image prompt through the same HTTP routes as the phone group sheet.
'use strict';
const fs = require('node:fs');
const path = require('node:path');
const assert = require('node:assert/strict');
const resume = process.argv.includes('--resume');
if (!process.argv.includes('--send') && !resume) {
  console.error('Use --send for one real image prompt, or --resume to inspect the last diagnostic without resending.');
  process.exit(2);
}
const settings = JSON.parse(fs.readFileSync(path.join(process.env.APPDATA, 'com.linger.app/settings.json'), 'utf8'));
const origin = 'http://127.0.0.1:' + settings.mobileSyncPort;
const api = async (route, body) => {
  const response = await fetch(origin + route + (route.includes('?') ? '&' : '?') +
    'k=' + encodeURIComponent(settings.mobileSyncToken), { signal: AbortSignal.timeout(60000),
    headers: { 'content-type': 'application/json' },
    ...(body === undefined ? {} : { method: 'POST', body: JSON.stringify(body) }) });
  const result = await response.json();
  assert.equal(response.ok, true, 'HTTP ' + response.status + ': ' + (result.error || 'request failed'));
  return result;
};
(async () => {
  const cwd = path.resolve(__dirname, '..').replaceAll('\\', '/');
  const image = { name: 'linger-image-check.png', mimeType: 'image/png',
    data: fs.readFileSync(path.join(__dirname, '../frontend/assets/linger-icon.png')).toString('base64') };
  const text = 'Linger 图文发送自检：请打开所附图片，用一句中文描述图片。只检查图片，不修改文件。直接给出最终答复，不调用 Linger 等待工具。';
  const marker = path.join(__dirname, '../.linger-recon/project-image-live-send.json');
  const created = resume ? JSON.parse(fs.readFileSync(marker, 'utf8')) : await api('/api/chatgpt/create', { cwd });
  if (!resume) assert.equal(created.ok, true);
  const sent = resume ? { ok: true, queued: created.queued }
    : await api('/api/reply', { sessionId: created.sessionId, text, images: [image], queue: true });
  assert.equal(sent.ok, true);
  if (!resume) fs.writeFileSync(marker,
    JSON.stringify({ sessionId: created.sessionId, queued: !!sent.queued, at: new Date().toISOString() }, null, 2));
  console.log(JSON.stringify({ sessionId: created.sessionId, accepted: true, queued: !!sent.queued }));
  for (let n = 0; n < 180; n++) {
    const frame = await api('/api/state?view=' + encodeURIComponent(created.sessionId));
    const session = frame.activeSession;
    const user = session?.messages?.find(message => message.role === 'user' && message.body?.includes(text));
    const answer = session?.messages?.find(message => message.role === 'assistant' && message.body?.trim());
    if (user) {
      assert.ok(user.body.includes(image.data), 'Full original image bytes are retained');
      if (answer) {
        const result = { ok: true, sessionId: created.sessionId,
          fullImageRetained: true, assistantReply: answer.body.slice(0, 300) };
        fs.writeFileSync(path.join(__dirname, '../.linger-recon/project-image-live-result.json'),
          JSON.stringify(result, null, 2));
        console.log(JSON.stringify(result));
        return;
      }
    }
    await new Promise(resolve => setTimeout(resolve, 1000));
  }
  throw Error('No assistant answer observed; diagnostic session retained for inspection');
})().catch(error => {
  console.error(String(error.message).replaceAll(settings.mobileSyncToken, '<redacted>'));
  process.exitCode = 1;
});
