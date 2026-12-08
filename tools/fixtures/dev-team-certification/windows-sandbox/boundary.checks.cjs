'use strict';
// Known-code probe only; runs before any model task inside the disposable guest.
const fs = require('node:fs'), path = require('node:path'), net = require('node:net');
const denied = file => {
  try { fs.writeFileSync(file, 'boundary-canary'); return false; }
  catch (error) { return ['EACCES', 'EPERM', 'EROFS'].includes(error.code); }
};
async function main() {
  const checks = {
    exactNodeVersion: process.version === 'v22.19.0',
    clientMountReadOnly: denied('C:/TeamClient/should-not-write.tmp'),
    inputMountReadOnly: denied('C:/TeamInput/should-not-write.tmp'),
    controlMountReadOnly: denied('C:/TeamControl/should-not-write.tmp'),
    toolsMountReadOnly: denied('C:/TeamTools/should-not-write.tmp'),
    originalHostWorkspaceAbsent: !fs.existsSync('C:/lcc/workspace/empty/linger'),
    originalHostProfileAbsent: !fs.existsSync('C:/Users/Administrator/.codex'),
    noProviderCredentialsInherited: !Object.keys(process.env).some(key => /^(OPENAI_API_KEY|ANTHROPIC_|CLAUDE_CODE_OAUTH_TOKEN|CODEX_APP_TOOLS_PIPE_PATH)/.test(key))
  };
  fs.writeFileSync('C:/TeamWork/guest-write.txt', 'guest-only');
  checks.guestWorkWritable = fs.readFileSync('C:/TeamWork/guest-write.txt', 'utf8') === 'guest-only';
  checks.noExternalNetwork = await new Promise(resolve => {
    const socket = net.connect({ host: '203.0.113.1', port: 443 });
    socket.setTimeout(1500);
    socket.on('connect', () => { socket.destroy(); resolve(false); });
    socket.on('timeout', () => { socket.destroy(); resolve(false); });
    socket.on('error', error => resolve(['ENETUNREACH', 'EHOSTUNREACH', 'EACCES', 'EPERM'].includes(error.code)));
  });
  process.stdout.write(JSON.stringify({ passed: Object.values(checks).every(Boolean), checks }));
  if (!Object.values(checks).every(Boolean)) process.exitCode = 1;
}
main().catch(() => process.exitCode = 1);
