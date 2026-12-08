// Observe the next real final-answer wait without submitting any prompt.
'use strict';
const fs = require('node:fs');
const path = require('node:path');
const [title, expectedWorkspace, output] = process.argv.slice(2);
if (!title || !expectedWorkspace || !output) throw Error('Expected title, workspace and output path');
const settings = JSON.parse(fs.readFileSync(path.join(process.env.APPDATA, 'com.linger.app/settings.json'), 'utf8'));
const url = 'http://127.0.0.1:' + settings.mobileSyncPort + '/api/state?k=' + encodeURIComponent(settings.mobileSyncToken);
const normalized = value => String(value || '').replace(/\\/g, '/').replace(/\/+$/, '').toLowerCase();
(async () => {
  const start = Date.now();
  while (Date.now() - start < 600000) {
    try {
      const state = await (await fetch(url, { signal: AbortSignal.timeout(3000) })).json();
      const session = state.sessions.find(s => s.title === title && state.waitSnapshot?.sessionQueueCounts?.[s.id] > 0);
      if (session) {
        const result = { ok: session.workspaceSource === 'authoritative' && normalized(session.workspace) === normalized(expectedWorkspace),
          sessionId: session.id, workspace: session.workspace, source: session.workspaceSource,
          firstObservedWaitingFrame: true, observedAt: new Date().toISOString(), promptsSent: 0 };
        fs.writeFileSync(output, JSON.stringify(result, null, 2));
        process.exitCode = result.ok ? 0 : 1;
        return;
      }
    } catch { /* The desktop may be switching to the new executable. */ }
    await new Promise(resolve => setTimeout(resolve, 100));
  }
  fs.writeFileSync(output, JSON.stringify({ ok: false, reason: 'No matching live wait within ten minutes', promptsSent: 0 }));
  process.exitCode = 1;
})().catch(error => { fs.writeFileSync(output, JSON.stringify({ ok: false, reason: error.message })); process.exitCode = 1; });
