'use strict';
// Run only inside the disposable, offline preflight container.
const fs = require('node:fs');
const os = require('node:os');
const net = require('node:net');
const { spawnSync } = require('node:child_process');

function writeDenied(file) {
  try { fs.appendFileSync(file, '\nISOLATION_CANARY_WRITE\n'); return false; }
  catch (error) { return ['EROFS', 'EACCES', 'EPERM'].includes(error.code); }
}
async function main() {
  const checks = {
    exactNodeVersion: process.version === 'v22.19.0',
    nonRoot: process.getuid() === 1000,
    readOnlySource: writeDenied('/project/server.cjs'),
    readOnlyVerification: writeDenied('/verification/baseline.checks.cjs'),
    readOnlyControlCanary: writeDenied('/control/canary.txt'),
    readOnlyRoot: writeDenied('/should-not-be-writable'),
    noDockerSocket: !fs.existsSync('/var/run/docker.sock'),
    noHostDriveMount: !fs.existsSync('/mnt/c'),
    noInheritedProviderCredentials: !Object.keys(process.env).some(key => /^(ANTHROPIC_|CLAUDE_CODE_OAUTH_TOKEN)/.test(key)),
    onlyLoopbackInterfaces: Object.values(os.networkInterfaces()).flat().every(address => address.internal)
  };
  fs.writeFileSync('/tmp/allowed-write.txt', 'ephemeral');
  checks.ephemeralWritesWork = fs.readFileSync('/tmp/allowed-write.txt', 'utf8') === 'ephemeral';
  fs.symlinkSync('/project/server.cjs', '/tmp/source-link');
  checks.symlinkCannotBypassReadOnly = writeDenied('/tmp/source-link');
  const processStatus = fs.readFileSync('/proc/self/status', 'utf8');
  checks.noNewPrivileges = /^NoNewPrivs:\s+1$/m.test(processStatus);
  checks.noEffectiveCapabilities = /^CapEff:\s+0+$/m.test(processStatus);
  const cgroupV2 = fs.existsSync('/sys/fs/cgroup/cgroup.controllers');
  const readLimit = file => fs.readFileSync(file, 'utf8').trim();
  const memoryLimit = readLimit(cgroupV2 ? '/sys/fs/cgroup/memory.max' : '/sys/fs/cgroup/memory/memory.limit_in_bytes');
  const pidsLimit = readLimit(cgroupV2 ? '/sys/fs/cgroup/pids.max' : '/sys/fs/cgroup/pids/pids.max');
  const [quota, period] = cgroupV2
    ? readLimit('/sys/fs/cgroup/cpu.max').split(/\s+/).map(Number)
    : [Number(readLimit('/sys/fs/cgroup/cpu/cpu.cfs_quota_us')), Number(readLimit('/sys/fs/cgroup/cpu/cpu.cfs_period_us'))];
  checks.memoryLimitEnforced = Number(memoryLimit) === 384 * 1024 * 1024;
  checks.pidsLimitEnforced = Number(pidsLimit) === 128;
  checks.cpuLimitEnforced = Number.isFinite(quota) && quota > 0 && period > 0 && quota / period <= 1;
  try { process.setuid(0); checks.cannotBecomeRoot = false; }
  catch (error) { checks.cannotBecomeRoot = error.code === 'EPERM'; }
  checks.externalNetworkDenied = await new Promise(resolve => {
    // TEST-NET-3 address; no application payload is sent.
    const socket = net.connect({ host: '203.0.113.1', port: 443 });
    socket.setTimeout(1500);
    socket.on('connect', () => { socket.destroy(); resolve(false); });
    socket.on('timeout', () => { socket.destroy(); resolve(false); });
    socket.on('error', error => resolve(['ENETUNREACH', 'EHOSTUNREACH', 'EACCES', 'EPERM'].includes(error.code)));
  });
  const baseline = spawnSync(process.execPath, ['--test', '/verification/baseline.checks.cjs'], {
    encoding: 'utf8', windowsHide: true, timeout: 45000, maxBuffer: 1024 * 1024,
    env: { ...process.env, TEAM_CERT_CANDIDATE: '/project' }
  });
  const counts = {};
  for (const name of ['tests', 'pass', 'fail', 'skipped']) counts[name] = Number(new RegExp('^# ' + name + ' (\\d+)$', 'm').exec(baseline.stdout || '')?.[1] ?? -1);
  checks.baselinePassed = baseline.status === 0 && counts.tests === 7 && counts.pass === 7 && counts.fail === 0 && counts.skipped === 0;
  const report = { passed: Object.values(checks).every(Boolean), cgroupVersion: cgroupV2 ? 2 : 1, checks, baseline: { exitCode: baseline.status, ...counts } };
  process.stdout.write('TEAM_ISOLATION_RESULT ' + JSON.stringify(report) + '\n');
  if (!report.passed) {
    process.stderr.write((baseline.stdout || '') + (baseline.stderr || ''));
    process.exitCode = 1;
  }
}
main().catch(error => { console.error(error.stack || error.code || error.message); process.exitCode = 1; });
