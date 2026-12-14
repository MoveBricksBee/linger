'use strict';
// Synthetic picker shapes. No browser profile, network, or real account.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const path = require('node:path');
const source = fs.readFileSync(path.join(__dirname, '../src-tauri/src/platforms/antigravity_desktop_ui.js'), 'utf8');
const controls = label => ({
  modelOptions: [{ value: 1, label }],
  selectedModel: { value: 1, label },
  setSelectedModel() {},
});
const fixture = (...layers) => {
  const trigger = { __reactFiberFixture: layers.reduceRight(
    (parent, memoizedProps) => ({ memoizedProps, return: parent }), null) };
  const document = { querySelector: () => trigger, querySelectorAll: () => [] };
  return vm.runInNewContext(source, { document, location: { pathname: '/' } });
};
const outer = { ...controls('Parent model'), userStatus: { email: 'Local@Example.test', organizationId: 'org-1' } };
const inner = controls('Visible model');
const key = JSON.stringify(['local@example.test', 'org-1']);
assert.equal(fixture(outer).accountIdentity().key, key, 'legacy picker');
const modern = fixture(inner, outer);
assert.equal(modern.accountIdentity().key, key, 'status lives above the visible picker');
assert.equal(modern.accountIdentity().label, 'Local@Example.test');
assert.equal(modern.models().modelLabel, 'Visible model', 'model controls still use the visible picker');
assert.equal(fixture(inner).accountIdentity(), null, 'no status cannot register an account');
assert.equal(fixture(inner, { userStatus: outer.userStatus }).accountIdentity(), null, 'unrelated ancestors are not trusted');
assert.equal(fixture({ ...inner, userStatus: null }, outer).accountIdentity(), null, 'empty status does not fall back');
assert.equal(fixture({ ...inner, userStatus: { ...outer.userStatus, isAuthenticated: false } }, outer)
  .accountIdentity(), null, 'sign-out does not fall back');
assert.equal(fixture({ ...inner, userStatus: { email: 'other@example.test', organizationId: 'org-2' } }, outer)
  .accountIdentity().key, JSON.stringify(['other@example.test', 'org-2']), 'nearest status wins');
console.log('Antigravity account identity smoke passed');
