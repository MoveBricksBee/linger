#!/usr/bin/env node
'use strict';

// Source-only fixture: no recovered assets, node_modules, Cargo outputs or npm
// globals are copied. Also checks cache reuse, corruption repair and determinism.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const { spawnSync } = require('node:child_process');
const root = path.resolve(__dirname, '..');
const fixture = fs.mkdtempSync(path.join(os.tmpdir(), 'linger-clean-clone-'));
const tools = path.join(fixture, 'tools');
fs.mkdirSync(path.join(tools, 'frontend-runtime'), { recursive: true });
for (const name of ['package.json', 'package-lock.json', '.npmrc', 'monaco-entry.mjs', 'setup-monaco.mjs']) {
  fs.copyFileSync(path.join(root, 'tools/frontend-runtime', name), path.join(tools, 'frontend-runtime', name));
}
fs.copyFileSync(path.join(root, 'tools/prepare-frontend.cjs'), path.join(tools, 'prepare-frontend.cjs'));

function run(args = [], expectedStatus = 0, env = {}) {
  // Run from an unrelated cwd to cover Cargo's src-tauri working directory.
  const result = spawnSync(process.execPath, [path.join(tools, 'prepare-frontend.cjs'), ...args], {
    cwd: os.tmpdir(), encoding: 'utf8', windowsHide: true, timeout: 180000, env: { ...process.env, ...env },
  });
  assert.equal(result.error, undefined, result.error?.message);
  assert.equal(result.status, expectedStatus, result.stdout + result.stderr);
  return result.stdout + result.stderr;
}

try {
  assert.match(run(['--check'], 1), /missing, stale or corrupt/);
  assert.match(run(), /Built and verified/);
  const manifestPath = path.join(fixture, 'frontend/assets/monaco-runtime-manifest.json');
  const first = JSON.parse(fs.readFileSync(manifestPath));
  assert.equal(Object.keys(first.files).length, 11);
  assert.match(run(['--check']), /complete/);
  assert.match(run([], 0, { npm_config_offline: 'true' }), /complete/);
  assert.match(run(['--force'], 0, { npm_config_offline: 'true' }), /Built and verified/);
  assert.deepEqual(JSON.parse(fs.readFileSync(manifestPath)), first, 'Same source and locked packages generate identical bytes');
  const worker = path.join(fixture, 'frontend/assets/ts.worker-BwM5Ha3L.js');
  fs.writeFileSync(worker, '// corrupt worker');
  assert.match(run(['--check'], 1), /missing, stale or corrupt/);
  assert.match(run([], 0, { npm_config_offline: 'true' }), /Built and verified/);
  assert.deepEqual(JSON.parse(fs.readFileSync(manifestPath)), first);
  fs.unlinkSync(worker);
  assert.match(run(['--check'], 1), /missing, stale or corrupt/);
  assert.match(run([], 0, { npm_config_offline: 'true' }), /Built and verified/);
  fs.appendFileSync(path.join(tools, 'frontend-runtime/setup-monaco.mjs'), '\n// changed build input\n');
  assert.match(run(['--check'], 1), /missing, stale or corrupt/);
  assert.match(run([], 0, { npm_config_offline: 'true' }), /Built and verified/);
  assert.notEqual(JSON.parse(fs.readFileSync(manifestPath)).inputHash, first.inputHash);
  assert.match(run(['--check']), /complete/);
  console.log('PASS: source-only bootstrap, locked dependencies, offline cache, deterministic output, deleted/corrupt worker repair and input invalidation.');
} finally {
  if (path.dirname(path.resolve(fixture)) !== path.resolve(os.tmpdir()) || !path.basename(fixture).startsWith('linger-clean-clone-')) {
    throw new Error(`Refusing to remove unexpected fixture: ${fixture}`);
  }
  fs.rmSync(fixture, { recursive: true, force: true });
}
