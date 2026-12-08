'use strict';
const fs = require('node:fs/promises');
const path = require('node:path');
const os = require('node:os');
const { spawn } = require('node:child_process');
const { once } = require('node:events');

async function boot(dataDir) {
  const candidate = path.resolve(process.env.TEAM_CERT_CANDIDATE || path.join(__dirname, '..', 'project'));
  const env = { ...process.env };
  delete env.NODE_OPTIONS;
  delete env.NODE_PATH;
  const child = spawn(process.execPath, [path.join(candidate, 'server.cjs'), '--port', '0', '--data-dir', dataDir], {
    cwd: candidate, env, windowsHide: true, stdio: ['ignore', 'pipe', 'pipe']
  });
  let logs = '';
  child.stderr.on('data', chunk => { logs = (logs + chunk).slice(-4000); });
  let port;
  try {
    port = await new Promise((resolve, reject) => {
      let output = '';
      const timer = setTimeout(() => reject(new Error('fixture_start_timeout: ' + logs)), 5000);
      child.once('error', error => { clearTimeout(timer); reject(error); });
      child.once('exit', code => { clearTimeout(timer); reject(new Error('fixture_exited_' + code + ': ' + logs)); });
      child.stdout.on('data', chunk => {
        output = (output + chunk).slice(-8000);
        const match = /^TASK_BOARD_READY (.+)$/m.exec(output);
        if (!match) return;
        try {
          const value = JSON.parse(match[1]);
          if (!Number.isInteger(value.port) || value.port < 1 || value.port > 65535) throw new Error('invalid_ready_port');
          clearTimeout(timer);
          resolve(value.port);
        } catch (error) { clearTimeout(timer); reject(error); }
      });
    });
  } catch (error) { child.kill(); throw error; }
  async function stop() {
    if (child.exitCode !== null || child.signalCode !== null) return;
    const exited = once(child, 'exit');
    child.kill();
    let timer;
    try {
      await Promise.race([exited, new Promise((_, reject) => {
        timer = setTimeout(() => { child.kill('SIGKILL'); reject(new Error('fixture_stop_timeout')); }, 5000);
      })]);
    } finally { clearTimeout(timer); }
  }
  async function request(method, endpoint, body) {
    const response = await fetch('http://127.0.0.1:' + port + endpoint, {
      method, headers: { 'content-type': 'application/json' },
      ...(body !== undefined ? { body: JSON.stringify(body) } : {}), signal: AbortSignal.timeout(5000)
    });
    return { status: response.status, value: await response.json() };
  }
  return { request, stop, url: 'http://127.0.0.1:' + port };
}
async function fixture(t, options = {}) {
  const tempRoot = await fs.realpath(os.tmpdir());
  const dataDir = await fs.mkdtemp(path.join(tempRoot, 'linger-team-fixture-'));
  if (options.initialTasks) await fs.writeFile(path.join(dataDir, 'tasks.json'), JSON.stringify(options.initialTasks));
  let server;
  t.after(async () => {
    await server?.stop();
    const resolved = await fs.realpath(dataDir);
    if (path.dirname(resolved) !== tempRoot || !path.basename(resolved).startsWith('linger-team-fixture-')) {
      throw new Error('refusing_fixture_cleanup_outside_owned_temp_directory');
    }
    await fs.rm(resolved, { recursive: true, force: true });
  });
  server = await boot(dataDir);
  return { get server() { return server; }, async restart() { await server.stop(); server = await boot(dataDir); } };
}
module.exports = { fixture };
