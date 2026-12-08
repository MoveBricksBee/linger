#!/usr/bin/env node
'use strict';

// No private recovery artifacts or globally installed npm modules are used here.
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const crypto = require('node:crypto');
const { spawnSync } = require('node:child_process');

const root = path.resolve(__dirname, '..');
const tooling = path.join(__dirname, 'frontend-runtime');
const assets = path.join(root, 'frontend', 'assets');
const manifestFile = path.join(assets, 'monaco-runtime-manifest.json');
const inputFiles = [__filename, ...['package.json', 'package-lock.json', '.npmrc', 'monaco-entry.mjs', 'setup-monaco.mjs'].map(name => path.join(tooling, name))];
const required = ['monaco-editor-D3yOdVLr.js', 'monaco-editor-D3yOdVLr.css', 'setupMonaco-CNV-bOx1.js', 'editor.main-B7eWfbW1.js', 'editor.worker-Dpt_xPrs.js', 'css.worker-DyDu5ynT.js', 'html.worker-IWNXhnIC.js', 'json.worker-c4h5s80L.js', 'ts.worker-BwM5Ha3L.js', 'monaco-LICENSE.txt', 'monaco-ThirdPartyNotices.txt'];
const hash = data => crypto.createHash('sha256').update(data).digest('hex');
const inputHash = () => hash(Buffer.concat(inputFiles.map(file => fs.readFileSync(file))));

function validManifest(fingerprint) {
  try {
    const manifest = JSON.parse(fs.readFileSync(manifestFile, 'utf8'));
    return manifest.inputHash === fingerprint && required.every(name =>
      manifest.files[name] && hash(fs.readFileSync(path.join(assets, name))) === manifest.files[name]);
  } catch { return false; }
}

function installDependencies() {
  const lockHash = hash(fs.readFileSync(path.join(tooling, 'package-lock.json')));
  const stamp = path.join(tooling, 'node_modules', '.linger-lock-sha256');
  try {
    if (fs.readFileSync(stamp, 'utf8') === lockHash) {
      for (const name of ['esbuild', 'monaco-editor']) {
        const installed = JSON.parse(fs.readFileSync(path.join(tooling, 'node_modules', name, 'package.json')));
        const expected = JSON.parse(fs.readFileSync(path.join(tooling, 'package.json'))).dependencies[name];
        if (installed.version !== expected) throw new Error('Dependency version changed');
      }
      return;
    }
  } catch { /* First build, changed lockfile, or incomplete install. */ }
  console.log('[frontend] Installing locked build dependencies (npm ci)…');
  // npm.cmd needs cmd.exe on Windows. This fixed command has no interpolated input.
  const windows = process.platform === 'win32';
  const result = spawnSync(windows ? (process.env.ComSpec || 'cmd.exe') : 'npm',
    windows ? ['/d', '/s', '/c', 'npm ci --no-audit --no-fund'] : ['ci', '--no-audit', '--no-fund'],
    { cwd: tooling, stdio: 'inherit', windowsHide: true });
  if (result.error || result.status !== 0) {
    throw new Error(`npm ci failed. Install Node.js 20+ with npm and check registry connectivity. ${result.error?.message || ''}`);
  }
  fs.writeFileSync(stamp, lockHash);
}

async function main() {
  const args = process.argv.slice(2);
  if (args.some(arg => !['--check', '--force'].includes(arg))) throw new Error('Usage: node tools/prepare-frontend.cjs [--check | --force]');
  if (Number(process.versions.node.split('.')[0]) < 20) throw new Error('Node.js 20+ is required to prepare frontend assets.');
  const fingerprint = inputHash();
  if (!args.includes('--force') && validManifest(fingerprint)) {
    console.log('[frontend] Monaco runtime is complete and matches the locked build inputs.');
    return;
  }
  if (args.includes('--check')) throw new Error('Frontend runtime is missing, stale or corrupt. Run: node tools/prepare-frontend.cjs');
  installDependencies();
  const esbuild = require(path.join(tooling, 'node_modules', 'esbuild'));
  const stage = fs.mkdtempSync(path.join(os.tmpdir(), 'linger-monaco-'));
  try {
    const common = { absWorkingDir: tooling, bundle: true, format: 'esm', platform: 'browser', target: ['es2020'], minify: true, legalComments: 'inline', logLevel: 'warning' };
    await esbuild.build({ ...common, entryPoints: [path.join(tooling, 'monaco-entry.mjs')], outfile: path.join(stage, required[0]), loader: { '.ttf': 'dataurl' } });
    for (const [file, entry] of Object.entries({
      'editor.worker-Dpt_xPrs.js': 'editor/editor.worker.js',
      'css.worker-DyDu5ynT.js': 'language/css/css.worker.js',
      'html.worker-IWNXhnIC.js': 'language/html/html.worker.js',
      'json.worker-c4h5s80L.js': 'language/json/json.worker.js',
      'ts.worker-BwM5Ha3L.js': 'language/typescript/ts.worker.js',
    })) {
      await esbuild.build({ ...common, entryPoints: [path.join(tooling, 'node_modules/monaco-editor/esm/vs', entry)], outfile: path.join(stage, file) });
    }
    fs.copyFileSync(path.join(tooling, 'setup-monaco.mjs'), path.join(stage, 'setupMonaco-CNV-bOx1.js'));
    fs.writeFileSync(path.join(stage, 'editor.main-B7eWfbW1.js'), 'export * from "./monaco-editor-D3yOdVLr.js";\n');
    for (const [source, destination] of [['LICENSE', 'monaco-LICENSE.txt'], ['ThirdPartyNotices.txt', 'monaco-ThirdPartyNotices.txt']]) {
      fs.copyFileSync(path.join(tooling, 'node_modules', 'monaco-editor', source), path.join(stage, destination));
    }
    const files = {};
    for (const name of required) {
      const bytes = fs.readFileSync(path.join(stage, name));
      if (!bytes.length) throw new Error(`Generated asset is empty: ${name}`);
      files[name] = hash(bytes);
    }
    fs.mkdirSync(assets, { recursive: true });
    for (const name of required) fs.copyFileSync(path.join(stage, name), path.join(assets, name));
    // Written last: an interrupted build never qualifies as a complete runtime.
    fs.writeFileSync(manifestFile, JSON.stringify({ inputHash: fingerprint, files }, null, 2) + '\n');
    console.log(`[frontend] Built and verified ${required.length} runtime files from locked npm dependencies.`);
  } finally {
    if (path.dirname(path.resolve(stage)) !== path.resolve(os.tmpdir()) || !path.basename(stage).startsWith('linger-monaco-')) {
      throw new Error(`Refusing to remove unexpected staging path: ${stage}`);
    }
    fs.rmSync(stage, { recursive: true, force: true });
  }
}

main().catch(error => { console.error(`[frontend] ${error.stack || error}`); process.exitCode = 1; });
