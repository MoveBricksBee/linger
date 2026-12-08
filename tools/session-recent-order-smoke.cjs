// Recent-message ordering on the shipped phone assets; no real sessions or prompts.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const root = path.resolve(__dirname, '../src-tauri/src/mobile/web');
const shared = path.resolve(__dirname, '../frontend/assets');
const statuses = {}, streams = new Set();
const sessions = ['waitingUser', 'replying', 'offline'].flatMap((status, kind) => [10, 90, 40].map(ts => {
  const id = status + '-' + ts;
  statuses[id] = { status, label: status };
  return { id, platform: 'cursor', title: 'Order fixture ' + id, workspace: 'C:/fixture/order',
    workspace_source: 'authoritative', lastTs: ts + kind, messageCount: 1, lastRole: 'assistant', lastPreview: 'Order fixture' };
}));
Object.assign(sessions[0], {projectWorkspace: sessions[0].workspace, workspace: 'C:/fixture/data/workflow-runs/workspace-1/repair'});
const frame = () => ({ sessions, bridgeConnected: true,
  waitSnapshot: { queueLength: 0, sessionQueueCounts: {}, sessionFronts: {}, sessionRuntimeStatuses: statuses },
  composerLive: {}, busyAuto: { sessions: {}, sent: {}, pending: [], draftSessionIds: [] }, ts: Date.now() });
const push = () => { for (const res of streams) res.write('event: state\ndata: ' + JSON.stringify(frame()) + '\n\n'); };
const server = http.createServer((req, res) => {
  const route = new URL(req.url, 'http://localhost').pathname;
  const json = value => { res.setHeader('content-type', 'application/json'); res.end(JSON.stringify(value)); };
  if (route === '/api/events') {
    res.writeHead(200, { 'content-type': 'text/event-stream' });
    streams.add(res); res.on('close', () => streams.delete(res)); return push();
  }
  if (route === '/api/state') return json(frame());
  if (route === '/api/connection') return json({ ok: true, userId: 'sort-fixture', workspaceId: 'sort-order', generation: 1, capabilities: ['workspace-guard-v1'] });
  if (route.startsWith('/api/')) return json({ ok: true, commands: [], models: [], steps: [], order: [] });
  const asset = route.startsWith('/format-assets/') ? path.join(shared, path.basename(route))
    : route === '/artifacts.js' || route === '/artifacts.css' ? path.join(shared, 'linger-' + route.slice(1))
      : path.join(root, route === '/' ? 'index.html' : route.slice(1));
  if ((!asset.startsWith(root + path.sep) && !asset.startsWith(shared + path.sep)) || !fs.existsSync(asset)) {
    res.statusCode = 404; return res.end();
  }
  res.setHeader('content-type', asset.endsWith('.js') ? 'text/javascript' : asset.endsWith('.css') ? 'text/css' : 'text/html');
  res.end(fs.readFileSync(asset));
});
(async () => {
  let browser;
  const errors = [];
  try {
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
      windowsHide: true, headless: true, args: ['--no-first-run', '--disable-gpu'] });
    for (const width of [390, 320]) {
      const page = await browser.newPage();
      page.setDefaultTimeout(8000);
      page.on('pageerror', error => errors.push(error.message));
      await page.setViewport({ width, height: 844, isMobile: true, hasTouch: true });
      await page.evaluateOnNewDocument(() => {
        const scope = JSON.stringify([location.origin, 'sort-fixture', 'sort-order']);
        for (const prefix of ['', 'linger.partition.' + scope + '.']) localStorage.setItem(prefix + 'linger.mobile.clientEngine.v1', 'cursor');
      });
      await page.goto('http://127.0.0.1:' + server.address().port + '/#k=mock', { waitUntil: 'domcontentloaded' });
      const expectRows = expected => page.waitForFunction(expected => JSON.stringify(
        [...document.querySelectorAll('.session-item')].map(row => row.dataset.sessionId)) === JSON.stringify(expected), {}, expected).catch(async error => {
          console.error({ width, expected, actual: await page.$$eval('.session-item', rows => rows.map(row => row.dataset.sessionId)),
            groups: await page.$$eval('.group-head', rows => rows.map(row => row.textContent)), errors });
          throw error;
        });
      const all = [90, 40, 10].flatMap(ts => ['offline', 'replying', 'waitingUser'].map(status => status + '-' + ts));
      const promoted = ['waitingUser-10', ...all.filter(id => id !== 'waitingUser-10')];
      // Restore the same fixture between widths.
      sessions.find(row => row.id === 'waitingUser-10').lastTs = 10;
      statuses['waitingUser-10'].status = 'waitingUser'; push();
      await expectRows(all);
      assert.deepEqual(await page.$$eval('.group-head', heads => heads.map(head => head.dataset.groupKey)), ['c:/fixture/order']);
      for (const status of ['waitingUser', 'replying', 'offline']) {
        await page.$eval('#status-filter [data-status="' + status + '"]', el => el.click());
        await expectRows([90, 40, 10].map(ts => status + '-' + ts));
        await page.$eval('#status-filter [data-status="all"]', el => el.click()); await expectRows(all);
      }
      // State changes do not promote rows; timestamps do.
      sessions.reverse(); statuses['waitingUser-10'].status = 'replying'; push();
      await expectRows(all);
      sessions.find(row => row.id === 'waitingUser-10').lastTs = 1000; push();
      await expectRows(promoted);
      await page.$eval('#search', el => { el.value = 'Order fixture'; el.dispatchEvent(new Event('input', { bubbles: true })); });
      await expectRows(promoted);
      const rules = await page.evaluate(() => {
        const list = [
          { id: 'old', workspace: 'C:/old', lastTs: 1 },
          { id: 'new', workspace: 'C:/new', lastTs: 99 },
        ];
        const states = { old: { status: 'waitingUser' }, new: { status: 'offline' } };
        const grouped = lingerMobileBuildGroups(list, states, [], false);
        const merged = lingerMobileMergeShellGroups(grouped, ['C:/empty'], []);
        const projectless = lingerMobileBuildGroups([...list,
          {id:'text', workspace:'C:/fixture/data/workflow-text', projectWorkspace:''},
          {id:'legacy', workspace:null}], {}, [], false);
        const pins = [{ id: 'pin-old', pinned: true, lastTs: 1 }, { id: 'new', lastTs: 99 },
          { id: 'pin-new', pinned: true, lastTs: 2 }, { id: 'old', lastTs: 2 }];
        return { groups: grouped.map(g => g.key), shells: merged.map(g => g.key),
          projectless: Object.fromEntries(projectless.map(group => [group.key, group.sessions.map(row => row.id)])),
          flat: lingerMobileBuildGroups(pins, {}, [], true)[0].sessions.map(s => s.id),
          bot: lingerMobileBuildGrokBotAgentGroups(pins, [], [], false, {})[0].sessions.map(s => s.id),
          input: pins.map(s => s.id) };
      });
      assert.deepEqual(rules.groups, ['c:/new', 'c:/old'], 'Waiting projects cannot outrank newer projects');
      assert.deepEqual(rules.shells, ['c:/new', 'c:/old', 'c:/empty']);
      assert.deepEqual(rules.projectless, {'c:/old':['old'], 'c:/new':['new','legacy'], '__ungrouped__':['text']});
      assert.deepEqual(rules.flat, ['pin-new', 'pin-old', 'new', 'old']);
      assert.deepEqual(rules.bot, rules.flat);
      assert.deepEqual(rules.input, ['pin-old', 'new', 'pin-new', 'old'], 'Do not mutate snapshots');
      await page.close();
    }
    assert.deepEqual(errors, []);
    console.log('Phone recent order passed at 390/320px: all statuses and filters, live messages, search, waiting groups, empty groups, pins, Grok Bot, immutable snapshots.');
  } finally {
    if (browser) await browser.close();
    for (const res of streams) res.end();
    server.closeAllConnections(); await new Promise(resolve => server.close(resolve));
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
