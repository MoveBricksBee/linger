// Exercise completion and expanded history in the shipped UI, with isolated IPC.
'use strict';
const assert = require('node:assert/strict'), fs = require('node:fs'), path = require('node:path');
const puppeteer = require(process.env.LINGER_PUPPETEER_PATH || path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const fixture = fs.readFileSync(path.join(__dirname, 'desktop-input-smoke.cjs'), 'utf8');
const { server } = new Function('require', '__dirname', fixture.slice(0, fixture.indexOf('(async()=>{')) + '\nreturn {server};')(require, __dirname);
const measure = process.argv.includes('--measure');
const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
if (!measure) {
  const source = fs.readFileSync(path.join(__dirname, '../frontend/assets/AppShell-BD2qs8dX.js'), 'utf8');
  const functions = source.slice(source.indexOf('function lingerCachedMessageHtml('), source.indexOf('function vl('));
  let renders = 0;
  const render = body => { renders++; return body; };
  const { cached, memo } = new Function('lingerMessageHtmlCache', 'tl', 'dl', functions + '\nreturn {cached:lingerCachedMessageHtml,memo:lingerMessageHtmlMemo};')(new Map(), render, render);
  const before = 'a'.repeat(4096), after = 'aZ' + before.slice(2);
  assert.equal(cached(false, { id: 'exact-edit', body: before }), before);
  assert.equal(cached(false, { id: 'exact-edit', body: after }), after, 'Equal-length edits between old hash samples invalidate the cross-mount cache');
  const bubble = memo(), large = 'x'.repeat(1500051), count = renders;
  bubble(false, { id: 'large-unit', body: large });
  bubble(false, { id: 'large-unit', body: large, pinned: true });
  assert.equal(renders - count, 1, 'Replacing message metadata does not reparse a large mounted reply');
  assert.equal(bubble(false, { id: 'large-unit', body: '' }), '', 'Clearing a message invalidates the mounted render');
}
(async () => {
  let browser;
  try {
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    browser = await puppeteer.launch({ executablePath: process.env.CHROME_PATH || 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless: true, args: ['--no-first-run', '--disable-gpu'] });
    const page = await browser.newPage(), errors = [];
    page.on('pageerror', e => errors.push(e.message));
    await page.setViewport({ width: 1280, height: 820 });
    await page.goto('http://127.0.0.1:' + server.address().port, { waitUntil: 'networkidle2' });
    await page.waitForSelector('[data-linger-message-id="history-79"]');
    await page.evaluate(() => {
      for (const row of __responses.get_state.sessions[0].messages) row.body = row.body.repeat(6);
      __emitState();
    });
    await page.$eval('.linger-chat-history__options', el => el.open = true);
    await page.$eval('.linger-chat-history__all', el => el.click());
    await page.waitForFunction(() => document.querySelectorAll('.linger-ui-msgs [data-linger-message-id]').length === 80);
    await pause(300);
    async function update(kind) {
      return page.evaluate(async kind => {
        __inputStats.markdown = 0;
        const started = performance.now(), state = __responses.get_state;
        if (kind === 'complete') state.sessions[0].messages.push({ id: 'complete', role: 'assistant', ts: Date.now(), body: 'Completed reply **visible**.' });
        if (kind === 'rename') state.sessions[0].title = 'Renamed after completion';
        if (kind === 'status') state.waitSnapshot.sessionRuntimeStatuses['input-a'] = { status: 'replying' };
        if (kind === 'large') state.sessions[0].messages.push({ id: 'large', role: 'assistant', ts: Date.now(), body: 'LARGE ' + 'x'.repeat(1500050) });
        if (kind === 'afterLarge') state.sessions[0].messages.push({ id: 'after-large', role: 'assistant', ts: Date.now(), body: 'Reply after a large message.' });
        if (kind === 'edit') {
          const row = state.sessions[0].messages[1];
          // Equal-length edit between sampled fingerprint positions.
          const at = row.body.indexOf('ordinary');
          row.body = row.body.slice(0, at) + 'Z' + row.body.slice(at + 1);
        }
        __emitState();
        await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
        return { kind, markdownRenders: __inputStats.markdown, elapsedMs: Math.round(performance.now() - started) };
      }, kind);
    }
    const results = [];
    for (const kind of ['complete', 'rename', 'status', 'edit', 'large', 'afterLarge']) {
      results.push(await update(kind)); await pause(100);
      if (!measure && kind === 'edit') assert.ok(await page.$eval('[data-linger-message-id="history-1"]', el => el.textContent.includes('Zrdinary')), 'Equal-length edits outside the old fingerprint samples are visible');
    }
    assert.ok(await page.$('[data-linger-message-id="complete"]'));
    if (!measure) {
      assert.ok(results[0].markdownRenders <= 1, 'Completion renders only the newly appended reply');
      assert.equal(results[1].markdownRenders, 0, 'Renaming does not reparse expanded history');
      assert.equal(results[2].markdownRenders, 0, 'Runtime status does not reparse history');
      assert.ok(results[3].markdownRenders <= 1, 'An edit reparses at most one message');
      assert.equal(results[4].markdownRenders, 1, 'A large reply renders once');
      assert.equal(results[5].markdownRenders, 1, 'Next completion reuses the mounted large reply');
      assert.ok(await page.$eval('[data-linger-message-id="large"]', el => el.textContent.length > 1500000), 'Large replies keep their complete content');
    }
    assert.deepEqual(errors, []);
    const report = { ok: true, expandedMessages: 80, results, isolated: true };
    const outIndex = process.argv.indexOf('--output');
    if (outIndex >= 0) {
      const output = path.resolve(process.argv[outIndex + 1]);
      fs.mkdirSync(path.dirname(output), { recursive: true });
      fs.writeFileSync(output, JSON.stringify(report, null, 2));
    }
    console.log(JSON.stringify(report));
  } finally {
    if (browser) await browser.close(); server.close(); server.closeAllConnections();
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
