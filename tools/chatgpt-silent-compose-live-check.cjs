// Read the running backend through the shipped creation dialog in an isolated
// browser. Never create a conversation, change real preferences or send a turn.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path'), os = require('node:os'), http = require('node:http');
const puppeteer = require(process.env.LINGER_PUPPETEER_MODULE ||
  path.join(os.tmpdir(), 'linger-mobile-probe/node_modules/puppeteer-core'));
const dataDir = process.env.LINGER_DATA_DIR || path.join(
  process.platform === 'darwin' ? path.join(os.homedir(), 'Library/Application Support') : process.env.APPDATA,
  'com.linger.app');
const settings = JSON.parse(fs.readFileSync(path.join(dataDir, 'settings.json'), 'utf8'));
const assets = path.resolve(__dirname, '../frontend/assets');
const allowed = ['linger-compose.js', 'linger-compose.css', 'linger-interactions.js', 'linger-interactions.css'];
const server = http.createServer((req, res) => {
  const name = new URL(req.url, 'http://fixture').pathname.slice(1);
  if (allowed.includes(name)) {
    res.setHeader('content-type', name.endsWith('.js') ? 'text/javascript' : 'text/css');
    return res.end(fs.readFileSync(path.join(assets, name)));
  }
  res.setHeader('content-type', 'text/html; charset=utf-8');
  res.end('<!doctype html><meta charset="utf-8"><link rel="stylesheet" href="/linger-compose.css">' +
    '<link rel="stylesheet" href="/linger-interactions.css"><body>' +
    '<script src="/linger-interactions.js"></script><script src="/linger-compose.js"></script></body>');
});

(async () => {
  let browser;
  const reads = [], mutations = [], errors = [];
  try {
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    browser = await puppeteer.launch({ headless: true, executablePath: process.env.LINGER_BROWSER_EXECUTABLE ||
      (process.platform === 'darwin' ? '/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge' :
        'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe') });
    const page = await browser.newPage();
    page.setDefaultTimeout(25000);
    page.on('pageerror', error => errors.push(error.message));
    await page.exposeFunction('readLingerCatalog', async transport => {
      assert.ok(['desktop', 'silent'].includes(transport));
      const response = await fetch('http://127.0.0.1:' + settings.mobileSyncPort +
        '/api/chatgpt/models?transport=' + transport + '&k=' + encodeURIComponent(settings.mobileSyncToken),
        { signal: AbortSignal.timeout(20000) });
      const catalog = await response.json();
      assert.ok(response.ok && catalog.ok, catalog.error || 'Catalog unavailable');
      reads.push({ transport, source: catalog.source, models: catalog.models.length });
      return catalog;
    });
    await page.exposeFunction('rejectMutation', command => { mutations.push(command); throw Error('Mutation blocked'); });
    await page.goto('http://127.0.0.1:' + server.address().port);
    await page.evaluate(cwd => {
      window.__catalogs = {};
      window.__TAURI_INTERNALS__ = { invoke: async (command, args = {}) => {
        if (command === 'get_recent_workspaces') return [cwd];
        if (command === 'linger_workspace_branches') return {};
        if (command === 'linger_compose_catalog') {
          const result = await window.readLingerCatalog(args.transport);
          window.__catalogs[args.transport] = result;
          return result;
        }
        return window.rejectMutation(command);
      } };
      window.lingerOpenChatgptCompose({ paths: [cwd], preferred: cwd, transport: 'desktop' });
    }, path.resolve(__dirname, '..'));
    await page.waitForFunction(() => window.__catalogs.desktop &&
      !document.querySelector('.linger-compose .linger-btn-pri').disabled);
    await page.$eval('[data-chatgpt-transport="silent"]', button => button.click());
    await page.waitForFunction(() => window.__catalogs.silent &&
      !document.querySelector('.linger-compose .linger-btn-pri').disabled);
    await page.$eval('.linger-compose__select[aria-label="模型"]', button => button.click());
    const catalog = await page.evaluate(() => window.__catalogs.silent);
    assert.equal(catalog.source, 'native');
    assert.equal(catalog.applied, false);
    assert.ok(catalog.models.length > 0);
    const ids = await page.$$eval('[data-model]', rows => rows.map(row => row.dataset.model));
    assert.deepEqual(ids, catalog.models.map(row => row.id));
    await page.$eval('[data-model]', button => button.click());
    const selected = catalog.models.find(row => row.id === ids[0]);
    assert.deepEqual(await page.$$eval('[data-effort]', rows => rows.map(row => row.dataset.effort)),
      selected.efforts.map(row => row.id));
    const tiers = selected.params.find(row => row.id === 'serviceTier')?.values || [];
    assert.deepEqual(await page.$$eval('[data-param-id="serviceTier"]', rows => rows.map(row => row.dataset.value)),
      tiers.map(row => row.value));
    assert.deepEqual(mutations, []);
    assert.deepEqual(errors, []);
    console.log(JSON.stringify({ ok: true, reads, renderedModels: ids.length, efforts: selected.efforts.length,
      speeds: tiers.length, conversationsCreated: 0, promptsSent: 0 }));
  } finally {
    if (browser) await browser.close();
    server.close();
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
