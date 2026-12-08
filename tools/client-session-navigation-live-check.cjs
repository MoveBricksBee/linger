// Read the intended native backend and its executed source; never resize or send prompts.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path'), crypto = require('node:crypto');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const before = process.argv.includes('--before');
const output = path.resolve(__dirname, '../.linger-recon/client-session-history', before ? 'navigation-before.json' : 'navigation-installed.json');
const hash = text => crypto.createHash('sha256').update(text).digest('hex');
(async () => {
  const bridgePort = Number(fs.readFileSync(path.join(process.env.USERPROFILE, '.cursor/linger-bridge.port'), 'utf8').trim());
  const browser = await puppeteer.connect({browserURL:'http://127.0.0.1:9336', defaultViewport:null});
  let client;
  try {
    let page;
    for (const candidate of await browser.pages()) {
      if (!/^http:\/\/tauri\.localhost\/(?:index.html)?$/.test(candidate.url())) continue;
      const port = await candidate.evaluate(async () => (await window.__TAURI_INTERNALS__.invoke('get_state')).bridgePort);
      if (port === bridgePort) {page = candidate;break;}
    }
    assert.ok(page, 'Select the intended native instance by backend bridgePort');
    await page.waitForSelector('.linger-ui-sidebar');
    client = await page.createCDPSession();
    const scripts = [];
    client.on('Debugger.scriptParsed', script => {
      if (/\/assets\/AppShell-BD2qs8dX\.js(?:\?|$)/.test(script.url)) scripts.push(script);
    });
    await client.send('Debugger.enable');
    assert.equal(scripts.length, 1);
    const {scriptSource} = await client.send('Debugger.getScriptSource', {scriptId:scripts[0].scriptId});
    const source = fs.readFileSync(path.join(__dirname, '../frontend/assets/AppShell-BD2qs8dX.js'), 'utf8');
    const inventory = await page.evaluate(async () => {
      const state = await window.__TAURI_INTERNALS__.invoke('get_state');
      const label = window.__TAURI_INTERNALS__.metadata.currentWindow.label;
      const native = await window.__TAURI_INTERNALS__.invoke('plugin:window|inner_size', {label});
      const session = state.sessions.find(row => row.id === state.activeSessionId);
      const runtime = state.waitSnapshot?.sessionRuntimeStatuses?.[state.activeSessionId];
      const row = document.querySelector('.linger-ui-sidebar__item.active,.linger-ui-mini-avatar[aria-current="true"]');
      let head = row?.previousElementSibling;
      while (head && !head.classList.contains('linger-ui-sidebar__group-head')) head = head.previousElementSibling;
      return {bridgePort:state.bridgePort, sessions:state.sessions.length,
        messages:state.sessions.reduce((n, s) => n + (s.messages?.length || 0), 0),
        activeId:state.activeSessionId, workspace:session?.workspace, workspaceSource:session?.workspace_source || session?.workspaceSource,
        platform:session?.platform || session?.extra?.platform || session?.payload?.platform, runtime,
        engine:localStorage.getItem('linger:client-engine'),
        filter:localStorage.getItem('linger.sidebar.statusFilter.v1'),
        rowId:row?.dataset.sessionId, rowIsMini:row?.classList.contains('linger-ui-mini-avatar'), groupKey:head?.dataset.groupKey,
        viewportFits:Math.abs(innerWidth*devicePixelRatio-native.width)<=3 && Math.abs(innerHeight*devicePixelRatio-native.height)<=3};
    });
    const exactSourceMatch = hash(source) === hash(scriptSource);
    if (!before) {
      assert.equal(exactSourceMatch, true, 'Running AppShell exactly matches the repaired source');
      assert.ok(scriptSource.includes('lingerSidebarNavigationReady') && scriptSource.includes('lingerForceStatusFilter(filter)'));
      if (inventory.activeId && inventory.platform === inventory.engine) {
        assert.equal(inventory.rowId, inventory.activeId, 'Current conversation is present in the selected list');
        if (inventory.workspace && inventory.workspaceSource === 'authoritative' && !inventory.rowIsMini) {
          assert.equal(inventory.groupKey, inventory.workspace.trim().replace(/\\/g, '/').replace(/\/+$/, '').toLowerCase(), 'Current conversation appears under its project');
        }
      }
      if (inventory.rowId && inventory.runtime) {
        const expected = inventory.runtime.status === 'replying' ? 'replying'
          : inventory.runtime.status === 'waitingUser' ? inventory.runtime.idleOnline ? 'all' : 'waitingUser' : 'offline';
        assert.equal(inventory.filter, expected, 'Open conversation uses its current status list');
      }
      assert.equal(inventory.viewportFits, true, 'Native viewport keeps its window dimensions');
    }
    const report = {ok:true, checkedAt:new Date().toISOString(), before, exactSourceMatch,
      loadedHash:hash(scriptSource), sourceHash:hash(source), inventory, promptsSent:0, nativeViewportChanged:false};
    fs.mkdirSync(path.dirname(output), {recursive:true});
    fs.writeFileSync(output, JSON.stringify(report, null, 2));
    console.log(JSON.stringify(report));
  } finally {
    if (client) await client.detach().catch(() => {});
    await browser.disconnect();
  }
})().catch(error => {console.error(error);process.exitCode = 1;});
