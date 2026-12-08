// Read-only verification of the installed native build. No messages or resizing.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path'), crypto = require('node:crypto');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const output = path.resolve(__dirname, '../.linger-recon/desktop-live-follow/installed.json');
const source = fs.readFileSync(path.join(__dirname, '../frontend/assets/AppShell-BD2qs8dX.js'), 'utf8');
const hash = text => crypto.createHash('sha256').update(text).digest('hex');
(async () => {
  const bridgePort = Number(fs.readFileSync(path.join(process.env.USERPROFILE, '.cursor/linger-bridge.port'), 'utf8').trim());
  const browser = await puppeteer.connect({ browserURL: 'http://127.0.0.1:9336', defaultViewport: null });
  let client;
  try {
    let page, inventory;
    for (const candidate of await browser.pages()) {
      if (!/^http:\/\/tauri\.localhost\/(?:index.html)?$/.test(candidate.url())) continue;
      const info = await candidate.evaluate(async () => {
        const state = await window.__TAURI_INTERNALS__.invoke('get_state');
        const label = window.__TAURI_INTERNALS__.metadata.currentWindow.label;
        const native = await window.__TAURI_INTERNALS__.invoke('plugin:window|inner_size', { label });
        return { bridgePort: state.bridgePort, sessions: state.sessions.length,
          messages: state.sessions.reduce((n, row) => n + (row.messages?.length || 0), 0),
          width: innerWidth, height: innerHeight, dpr: devicePixelRatio, native,
          viewportFits: Math.abs(innerWidth*devicePixelRatio-native.width) <= 3 && Math.abs(innerHeight*devicePixelRatio-native.height) <= 3 };
      });
      if (info.bridgePort === bridgePort) { page = candidate; inventory = info; break; }
    }
    assert.ok(page, 'Find the intended native backend by bridgePort');
    await page.waitForSelector('.linger-ui-msgs');
    client = await page.createCDPSession();
    const scripts = [];
    client.on('Debugger.scriptParsed', script => { if (/\/assets\/AppShell-BD2qs8dX\.js(?:\?|$)/.test(script.url)) scripts.push(script); });
    await client.send('Debugger.enable');
    assert.equal(scripts.length, 1, 'Identify the AppShell actually executed by the native WebView');
    const { scriptSource } = await client.send('Debugger.getScriptSource', { scriptId: scripts[0].scriptId });
    const sourceHash = hash(source), loadedHash = hash(scriptSource);
    assert.equal(loadedHash, sourceHash, 'Running JavaScript matches the current repaired source exactly');
    assert.ok(scriptSource.includes('new ResizeObserver(scheduleFollow)') && scriptSource.includes('Sending starts a new reading intent'));
    assert.equal(inventory.viewportFits, true, 'Native viewport keeps its window dimensions');
    const report = { ok: true, checkedAt: new Date().toISOString(), inventory, sourceHash, loadedHash,
      loadedAsset: scripts[0].url, promptsSent: 0, nativeViewportChanged: false };
    fs.mkdirSync(path.dirname(output), { recursive: true });
    fs.writeFileSync(output, JSON.stringify(report, null, 2));
    console.log(JSON.stringify(report, null, 2));
  } finally {
    if (client) await client.detach().catch(() => {});
    await browser.disconnect();
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
