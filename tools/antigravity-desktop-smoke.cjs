const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

console.log('[1/5] Checking Desktop UI vendor catalog and engine normalization...');
const appShellPath = path.join(__dirname, '../frontend/assets/AppShell-BD2qs8dX.js');
const appShellCode = fs.readFileSync(appShellPath, 'utf8');

assert.ok(appShellCode.includes('value: "antigravity"'), 'AppShell must contain antigravity item');
assert.ok(appShellCode.includes('vendor: "google"'), 'AppShell must contain google vendor');
assert.ok(appShellCode.includes('function lingerSessionIsAntigravity'), 'AppShell must define lingerSessionIsAntigravity');
assert.ok(appShellCode.includes('function lingerIsAntigravityClient'), 'AppShell must define lingerIsAntigravityClient');
assert.ok(appShellCode.includes('lingerSessionIsAntigravity(lingerActiveSession.value)'), 'AppShell must handle Antigravity model button text');

console.log('[2/5] Checking Mobile Web vendor catalog and engine options...');
const mobileAppPath = path.join(__dirname, '../src-tauri/src/mobile/web/app.js');
const mobileAppCode = fs.readFileSync(mobileAppPath, 'utf8');

assert.ok(mobileAppCode.includes("value: 'antigravity'"), 'Mobile app must contain antigravity item');
assert.ok(mobileAppCode.includes("vendor: 'google'"), 'Mobile app must contain google vendor');
assert.ok(mobileAppCode.includes('lingerMobileSessionIsAntigravity'), 'Mobile app must define lingerMobileSessionIsAntigravity');
assert.ok(mobileAppCode.includes('/api/antigravity/create'), 'Mobile app must wire /api/antigravity/create route');
assert.ok(mobileAppCode.includes('/api/antigravity/models'), 'Mobile app must query /api/antigravity/models for compose');
assert.ok(mobileAppCode.includes("platNow === 'antigravity'"), 'Mobile chat input must adapt mode peek for antigravity');

console.log('[3/5] Checking Tauri bridge command exports...');
const tauriBridgePath = path.join(__dirname, '../frontend/assets/tauriBridge-BTqWWwpF.js');
const tauriBridgeCode = fs.readFileSync(tauriBridgePath, 'utf8');

assert.ok(tauriBridgeCode.includes('lingerCreateAntigravitySession'), 'tauriBridge must export lingerCreateAntigravitySession');
assert.ok(tauriBridgeCode.includes('lingerListAntigravitySummaries'), 'tauriBridge must export lingerListAntigravitySummaries');
assert.ok(tauriBridgeCode.includes('lingerGetAntigravityStatus'), 'tauriBridge must export lingerGetAntigravityStatus');

console.log('[4/5] Checking More Menu capabilities...');
const moreMenuPath = path.join(__dirname, '../frontend/assets/linger-more-menu.js');
const moreMenuCode = fs.readFileSync(moreMenuPath, 'utf8');

assert.ok(moreMenuCode.includes('antigravity:'), 'more-menu must register antigravity capabilities');
assert.ok(moreMenuCode.includes('Antigravity'), 'more-menu must have Antigravity label');

console.log('[5/5] Checking URI decoding & path extraction simulation...');
function percentDecode(uri) {
  let decoded = decodeURIComponent(uri.trim());
  let stripped = decoded.replace(/^file:\/\/\/?/, '');
  return stripped.replace(/^[a-zA-Z]:/, m => m.toUpperCase());
}

const testUri = 'file:///c%3A/lcc/workspace/empty/linger';
const extracted = percentDecode(testUri);
assert.ok(extracted.toLowerCase().includes('lcc/workspace/empty/linger'), 'Workspace path correctly extracted');
assert.ok(!extracted.includes('%3A'), 'No raw percent codes remain');

console.log('Antigravity desktop integration smoke tests passed successfully!');
