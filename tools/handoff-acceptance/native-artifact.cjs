'use strict';
// Build before running node --test. The verifier has a short runtime budget,
// so it checks the native input and executable hashes rather than invoking Cargo.
const fs = require('node:fs');
const { createHash } = require('node:crypto');
const { spawnSync } = require('node:child_process');
const { join, resolve } = require('node:path');

const crate = resolve(__dirname, '../../src-tauri');
const cache = join(crate, 'target/handoff-acceptance');
const manifest = join(cache, 'artifact.json');
const binary = join(cache, process.platform === 'win32' ? 'handoff-tests.exe' : 'handoff-tests');
const hash = file => createHash('sha256').update(fs.readFileSync(file)).digest('hex');

function sourceHash() {
  const sha = createHash('sha256');
  const sources = fs.readdirSync(join(crate, 'src'), { recursive: true })
    .filter(name => name.endsWith('.rs')).sort().map(name => join('src', name));
  for (const name of ['Cargo.toml', 'Cargo.lock', 'build.rs', ...sources]) {
    sha.update(name).update('\0').update(hash(join(crate, name)));
  }
  return sha.digest('hex');
}

function prepare() {
  const sources = sourceHash();
  const result = spawnSync('cargo', [
    'test', '--offline', '--locked', '--bin', 'linger', '--no-run',
    '--config', 'profile.test.package.linger.opt-level=0', '--message-format=json-render-diagnostics',
  ], {
    cwd: crate, encoding: 'utf8', windowsHide: true,
    stdio: ['ignore', 'pipe', 'inherit'], maxBuffer: 64 * 1024 * 1024,
  });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error('Cargo failed to build the handoff tests');
  const artifact = result.stdout.trim().split(/\r?\n/).map(line => JSON.parse(line)).find(
    entry => entry.reason === 'compiler-artifact' && entry.target.name === 'linger' &&
      entry.profile.test && entry.executable);
  if (!artifact || sources !== sourceHash()) throw new Error('Missing artifact or native sources changed during build');
  fs.mkdirSync(cache, { recursive: true });
  fs.copyFileSync(artifact.executable, binary, fs.constants.COPYFILE_FICLONE);
  fs.writeFileSync(manifest, JSON.stringify({ sources, executable: hash(binary) }));
  console.log(binary);
}

function readArtifact() {
  const built = fs.existsSync(manifest) && JSON.parse(fs.readFileSync(manifest, 'utf8'));
  if (!built || !fs.existsSync(binary) || built.executable !== hash(binary) || built.sources !== sourceHash()) {
    throw new Error('Rebuild the current native tests with node tools/handoff-acceptance/native-artifact.cjs');
  }
  return binary;
}

if (require.main === module) prepare();
module.exports = { readArtifact };
