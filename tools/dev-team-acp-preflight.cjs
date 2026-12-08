'use strict';

// Metadata/auth/initialize only. Never creates a session or sends a model prompt.
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const crypto = require('node:crypto');
const { spawn, spawnSync } = require('node:child_process');
const readline = require('node:readline');

function options(argv) {
  const result = {};
  for (let index = 0; index < argv.length; index += 2) {
    if (!['--adapter', '--claude', '--out'].includes(argv[index]) || !argv[index + 1]) throw new Error('invalid_preflight_arguments');
    if (result[argv[index].slice(2)]) throw new Error('duplicate_preflight_argument');
    result[argv[index].slice(2)] = path.resolve(argv[index + 1]);
  }
  if (!result.adapter || !result.claude || !result.out) throw new Error('required: --adapter ENTRY --claude EXE --out DIRECTORY');
  return result;
}
function digest(file) { return fs.existsSync(file) ? crypto.createHash('sha256').update(fs.readFileSync(file)).digest('hex') : null; }
function configSnapshot() {
  const home = os.homedir();
  return Object.fromEntries(['.claude.json', '.claude/settings.json', '.claude/.credentials.json'].map(name => [name, digest(path.join(home, name))]));
}
function safeEnvironment(profile) {
  const allowed = new Set(['systemroot', 'windir', 'comspec', 'pathext', 'path', 'temp', 'tmp', 'userprofile', 'appdata', 'localappdata', 'programfiles', 'programfiles(x86)', 'programdata', 'lang', 'lc_all']);
  return {
    ...Object.fromEntries(Object.entries(process.env).filter(([key]) => allowed.has(key.toLowerCase()))),
    CLAUDE_CONFIG_DIR: profile,
    CLAUDE_AGENT_ACP_PROTOCOL: 'v1',
    DISABLE_AUTOUPDATER: '1',
    CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: '1'
  };
}
function authStatus(executable, env) {
  const result = spawnSync(executable, ['auth', 'status'], { env, encoding: 'utf8', windowsHide: true, timeout: 10000, maxBuffer: 65536 });
  try {
    const value = JSON.parse(result.stdout);
    return {
      exitCode: result.status,
      loggedIn: typeof value.loggedIn === 'boolean' ? value.loggedIn : null,
      authMethod: ['none', 'claude.ai', 'oauth_token', 'api_key', 'api_key_helper', 'third_party'].includes(value.authMethod) ? value.authMethod : 'unknown'
    };
  } catch { return { exitCode: result.status, loggedIn: null, authMethod: 'unreported', rawOutputSuppressed: true }; }
}
function until(test, milliseconds) {
  return new Promise((resolve, reject) => {
    const interval = setInterval(() => { if (test()) { clearInterval(interval); clearTimeout(timer); resolve(); } }, 25);
    const timer = setTimeout(() => { clearInterval(interval); reject(new Error('preflight_wait_timeout')); }, milliseconds);
  });
}

async function main() {
  const args = options(process.argv.slice(2));
  const expected = require('./fixtures/dev-team-certification/acp-tooling/package.json').dependencies['@agentclientprotocol/claude-agent-acp'];
  const lockPath = path.join(__dirname, 'fixtures/dev-team-certification/acp-tooling/package-lock.json');
  const lock = JSON.parse(fs.readFileSync(lockPath, 'utf8'));
  const target = require('./fixtures/dev-team-certification/target.json');
  const adapterRoot = path.resolve(path.dirname(args.adapter), '..');
  const adapter = JSON.parse(fs.readFileSync(path.join(adapterRoot, 'package.json'), 'utf8'));
  if (adapter.name !== '@agentclientprotocol/claude-agent-acp' || adapter.version !== expected) throw new Error('adapter_version_mismatch');
  const toolingModules = path.resolve(adapterRoot, '..', '..');
  const sdk = JSON.parse(fs.readFileSync(path.join(toolingModules, '@anthropic-ai/claude-agent-sdk/package.json'), 'utf8'));
  const protocol = JSON.parse(fs.readFileSync(path.join(toolingModules, '@agentclientprotocol/sdk/package.json'), 'utf8'));
  for (const metadata of [adapter, sdk, protocol]) {
    if (lock.packages['node_modules/' + metadata.name]?.version !== metadata.version) throw new Error('locked_dependency_version_mismatch');
  }
  const before = configSnapshot();
  fs.mkdirSync(args.out, { recursive: true });
  const runRoot = fs.mkdtempSync(path.join(args.out, 'probe-'));
  const profile = path.join(runRoot, 'profile');
  const workspace = path.join(runRoot, 'workspace');
  fs.mkdirSync(profile);
  fs.mkdirSync(workspace);
  const env = { ...safeEnvironment(profile), CLAUDE_CODE_EXECUTABLE: args.claude };
  const versionRun = spawnSync(args.claude, ['--version'], { env, encoding: 'utf8', timeout: 10000, windowsHide: true });
  if (versionRun.status !== 0) throw new Error('native_version_probe_failed');
  if (versionRun.stdout.trim().split(/\s+/)[0] !== target.client.observedLocalVersion) throw new Error('native_target_version_mismatch');
  const report = {
    status: 'preflight_in_progress', certified: false,
    adapterVersion: adapter.version, agentSdkVersion: sdk.version, protocolSdkVersion: protocol.version,
    adapterEntrySha256: digest(args.adapter), dependencyLockSha256: digest(lockPath),
    nativeVersion: versionRun.stdout.trim().slice(0, 100), nativeExecutableOverride: args.claude,
    nativeExecutableSha256: digest(args.claude), profile, workspace,
    defaultAuth: authStatus(args.claude, { ...process.env, DISABLE_AUTOUPDATER: '1', CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: '1' }),
    freshConfigAuth: authStatus(args.claude, env),
    requestedProtocolVersion: 1, promptRequestsSent: 0, sessionsCreated: 0,
    secretEnvironmentInherited: false, receivedMethods: [], rejectedClientRequests: 0,
    stderrBytes: 0, protocolRawOutputStored: false
  };
  const child = spawn(process.execPath, [args.adapter], { cwd: workspace, env, windowsHide: true, stdio: ['pipe', 'pipe', 'pipe'] });
  let init, rpcError, authKind, readError, exited = false;
  child.once('error', () => { readError = 'adapter_spawn_failed'; });
  child.once('exit', (code, signal) => { exited = true; report.adapterExit = { code, signal }; });
  child.stderr.on('data', chunk => { report.stderrBytes += chunk.length; });
  const lines = readline.createInterface({ input: child.stdout });
  lines.on('line', line => {
    let value;
    try { value = JSON.parse(line); } catch { readError = 'non_json_protocol_output'; return; }
    if (value.id === 1 && !value.method) {
      if (value.error) rpcError = value.error.code;
      else init = value.result;
    }
    if (typeof value.method === 'string') {
      const method = value.method.slice(0, 100);
      if (!report.receivedMethods.includes(method) && report.receivedMethods.length < 30) report.receivedMethods.push(method);
      if (value.method === '_auth/status_update') {
        const kind = value.params?.authStatus?.kind;
        authKind = ['none', 'claude', 'claude_ai', 'api_key', 'oauth_token', 'gateway', 'external'].includes(kind) ? kind : 'unrecognized';
      }
      if (value.id !== undefined) {
        report.rejectedClientRequests += 1;
        child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id: value.id, error: { code: -32601, message: 'Client operations disabled in metadata-only preflight' } }) + '\n');
      }
    }
  });
  child.stdin.on('error', () => {});
  try {
    child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'initialize', params: {
      protocolVersion: 1, clientCapabilities: { fs: { readTextFile: false, writeTextFile: false }, terminal: false },
      clientInfo: { name: 'linger-dev-team-preflight', version: '0.1.0' }
    } }) + '\n');
    await until(() => init || rpcError !== undefined || readError || exited, 15000);
    if (rpcError !== undefined) throw new Error('initialize_rpc_error_' + rpcError);
    if (readError || !init) throw new Error(readError || 'adapter_exited_before_initialize');
    report.initialize = {
      protocolVersion: init.protocolVersion,
      agentName: String(init.agentInfo?.name || '').slice(0, 100),
      agentVersion: String(init.agentInfo?.version || '').slice(0, 100),
      capabilityKeys: Object.keys(init.agentCapabilities || {}).sort(),
      authMethodIds: (init.authMethods || []).map(value => String(value.id).slice(0, 60))
    };
    if (init.protocolVersion !== 1 || init.agentInfo?.version !== expected) throw new Error('negotiated_identity_mismatch');
    await until(() => authKind || exited, 7000).catch(() => {});
    report.adapterAuthKind = authKind || 'unreported';
    report.status = 'initialize_passed_not_certified';
  } catch (error) {
    report.status = 'initialize_failed';
    report.error = error.message;
    process.exitCode = 1;
  } finally {
    child.stdin.end();
    await until(() => exited, 7000).catch(async () => {
      report.forcedAdapterStop = true;
      child.kill();
      await until(() => exited, 3000).catch(() => { report.adapterStopUnconfirmed = true; });
    });
    lines.close();
    report.originalConfigurationUnchanged = JSON.stringify(before) === JSON.stringify(configSnapshot());
    if (!report.originalConfigurationUnchanged || report.adapterStopUnconfirmed) { report.status = 'preflight_blocked'; process.exitCode = 1; }
    report.modelExecutionCompatibility = 'not_run';
    report.isolatedAuthentication = 'not_run';
    report.reportPath = path.join(runRoot, 'report.json');
    fs.writeFileSync(report.reportPath, JSON.stringify(report, null, 2) + '\n');
    console.log(JSON.stringify(report, null, 2));
  }
}

if (require.main === module) main().catch(error => { console.error(error.message); process.exitCode = 1; });
module.exports = { safeEnvironment, options };
