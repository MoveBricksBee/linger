'use strict';

const { spawn, spawnSync } = require('node:child_process');
const fs = require('node:fs');
const { homedir, tmpdir } = require('node:os');
const { dirname, join } = require('node:path');
const { createInterface } = require('node:readline');
const { root, cache, manifest, probe, sourceFiles, sourceRecords, accountRouteHash, fileHash, readArtifact } = require('./native-artifact.cjs');

async function cargoTest(snapshot) {
  const cargoBin = join(homedir(), '.cargo/bin', process.platform === 'win32' ? 'cargo.exe' : 'cargo');
  const command = fs.existsSync(cargoBin) ? cargoBin : 'cargo';
  const args = ['--config', 'profile.dev.package."*".opt-level=0', 'test', '--locked', '--offline',
    '--manifest-path', 'src-tauri/Cargo.toml', '--no-run', '--message-format=json', '-j', '8'];
  const unix = process.platform !== 'win32';
  const build = spawn(command, args, {
    cwd: snapshot,
    env: { ...process.env, CARGO_TARGET_DIR: process.env.LINGER_ACCOUNT_ACCEPTANCE_TARGET || join(root, 'src-tauri/target'),
      CARGO_PROFILE_DEV_DEBUG: '0', CARGO_PROFILE_DEV_OPT_LEVEL: '0' },
    detached: unix,
    windowsHide: true,
    stdio: ['ignore', 'pipe', 'inherit'],
  });
  let timedOut = false;
  function terminateBuild() {
    if (build.exitCode !== null || build.signalCode !== null || !build.pid) return;
    if (unix) {
      try { process.kill(-build.pid, 'SIGKILL'); } catch (error) { if (error.code !== 'ESRCH') throw error; }
    } else {
      spawnSync('taskkill', ['/pid', String(build.pid), '/T', '/F'], { windowsHide: true, timeout: 5000 });
    }
  }
  const timeout = setTimeout(() => { timedOut = true; terminateBuild(); }, 300000);
  const signals = ['SIGINT', 'SIGTERM'];
  for (const signal of signals) process.on(signal, terminateBuild);
  let executable;
  const messages = createInterface({ input: build.stdout });
  messages.on('line', line => {
    let message;
    try { message = JSON.parse(line); } catch { console.error(line); return; }
    if (message.reason === 'compiler-message' && message.message.rendered) process.stderr.write(message.message.rendered);
    if (message.reason === 'compiler-artifact' && message.target.name === 'linger' && message.profile.test && message.executable) {
      executable = message.executable;
    }
  });
  try {
    const status = await new Promise((resolve, reject) => { build.once('error', reject); build.once('close', resolve); });
    if (timedOut) throw new Error('Cargo did not finish preparing the account probe within five minutes');
    if (status !== 0 || !executable) throw new Error(`Cargo did not produce the Linger test executable (exit ${status})`);
    return executable;
  } finally {
    clearTimeout(timeout);
    for (const signal of signals) process.off(signal, terminateBuild);
    messages.close();
  }
}

async function prepare() {
  const snapshot = fs.mkdtempSync(join(tmpdir(), 'linger-managed-accounts-build-'));
  try {
    const files = sourceFiles();
    for (const file of files) {
      const destination = join(snapshot, file);
      fs.mkdirSync(dirname(destination), { recursive: true });
      fs.copyFileSync(join(root, file), destination);
    }
    // Supply the generated frontend runtime already used by the workspace build.
    const assets = join(root, 'frontend/assets');
    for (const file of fs.readdirSync(assets)) {
      if (/^(monaco-|setupMonaco-|editor\.main-)|\.worker-/.test(file)) {
        fs.copyFileSync(join(assets, file), join(snapshot, 'frontend/assets', file));
      }
    }

    const sources = sourceRecords(snapshot, files);
    const routeHash = accountRouteHash(snapshot);
    fs.appendFileSync(join(snapshot, 'src-tauri/src/mobile/mod.rs'),
      `\n#[cfg(test)]\n#[path = "../../../${probe}"]\nmod managed_account_acceptance;\n`);
    const executable = await cargoTest(snapshot);
    fs.mkdirSync(cache, { recursive: true });
    const binary = join(cache, process.platform === 'win32' ? 'account-probe.exe' : 'account-probe');
    fs.copyFileSync(executable, binary);
    fs.writeFileSync(manifest, JSON.stringify({ binaryHash: fileHash(binary), sources, accountRouteHash: routeHash }) + '\n');
    const artifact = readArtifact();
    console.log(`Prepared ${artifact.binary}${artifact.exact ? '' : ' (matching account route snapshot)'}`);
  } finally {
    fs.rmSync(snapshot, { recursive: true, force: true });
  }
}

prepare().catch(error => { console.error(error); process.exitCode = 1; });
