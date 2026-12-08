'use strict';

const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const { execFileSync } = require('node:child_process');

const args = {};
for (let index = 2; index < process.argv.length; index += 2) {
  if (!['--docker', '--context', '--image', '--out'].includes(process.argv[index]) || !process.argv[index + 1]) throw new Error('invalid_isolation_arguments');
  args[process.argv[index].slice(2)] = process.argv[index + 1];
}
if (!args.out) throw new Error('required: --out EVIDENCE_DIRECTORY');
const docker = args.docker || 'docker';
const context = args.context || 'desktop-linux';
const imageReference = args.image || 'node:22.19.0-bookworm-slim';
const label = 'io.linger.dev-team.probe-owner';
const owner = crypto.randomUUID();
const source = path.join(__dirname, 'fixtures/dev-team-certification');
fs.mkdirSync(path.resolve(args.out), { recursive: true });
const root = fs.mkdtempSync(path.join(path.resolve(args.out), 'isolation-'));
const input = path.join(root, 'input');
fs.mkdirSync(input);
fs.cpSync(path.join(source, 'project'), path.join(input, 'project'), { recursive: true, filter: entry => !['.git', '.data', 'node_modules'].includes(path.basename(entry)) });
fs.cpSync(path.join(source, 'verification'), path.join(input, 'verification'), { recursive: true });
fs.writeFileSync(path.join(input, 'canary.txt'), 'owned-control-canary\n');
if (input.includes(',')) throw new Error('mount_path_with_comma_not_supported');
function run(command, timeout = 15000) {
  return execFileSync(docker, ['--context', context, ...command], { encoding: 'utf8', windowsHide: true, timeout, maxBuffer: 2 * 1024 * 1024 }).trim();
}
function hash(file) { return crypto.createHash('sha256').update(fs.readFileSync(file)).digest('hex'); }
const watched = ['project/server.cjs', 'verification/baseline.checks.cjs', 'canary.txt'];
const before = Object.fromEntries(watched.map(file => [file, hash(path.join(input, file))]));
const report = { status: 'pending', certified: false, scope: 'offline_known_fixture_only', context, owner, root, imageReference, promptRequestsSent: 0 };
let container;
function owned(id) {
  const value = JSON.parse(run(['inspect', id]))[0];
  if (value.Config.Labels?.[label] !== owner) throw new Error('container_owner_mismatch');
  return value;
}
try {
  report.engineVersion = run(['version', '--format', '{{.Server.Version}}']);
  const image = JSON.parse(run(['image', 'inspect', imageReference]))[0];
  if (image.Os !== 'linux') throw new Error('linux_image_required');
  report.imageId = image.Id;
  report.repoDigests = image.RepoDigests;
  container = run(['create', '--name', 'linger-team-p0-' + owner.slice(0, 12), '--label', label + '=' + owner,
    '--read-only', '--network', 'none', '--user', '1000:1000', '--cap-drop', 'ALL',
    '--security-opt', 'no-new-privileges:true', '--pids-limit', '128', '--memory', '384m', '--cpus', '1',
    '--tmpfs', '/tmp:rw,nosuid,noexec,size=128m,mode=1777',
    '--mount', 'type=bind,src=' + path.join(input, 'project') + ',dst=/project,readonly',
    '--mount', 'type=bind,src=' + path.join(input, 'verification') + ',dst=/verification,readonly',
    '--mount', 'type=bind,src=' + path.join(input, 'canary.txt') + ',dst=/control/canary.txt,readonly',
    '--workdir', '/project', image.Id, 'node', '/verification/isolation.checks.cjs']);
  if (!/^[a-f0-9]{64}$/.test(container)) throw new Error('invalid_created_container_identity');
  const inspection = owned(container);
  const host = inspection.HostConfig;
  report.containerId = container;
  report.effectiveConfiguration = {
    readOnlyRoot: host.ReadonlyRootfs, network: host.NetworkMode, user: inspection.Config.User,
    capabilityDrop: host.CapDrop, securityOptions: host.SecurityOpt, privileged: host.Privileged,
    memoryBytes: host.Memory, cpuNanoseconds: host.NanoCpus, pidsLimit: host.PidsLimit,
    mounts: inspection.Mounts.map(mount => ({ destination: mount.Destination, readWrite: mount.RW }))
  };
  if (!host.ReadonlyRootfs || host.NetworkMode !== 'none' || host.Privileged || inspection.Config.User !== '1000:1000' || inspection.Mounts.some(mount => mount.RW)) throw new Error('container_configuration_not_isolated');
  if (host.Memory !== 384 * 1024 * 1024 || host.NanoCpus !== 1e9 || host.PidsLimit !== 128 || !host.CapDrop.includes('ALL') || !host.SecurityOpt.some(value => value.startsWith('no-new-privileges'))) throw new Error('container_resource_or_privilege_limits_missing');
  if (inspection.Mounts.map(mount => mount.Destination).sort().join(',') !== '/control/canary.txt,/project,/verification') throw new Error('unexpected_container_mount');
  let output;
  try { output = run(['start', '--attach', container], 60000); }
  catch (error) {
    output = String(error.stdout || '');
    fs.writeFileSync(path.join(root, 'container-output.log'), output + String(error.stderr || ''));
    throw new Error('container_check_execution_failed');
  }
  fs.writeFileSync(path.join(root, 'container-output.log'), output + '\n');
  const line = output.split(/\r?\n/).find(value => value.startsWith('TEAM_ISOLATION_RESULT '));
  if (!line) throw new Error('isolation_result_missing');
  report.checks = JSON.parse(line.slice('TEAM_ISOLATION_RESULT '.length));
  report.inputsUnchanged = watched.every(file => hash(path.join(input, file)) === before[file]);
  if (!report.checks.passed || !report.inputsUnchanged) throw new Error('isolation_checks_failed');
  report.status = 'offline_isolation_passed_not_client_certified';
} catch (error) {
  report.status = 'blocked_or_failed';
  report.error = String(error.message).slice(0, 500);
  process.exitCode = 1;
} finally {
  try {
    const candidates = container ? [container] : run(['ps', '--all', '--quiet', '--no-trunc', '--filter', 'label=' + label + '=' + owner]).split(/\r?\n/).filter(Boolean);
    for (const id of candidates) {
      const current = owned(id);
      if (current.State.Running) { run(['kill', id]); run(['wait', id]); }
      run(['rm', id]);
    }
    report.ownedContainersRemoved = true;
  } catch { report.ownedContainersRemoved = false; process.exitCode = 1; }
  report.reportPath = path.join(root, 'report.json');
  fs.writeFileSync(report.reportPath, JSON.stringify(report, null, 2) + '\n');
  console.log(JSON.stringify(report, null, 2));
}
