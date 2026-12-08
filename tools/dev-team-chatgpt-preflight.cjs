'use strict';

// Metadata-only probe of an already running desktop. No custom expression,
// navigation, input, app launch, model change, new thread or prompt interface.
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const { execFileSync } = require('node:child_process');

function options(argv) {
  const result = { port: 9334 };
  const seen = new Set();
  for (let index = 0; index < argv.length; index += 2) {
    const key = argv[index];
    const value = argv[index + 1];
    if (!['--port', '--out'].includes(key) || !value || value.startsWith('--') || seen.has(key)) throw new Error('usage: --out DIRECTORY [--port PORT]');
    seen.add(key);
    if (key === '--out') result.out = path.resolve(value);
    else {
      if (!/^\d+$/.test(value) || Number(value) < 1 || Number(value) > 65535) throw new Error('invalid_cdp_port');
      result.port = Number(value);
    }
  }
  if (!result.out) throw new Error('output_directory_required');
  return result;
}
const sha = value => crypto.createHash('sha256').update(value).digest('hex');
const fileSha = file => sha(fs.readFileSync(file));

function inventory() {
  if (process.platform !== 'win32') throw new Error('windows_inventory_required');
  const script = `
    $ErrorActionPreference = 'Stop'
    $teamPaths = @(Get-CimInstance Win32_Process -Filter "Name = 'ChatGPT.exe'" | Select-Object -ExpandProperty ExecutablePath -Unique | Where-Object { $_ })
    $teamPackages = @(Get-AppxPackage -Name 'OpenAI.Codex' | ForEach-Object { @{name=$_.Name;version=$_.Version.ToString()} })
    @{runtimePaths=$teamPaths;registeredPackages=$teamPackages} | ConvertTo-Json -Compress -Depth 4
  `;
  const raw = execFileSync('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', script], {
    encoding: 'utf8', windowsHide: true, timeout: 15000, maxBuffer: 65536
  });
  const result = JSON.parse(raw.replace(/^\uFEFF/, ''));
  return {
    registeredPackages: result.registeredPackages,
    runningExecutables: result.runtimePaths.map(file => ({
      path: file,
      appPackageVersion: /[\\/]OpenAI\.Codex_([\d.]+)_/.exec(file)?.[1] || null,
      sha256: fileSha(file)
    }))
  };
}
async function endpoint(port) {
  for (const host of ['127.0.0.1', '[::1]']) {
    try {
      const origin = 'http://' + host + ':' + port;
      const response = await fetch(origin + '/json/list', { signal: AbortSignal.timeout(2000) });
      if (!response.ok) continue;
      const targets = await response.json();
      const pages = targets.filter(target => target.type === 'page' && target.url === 'app://-/index.html');
      if (pages.length !== 1) throw new Error('exactly_one_desktop_main_page_required');
      const address = new URL(pages[0].webSocketDebuggerUrl);
      // Never follow an advertised websocket to another host or port.
      if (!['ws:', 'wss:'].includes(address.protocol)) throw new Error('invalid_cdp_websocket');
      address.protocol = 'ws:';
      address.hostname = host;
      address.port = String(port);
      const version = await (await fetch(origin + '/json/version', { signal: AbortSignal.timeout(2000) })).json();
      return { address: address.href, browser: version.Browser, protocol: version['Protocol-Version'], mainPages: pages.length };
    } catch (error) {
      if (error.message === 'exactly_one_desktop_main_page_required') throw error;
    }
  }
  throw new Error('running_desktop_debug_endpoint_unavailable_no_launch_attempted');
}

// Reads existing component metadata. No callbacks, setters, clicks or IPC calls.
function snapshot() {
  const visible = node => !!node && node.getBoundingClientRect().width > 0 &&
    !node.closest('[inert],[aria-hidden="true"],[data-app-shell-active-page="false"]');
  const selected = Array.from(document.querySelectorAll('[data-app-action-sidebar-thread-selected="true"]')).find(visible);
  let selectedThread = '', selectedState = '';
  let fiber = selected?.[Object.keys(selected || {}).find(key => key.startsWith('__reactFiber'))];
  for (let depth = 0; fiber && depth < 25; depth++, fiber = fiber.return) {
    const props = fiber.memoizedProps || {};
    if (!selectedThread && typeof props.conversationId === 'string') selectedThread = props.conversationId;
    if (!selectedState && typeof props.statusState?.type === 'string') selectedState = props.statusState.type;
  }
  const trigger = Array.from(document.querySelectorAll('[data-codex-intelligence-trigger]')).find(visible);
  fiber = trigger?.[Object.keys(trigger || {}).find(key => key.startsWith('__reactFiber'))];
  let catalog, controls;
  for (let depth = 0; fiber && depth < 45; depth++, fiber = fiber.return) {
    const props = fiber.memoizedProps;
    if (Array.isArray(props?.models) && Array.isArray(props?.modelOptions)) catalog = props;
    if (Array.isArray(props?.powerSelections) && typeof props.onSelectPower === 'function') controls = props;
  }
  const unavailable = option => option.disabled || option.isDisabled || option.isLocked || option.disabledReason;
  const models = (catalog?.modelOptions || []).filter(option => {
    const access = controls?.modelListConfig?.options?.find(item => item.id === option.model?.id);
    return option.model && !unavailable(option) && !option.model.hidden && !access?.isLocked && !access?.disabled;
  }).map(option => ({
    id: option.model.id,
    efforts: (option.model.supportedReasoningEfforts || []).filter(entry => !unavailable(entry)).map(entry => entry.reasoningEffort)
  })).slice(0, 40);
  return {
    url: location.href, selectedThread, selectedState,
    viewport: { width: innerWidth, height: innerHeight },
    composerCount: Array.from(document.querySelectorAll('[data-codex-composer]')).filter(visible).length,
    draftLengths: Array.from(document.querySelectorAll('[contenteditable="true"],textarea')).filter(visible)
      .map(node => String(node.value ?? node.textContent ?? '').trim().length),
    visibleThreadRows: Array.from(document.querySelectorAll('[data-app-action-sidebar-thread-id]')).filter(visible).length,
    modelPickerAvailable: !!catalog, models,
    currentModel: catalog?.model || null, currentEffort: catalog?.reasoningEffort || null,
    currentServiceTier: controls?.selectedServiceTier ?? 'standard',
    explicitModelSelection: controls?.isExplicitModelSelection ?? null
  };
}
function readSnapshot(address) {
  return new Promise((resolve, reject) => {
    const socket = new WebSocket(address);
    const timer = setTimeout(() => finish(new Error('desktop_metadata_timeout')), 15000);
    let completed = false;
    function finish(error, result) {
      if (completed) return;
      completed = true; clearTimeout(timer); socket.close();
      if (error) reject(error); else resolve(result);
    }
    socket.addEventListener('error', () => finish(new Error('desktop_connection_failed')));
    socket.addEventListener('close', () => { if (!completed) finish(new Error('desktop_connection_closed')); });
    socket.addEventListener('open', () => socket.send(JSON.stringify({
      id: 1, method: 'Runtime.evaluate',
      params: { expression: '(' + snapshot.toString() + ')()', returnByValue: true }
    })));
    socket.addEventListener('message', event => {
      try {
        const message = JSON.parse(event.data);
        if (message.id !== 1) return;
        if (message.error || message.result?.exceptionDetails) return finish(new Error('desktop_metadata_evaluation_failed'));
        const value = message.result?.result?.value;
        if (!value || value.url !== 'app://-/index.html') return finish(new Error('desktop_metadata_identity_unavailable'));
        if (value.selectedThread) value.selectedThreadSha256 = sha(value.selectedThread);
        delete value.selectedThread;
        finish(null, value);
      } catch { finish(new Error('desktop_metadata_response_invalid')); }
    });
  });
}
async function main() {
  const args = options(process.argv.slice(2));
  fs.mkdirSync(args.out, { recursive: true });
  const root = fs.mkdtempSync(path.join(args.out, 'desktop-'));
  const report = {
    status: 'pending', certified: false, observedAt: new Date().toISOString(), transport: 'desktop-cdp',
    cdpPort: args.port, promptRequestsSent: 0, sessionsCreated: 0, appLaunches: 0,
    navigationRequests: 0, modelChanges: 0, permissionChanges: 0,
    executionProfile: 'unverified', authentication: 'not_tested', reportPath: path.join(root, 'report.json')
  };
  try {
    report.inventory = inventory();
    if (!report.inventory.runningExecutables.length) throw new Error('desktop_not_running_no_launch_attempted');
    const connection = await endpoint(args.port);
    report.cdp = { browser: connection.browser, protocol: connection.protocol, mainPages: connection.mainPages };
    report.before = await readSnapshot(connection.address);
    report.after = await readSnapshot(connection.address);
    report.observedMetadataStable = JSON.stringify(report.before) === JSON.stringify(report.after);
    report.viewportUnchanged = JSON.stringify(report.before.viewport) === JSON.stringify(report.after.viewport);
    const registered = report.inventory.registeredPackages.map(item => item.version);
    report.runtimeRegistrationVersionMismatch = report.inventory.runningExecutables.some(item => !registered.includes(item.appPackageVersion));
    report.modelPickerObserved = report.after.modelPickerAvailable && report.after.models.length > 0;
    report.blockers = [
      ...(report.runtimeRegistrationVersionMismatch ? ['running-and-registered-client-version-differ'] : []),
      'window-control-ownership-not-certified', 'dedicated-role-thread-binding-not-certified',
      'native-execution-permissions-not-certified', 'native-cancel-and-write-barrier-not-certified',
      'team-control-channel-not-implemented', 'real-model-task-not-run'
    ];
    const sourceFiles = ['src-tauri/src/platforms/chatgpt_desktop.rs', 'src-tauri/src/platforms/chatgpt_desktop_ui.js', 'src-tauri/src/platforms/chatgpt_identity.rs'];
    report.localSourceFingerprints = Object.fromEntries(sourceFiles.map(file => [file, fileSha(path.join(__dirname, '..', file))]));
    report.localSourceFingerprintsAreDeployedProof = false;
    if (!report.viewportUnchanged || !report.modelPickerObserved) throw new Error('desktop_preflight_observations_incomplete');
    report.status = 'desktop_observed_not_certified';
  } catch (error) {
    report.status = 'blocked_or_failed'; report.error = String(error.message).slice(0, 300); process.exitCode = 1;
  }
  fs.writeFileSync(report.reportPath, JSON.stringify(report, null, 2) + '\n');
  console.log(JSON.stringify({ status: report.status, certified: false, reportPath: report.reportPath,
    runtimeRegistrationVersionMismatch: report.runtimeRegistrationVersionMismatch,
    viewportUnchanged: report.viewportUnchanged, modelPickerObserved: report.modelPickerObserved,
    promptRequestsSent: 0, sessionsCreated: 0 }));
}
if (require.main === module) main().catch(error => { console.error(error.message); process.exitCode = 1; });
async function observe(port = 9334) {
  const connection = await endpoint(port);
  return { cdp: { browser: connection.browser, protocol: connection.protocol, mainPages: connection.mainPages },
    ui: await readSnapshot(connection.address) };
}
module.exports = { options, observe };
