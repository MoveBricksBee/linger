// Real HTTP/WebSocket round trips against a private fixture, never a desktop.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const http = require('node:http');
const { execFile } = require('node:child_process');
const { promisify } = require('node:util');
const { WebSocketServer } = require(require.resolve('ws', {
  paths: [path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core')]
}));
const run = promisify(execFile);
const launcher = path.resolve(__dirname, 'install-chatgpt-control-launcher.ps1');
const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'linger-control-health-'));
const runner = path.join(directory, 'fixture.ps1');
const report = path.join(directory, 'old-success.json');
fs.writeFileSync(report, JSON.stringify({ status: 'connected_and_renderer_verified', checkedAt: '2000-01-01' }));
fs.writeFileSync(runner, `param($LauncherPath, [int]$FixturePort, $ReportPath, [switch]$NoClient)
$ErrorActionPreference = 'Stop'
function Get-AppxPackage { [pscustomobject]@{Version=[version]'26.1027.3384.0'} }
function Get-CimInstance {
    if (-not $NoClient) {
        [pscustomobject]@{ProcessId=123;ExecutablePath='C:\\fixture\\ChatGPT.exe';CommandLine='ChatGPT.exe'}
        [pscustomobject]@{ProcessId=124;ExecutablePath='C:\\fixture\\ChatGPT.exe';CommandLine='ChatGPT.exe --type=renderer'}
    }
}
& $LauncherPath -Port $FixturePort -CheckOnly -ReportPath $ReportPath
`);
let scenario = 'healthy';
let port;
let requests = 0;
const server = http.createServer((request, response) => {
  assert.equal(request.url, '/json/list');
  response.setHeader('Content-Type', 'application/json');
  response.end(JSON.stringify(scenario === 'offline' ? [] : [{
    type: 'page', url: 'app://-/index.html',
    webSocketDebuggerUrl: `ws://127.0.0.1:${port}/desktop`
  }]));
});
const sockets = new WebSocketServer({ server });
sockets.on('connection', socket => {
  socket.on('message', raw => {
    const request = JSON.parse(raw);
    assert.equal(request.method, 'Runtime.evaluate');
    assert.equal(request.params.expression, '({ok: true, url: location.href})');
    assert.equal(request.params.returnByValue, true);
    requests++;
    const reply = scenario === 'cdp-error'
      ? { id: request.id, error: { code: -32000, message: 'fixture renderer unavailable' } }
      : { id: request.id, result: { result: { value: { ok: true,
        url: scenario === 'wrong-window' ? 'app://-/index.html?initialRoute=avatar' : 'app://-/index.html' } } } };
    if (scenario === 'events-and-fragments') {
      socket.send(JSON.stringify({ method: 'Runtime.executionContextCreated', params: {} }));
      const text = JSON.stringify(reply);
      socket.send(text.slice(0, 30), { fin: false });
      socket.send(text.slice(30), { fin: true });
    } else socket.send(JSON.stringify(reply));
  });
  socket.on('error', () => {});
});

(async () => {
  try {
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    port = server.address().port;
    for (const name of ['healthy', 'events-and-fragments', 'wrong-window', 'cdp-error', 'offline', 'no-client']) {
      scenario = name === 'no-client' ? 'offline' : name;
      const args = ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', runner,
        '-LauncherPath', launcher, '-FixturePort', String(port), '-ReportPath', report];
      if (name === 'no-client') args.push('-NoClient');
      const { stdout } = await run('powershell.exe', args, { windowsHide: true, timeout: 25000 });
      const result = JSON.parse(stdout.replace(/^\uFEFF/, ''));
      const healthy = ['healthy', 'events-and-fragments'].includes(name);
      assert.equal(result.health.rendererVerified, healthy);
      assert.equal(result.health.endpointAvailable, !['offline', 'no-client'].includes(name));
      assert.equal(result.health.restartRequired, !healthy && name !== 'no-client');
      assert.equal(result.health.status, healthy ? 'connected_and_renderer_verified'
        : name === 'no-client' ? 'client_not_connected' : 'client_restart_required');
      assert.equal(result.health.runningMainProcesses.length, name === 'no-client' ? 0 : 1);
      assert.equal(result.health.modelPromptsSent, 0);
      assert.equal(result.health.registeredVersion, '26.1027.3384.0');
      assert.notEqual(result.health.checkedAt, '2000-01-01', 'Never reuse a saved success report');
      console.log('PASS: ' + name);
    }
    assert.equal(requests, 4, 'Only read-only renderer evaluations were sent');
  } finally {
    for (const socket of sockets.clients) socket.terminate();
    await new Promise(resolve => sockets.close(resolve));
    await new Promise(resolve => server.close(resolve));
    // Only remove the exact private directory returned by mkdtempSync.
    assert.equal(path.dirname(directory), path.resolve(os.tmpdir()));
    assert.ok(path.basename(directory).startsWith('linger-control-health-'));
    fs.rmSync(directory, { recursive: true, force: true });
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
