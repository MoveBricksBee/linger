// Check the anonymous phone entry, without a desktop-owned asset cookie.
// An authenticated selector hid old public HTML/scripts in the previous probe.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { pathToFileURL } = require('node:url');
const root = path.resolve(__dirname, '..');
(async () => {
  const settings = JSON.parse(fs.readFileSync(path.join(process.env.APPDATA, 'com.linger.app/settings.json'), 'utf8'));
  const { loadPhoneShell } = await import(pathToFileURL(path.join(root, 'relay/phone-shell.mjs')));
  const shell = loadPhoneShell(), checks = [];
  for (const [asset, expected] of shell.resources) {
    const route = asset === '/index.html' ? '/phone/' : asset;
    const response = await fetch(settings.mobileRelayUrl + route, { cache: 'no-store', signal: AbortSignal.timeout(15000) });
    const bytes = Buffer.from(await response.arrayBuffer());
    checks.push({ route, status: response.status, bytes: bytes.length,
      matches: bytes.equals(expected.bytes), version: response.headers.get('x-linger-phone-version'),
      etagMatches: response.headers.get('etag') === expected.etag });
  }
  const status = async route => (await fetch(settings.mobileRelayUrl + route, { signal: AbortSignal.timeout(10000) })).status;
  const denied = await status('/format-assets/private.js'), unauthApi = await status('/api/state'), identity = await status('/_account/me');
  const result = { ok: checks.every(c => c.status === 200 && c.matches && c.version === shell.version && c.etagMatches)
    && denied === 404 && unauthApi === 401 && identity === 401,
    version: shell.version, checks, privateRouteStatus: denied, unauthApiStatus: unauthApi, unauthIdentityStatus: identity };
  const out = path.join(root, '.linger-recon/mobile-loading-20261102');
  fs.mkdirSync(out, { recursive: true });
  fs.writeFileSync(path.join(out, 'public-resource-result.json'), JSON.stringify(result, null, 2));
  console.log(JSON.stringify(result));
  assert.ok(result.ok, 'Anonymous public shell must match the complete release, including accounts and identity endpoint');
})().catch(error => { console.error(error.message); process.exitCode = 1; });
