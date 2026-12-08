// Read-only project ownership check for the running desktop and phone state.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));

(async () => {
  const settings = JSON.parse(fs.readFileSync(path.join(process.env.APPDATA, 'com.linger.app/settings.json'), 'utf8'));
  const origin = 'http://127.0.0.1:' + settings.mobileSyncPort;
  const state = await (await fetch(origin + '/api/state?k=' + encodeURIComponent(settings.mobileSyncToken), {
    signal: AbortSignal.timeout(30000)
  })).json();
  const browser = await puppeteer.connect({ browserURL: 'http://127.0.0.1:9336', defaultViewport: null });
  try {
    const page = (await browser.pages()).find(page => /^(http:\/\/tauri\.localhost|tauri:\/\/localhost)\/$/.test(page.url()));
    assert.ok(page, 'Main Linger WebView exists');
    const desktop = await page.evaluate(() => window.__TAURI_INTERNALS__.invoke('linger_list_session_workspaces'));
    const summaries = {};
    for (const engine of ['chatgpt', 'kiro', 'antigravity']) {
      const rows = state.sessions.filter(row => row.platform === engine);
      const waiting = rows.filter(row => state.waitSnapshot?.sessionQueueCounts?.[row.id] > 0);
      let grouped = 0;
      for (const row of waiting) {
        const pc = desktop.find(entry => entry.id === row.id);
        if (row.workspaceSource === 'authoritative' && row.workspace) {
          assert.ok(pc, 'Every grouped phone wait exists in desktop workspace state');
          assert.equal(pc.workspaceSource, 'authoritative');
          assert.equal(pc.workspace, row.workspace, 'Desktop and phone use the same project');
          grouped++;
        }
      }
      summaries[engine] = { sessions: rows.length, waiting: waiting.length, grouped, unknown: waiting.length - grouped };
    }
    if (process.argv[2]) {
      assert.ok(fs.readFileSync(process.argv[2]).includes(Buffer.from('first-frame project session=')), 'Executable contains the first-frame ownership fix');
    }
    console.log(JSON.stringify({ ok: true, ...summaries, promptsSent: 0, preferencesChanged: false }));
  } finally { browser.disconnect(); }
})().catch(error => { console.error(error.message); process.exitCode = 1; });
