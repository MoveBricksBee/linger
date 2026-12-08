'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const source = fs.readFileSync(process.env.LINGER_MOBILE_APP || path.join(__dirname, '../src-tauri/src/mobile/web/app.js'), 'utf8');
const start = source.indexOf('  async function api(path, body, options = {}) {');
const end = source.indexOf('\n  window.lingerMobileApi = api;', start);
assert.ok(start > 0 && end > start);
(async () => {
  const cases = [
    { status: 429, body: '<html>Too Many Requests</html>', headers: { 'Retry-After': '7' }, message: /请求过于频繁/, retry: 7000 },
    { status: 429, body: '{"ok":false,"error":"请 9 秒后重试","retryAfterMs":9000}', message: /请 9 秒/, retry: 9000 },
    { status: 429, body: '', headers: { 'Retry-After': 'Wed, 21 Oct 2015 07:28:00 GMT' }, message: /请求过于频繁/, retry: 0 },
    { status: 500, body: '{"error":"desktop refused"}', message: /desktop refused/, retry: 0 },
    { status: 429, body: '{"deliveryUnknown":true,"error":"uncertain"}', message: /uncertain/, retry: 0, unknown: true },
  ];
  for (const fixture of cases) {
    const sandbox = { netInflight: 0, paintNet() {}, withAuth: p => p, showToast() {}, token: '', Date, Math,
      fetch: async () => new Response(fixture.body, { status: fixture.status, headers: fixture.headers }) };
    const api = vm.runInNewContext(source.slice(start, end) + '\napi', sandbox);
    await assert.rejects(api('/api/reply', { text: 'fixture' }), error => {
      assert.match(error.message, fixture.message);
      assert.equal(error.status, fixture.status);
      assert.equal(error.retryAfterMs, fixture.retry);
      assert.equal(error.deliveryUnknown, !!fixture.unknown);
      return true;
    });
    assert.equal(sandbox.netInflight, 0);
  }
  console.log(JSON.stringify({ ok: true, cases: cases.length }));
})().catch(error => { console.error(error); process.exitCode = 1; });
