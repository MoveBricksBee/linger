// Opt-in native inventory probe. Uses isolated projects and sends no model prompt.
'use strict';
const cp = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const crypto = require('node:crypto');
const executable = process.argv[2];
if (!executable || !path.isAbsolute(executable)) throw Error('Pass the absolute path to the Claude Code executable');
const root = fs.mkdtempSync(path.join(os.tmpdir(), 'linger-native-skills-'));
async function initialize(disabled) {
  fs.writeFileSync(path.join(root, '.claude/settings.local.json'), JSON.stringify(disabled ? { skillOverrides: { 'linger-inventory-probe': 'off' } } : {}));
  const child = cp.spawn(executable, ['--input-format', 'stream-json', '--output-format', 'stream-json', '--verbose', '--setting-sources', 'project,local'],
    { cwd: root, windowsHide: true, detached: process.platform !== 'win32', stdio: ['pipe', 'pipe', 'pipe'] });
  child.stdout.setEncoding('utf8');
  let buffer = '', timer;
  try {
    return await new Promise((resolve, reject) => {
      timer = setTimeout(() => reject(Error('Native initialization timed out')), 20000);
      child.stdout.on('data', chunk => {
        buffer += chunk.toString('utf8');
        const lines = buffer.split('\n'); buffer = lines.pop();
        for (const line of lines) {
          let row; try { row = JSON.parse(line); } catch { continue; }
          if (row.type !== 'control_response') continue;
          const response = row.response?.response;
          if (!Array.isArray(response?.commands)) return reject(Error('Native host did not return a command inventory'));
          resolve(response.commands.some(command => command.name === 'linger-inventory-probe'));
        }
      });
      child.stderr.resume();
      child.on('error', reject);
      child.on('exit', code => reject(Error('Native host exited before inventory, code ' + code)));
      child.stdin.write(JSON.stringify({ type: 'control_request', request_id: 'inventory-init', request: { subtype: 'initialize' } }) + '\n');
    });
  } finally {
    clearTimeout(timer);
    if (child.pid && child.exitCode === null) {
      if (process.platform === 'win32') cp.spawnSync('taskkill', ['/pid', String(child.pid), '/t', '/f'], { windowsHide: true, stdio: 'ignore', timeout:5000 });
      else { try {process.kill(-child.pid,'SIGTERM');} catch {} }
    }
    child.stdin.destroy(); child.stdout.destroy(); child.stderr.destroy();
    if (child.exitCode === null && child.signalCode === null) {
      await new Promise(resolve=>{
        const exitTimer=setTimeout(resolve,2000);
        child.once('exit',()=>{clearTimeout(exitTimer);resolve();});
      });
    }
    if (process.platform !== 'win32' && child.pid && child.exitCode === null && child.signalCode === null) {
      try {process.kill(-child.pid,'SIGKILL');} catch {}
      await new Promise(resolve=>{
        const exitTimer=setTimeout(resolve,2000);
        child.once('exit',()=>{clearTimeout(exitTimer);resolve();});
      });
    }
    if (child.pid && child.exitCode === null && child.signalCode === null) throw Error('Owned native host did not exit');
  }
}
(async () => {
  try {
    const skill = path.join(root, '.claude/skills/linger-inventory-probe'); fs.mkdirSync(skill, { recursive: true });
    fs.writeFileSync(path.join(skill, 'SKILL.md'), '---\nname: linger-inventory-probe\ndescription: Isolated inventory capability fixture\n---\nInventory fixture only.\n');
    const version = cp.spawnSync(executable, ['--version'], { windowsHide: true, encoding: 'utf8', timeout: 10000 }).stdout?.trim();
    const visibleBefore = await initialize(false), visibleAfterOff = await initialize(true), visibleRestored = await initialize(false);
    console.log(JSON.stringify({ os: process.platform, version, checkedAt: new Date().toISOString(),productionWriteCertified:false,
      executableSha256:crypto.createHash('sha256').update(fs.readFileSync(executable)).digest('hex'),
      visibleBefore, visibleAfterOff, visibleRestored, commandHidingSupported: visibleBefore && !visibleAfterOff && visibleRestored,
      scope: 'Isolated command discovery only. Automatic invocation, explicit invocation and ACP remain unverified.' }, null, 2));
  } finally {
    if (!path.resolve(root).startsWith(path.resolve(os.tmpdir()) + path.sep)) throw Error('Invalid fixture cleanup target');
    fs.rmSync(root, { recursive: true, maxRetries: 8, retryDelay: 200 });
  }
})().catch(error => { console.error(error.message); process.exitCode = 1; });
