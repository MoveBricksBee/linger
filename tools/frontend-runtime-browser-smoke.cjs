#!/usr/bin/env node
'use strict';

// Uses the same optional Puppeteer installation as the existing desktop probes.
// For other machines set LINGER_PUPPETEER_MODULE and LINGER_BROWSER_EXECUTABLE.
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const assert = require('node:assert/strict');
const puppeteer = require(process.env.LINGER_PUPPETEER_MODULE || path.join(process.env.TEMP || require('node:os').tmpdir(), 'linger-mobile-probe/node_modules/puppeteer-core'));
const root = path.resolve(__dirname, '../frontend');
const server = http.createServer((req, res) => {
  const pathname = decodeURIComponent(new URL(req.url, 'http://localhost').pathname);
  if (pathname === '/') {
    res.setHeader('content-type', 'text/html');
    return res.end('<!doctype html><html><head></head><body><div id="editor" style="width:800px;height:400px"></div></body></html>');
  }
  const file = path.resolve(root, '.' + pathname);
  if (!file.startsWith(root + path.sep) || !fs.existsSync(file) || !fs.statSync(file).isFile()) {
    res.writeHead(404); return res.end();
  }
  res.setHeader('content-type', file.endsWith('.css') ? 'text/css' : 'text/javascript');
  res.end(fs.readFileSync(file));
});

(async () => {
  const executablePath = process.env.LINGER_BROWSER_EXECUTABLE || [
    'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
    'C:/Program Files/Google/Chrome/Application/chrome.exe',
    '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
    '/usr/bin/google-chrome', '/usr/bin/chromium',
  ].find(file => fs.existsSync(file));
  assert.ok(executablePath, 'Set LINGER_BROWSER_EXECUTABLE to a Chromium browser');
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const browser = await puppeteer.launch({ executablePath, headless: true });
  try {
    const page = await browser.newPage();
    page.setDefaultTimeout(30000);
    const errors = [], failed = [], workers = new Set();
    page.on('pageerror', error => errors.push(error.message));
    page.on('requestfailed', request => failed.push(request.url()));
    page.on('response', response => { if (response.status() >= 400 && !response.url().endsWith('/favicon.ico')) failed.push(response.url()); });
    page.on('console', message => { if (/Could not create web worker|Falling back to loading web worker/.test(message.text())) errors.push(message.text()); });
    page.on('workercreated', worker => workers.add(new URL(worker.url()).pathname.split('/').pop()));
    await page.goto(`http://127.0.0.1:${server.address().port}/`);
    const results = await page.evaluate(async () => {
      const { ensureMonacoConfigured } = await import('/assets/setupMonaco-CNV-bOx1.js');
      const pending = ensureMonacoConfigured();
      if (pending !== ensureMonacoConfigured()) throw new Error('Concurrent setup should share its promise');
      const monaco = await pending;
      const makeModel = (value, language, filename) => monaco.editor.createModel(value, language, monaco.Uri.parse(`file:///fixture/${filename}`));
      const ts = makeModel('const count: number = "bad";', 'typescript', 'test.ts');
      const tsFactory = await monaco.typescript.getTypeScriptWorker();
      const tsWorker = await tsFactory(ts.uri);
      const diagnostics = await tsWorker.getSemanticDiagnostics(ts.uri.toString());
      const json = makeModel('{ "broken": }', 'json', 'test.json');
      const jsonFactory = await monaco.json.getWorker();
      const jsonWorker = await jsonFactory(json.uri);
      const jsonDiagnostics = await jsonWorker.doValidation(json.uri.toString());
      const css = makeModel('body { color: red; }', 'css', 'test.css');
      const cssClient = monaco.createWebWorker({ label: 'css', createData: { languageId: 'css', options: monaco.css.cssDefaults.options } });
      const cssProxy = await cssClient.withSyncedResources([css.uri]);
      const colors = await cssProxy.findDocumentColors(css.uri.toString());
      const html = makeModel('<div><span>hello</span></div>', 'html', 'test.html');
      const htmlClient = monaco.createWebWorker({ label: 'html', createData: { languageId: 'html', languageSettings: monaco.html.htmlDefaults.options } });
      const htmlProxy = await htmlClient.withSyncedResources([html.uri]);
      const symbols = await htmlProxy.findDocumentSymbols(html.uri.toString());
      const original = makeModel('old line\n', 'plaintext', 'before.txt');
      const modified = makeModel('new line\n', 'plaintext', 'after.txt');
      const diff = monaco.editor.createDiffEditor(document.querySelector('#editor'), { automaticLayout: true });
      diff.setModel({ original, modified });
      const diffReady = new Promise((resolve, reject) => {
        const timer = setTimeout(() => reject(new Error('Editor diff worker did not respond')), 15000);
        const check = () => { if (diff.getLineChanges()?.length) { clearTimeout(timer); resolve(); } };
        diff.onDidUpdateDiff(check); check();
      });
      await diffReady;
      const styled = Boolean([...document.styleSheets].some(sheet => sheet.href?.endsWith('monaco-editor-D3yOdVLr.css') && sheet.cssRules.length));
      const result = { typeError: diagnostics.some(row => row.code === 2322), jsonErrors: jsonDiagnostics.length, colors: colors.length, htmlSymbols: symbols.length, styled, diffChanges: diff.getLineChanges().length };
      diff.dispose(); cssClient.dispose(); htmlClient.dispose();
      [ts, json, css, html, original, modified].forEach(model => model.dispose());
      return result;
    });
    assert.equal(results.typeError, true, 'TypeScript worker reports an actual type error');
    assert.ok(results.jsonErrors > 0, 'JSON worker validates malformed JSON');
    assert.equal(results.colors, 1, 'CSS worker finds the color');
    assert.ok(results.htmlSymbols > 0, 'HTML worker returns document symbols');
    assert.ok(results.styled && results.diffChanges > 0, 'Stylesheet and real diff editor work');
    for (const file of ['editor.worker-Dpt_xPrs.js', 'ts.worker-BwM5Ha3L.js', 'json.worker-c4h5s80L.js', 'css.worker-DyDu5ynT.js', 'html.worker-IWNXhnIC.js']) assert.ok(workers.has(file), `Worker loaded: ${file}`);
    assert.deepEqual(errors, []);
    assert.deepEqual(failed, []);
    console.log('PASS: all five real workers, TypeScript/JSON diagnostics, CSS colors, HTML symbols, diff computation, stylesheet and concurrent setup; no browser or resource errors.');
  } finally { await browser.close(); }
})().catch(error => { console.error(error.stack); process.exitCode = 1; }).finally(() => { server.close(); server.closeAllConnections(); });
