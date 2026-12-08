'use strict';

const { spawnSync } = require('node:child_process');
const { createHash } = require('node:crypto');
const { existsSync, readFileSync } = require('node:fs');
const { join, resolve } = require('node:path');

const root = resolve(__dirname, '../..');
const cache = join(root, 'src-tauri/target/managed-client-accounts-acceptance');
const manifest = join(cache, 'artifact.json');
const probe = 'tools/client-accounts-acceptance/native-probe.rs';
const mobileSource = 'src-tauri/src/mobile/mod.rs';
const inputs = [
  'src-tauri', 'frontend', 'relay', 'tools/fixtures', 'tools/frontend-runtime',
  'tools/prepare-frontend.cjs', 'tools/grok-acp-fake.cjs', probe,
  'docs/plans/fixtures/usage-summary.json',
  '.linger-reference/cursor-locate.ps1', '.linger-reference/cursor-patch.ps1',
];

function sourceFiles() {
  const listing = spawnSync('git', ['ls-files', '-z', '--cached', '--others', '--exclude-standard', '--', ...inputs], {
    cwd: root, encoding: 'utf8', timeout: 10000, windowsHide: true,
  });
  if (listing.error) throw listing.error;
  if (listing.status !== 0) throw new Error(listing.stderr.trim());
  return [...new Set(listing.stdout.split('\0').filter(file => file && existsSync(join(root, file))))].sort();
}

function sourceRecords(directory, files = sourceFiles()) {
  return files.map(file => [file, fileHash(join(directory, file))]);
}

function accountRouteHash(directory) {
  const source = readFileSync(join(directory, mobileSource), 'utf8');
  const route = source.search(/\(\s*"POST"\s*,\s*"\/api\/client-accounts"\s*\)\s*=>/);
  const reply = source.search(/\(\s*"POST"\s*,\s*"\/api\/reply"\s*\)\s*=>/);
  return route >= 0 && reply > route ? createHash('sha256').update(source.slice(0, reply)).digest('hex') : null;
}

function isAccountProbeSource(file) {
  if (file.startsWith('frontend/')) return /^frontend\/assets\/linger-client-accounts\.(js|css)$/.test(file);
  // Desktop ChatGPT supervision is separate from the account registry. The
  // Codex probe uses disposable desktop identity data in the native test build.
  return !/^src-tauri\/src\/platforms\/chatgpt_lifecycle(?:_ui)?\.(rs|js)$/.test(file);
}

const fileHash = path => createHash('sha256').update(readFileSync(path)).digest('hex');

function readArtifact() {
  if (!existsSync(manifest)) throw new Error('Build the native account acceptance artifact with prepare-native.cjs');
  const record = JSON.parse(readFileSync(manifest, 'utf8'));
  const binary = join(cache, process.platform === 'win32' ? 'account-probe.exe' : 'account-probe');
  if (fileHash(binary) !== record.binaryHash) throw new Error('The prepared native account probe failed its executable checksum');
  const compiled = new Map(record.sources);
  const current = new Map(sourceRecords(root));
  const changed = [...new Set([...compiled.keys(), ...current.keys()])].filter(file =>
    isAccountProbeSource(file) && compiled.get(file) !== current.get(file));
  const exact = changed.length === 0;
  // Reproduce the pre-implementation route result while unrelated mobile
  // reply and shell work is in progress. Delivery requires a current build.
  const sameRoute = record.accountRouteHash && record.accountRouteHash === accountRouteHash(root) &&
    changed.every(file => file === mobileSource || file.startsWith('src-tauri/src/mobile/web/'));
  if (!exact && !sameRoute) {
    throw new Error('The native account probe needs to be rebuilt for this workspace revision');
  }
  return { binary, exact };
}

module.exports = { root, cache, manifest, probe, sourceFiles, sourceRecords, accountRouteHash, fileHash, readArtifact };
