// Cross-process wait persistence -> actual shipped phone unread calculation.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const vm = require('node:vm');
const { spawnSync } = require('node:child_process');
const root = path.resolve(__dirname, '..');
const fixture = path.join(os.tmpdir(), 'linger-unread-restart-' + process.pid + '.json');
try {
  const result = spawnSync('cargo', ['test', '--manifest-path', path.join(root, 'src-tauri/Cargo.toml'),
    'waiting_read_identity_survives_process_restarts', '--', '--nocapture'], {
    cwd: root, env: { ...process.env, LINGER_TEST_WAIT_RESTART_OUTPUT: fixture },
    encoding: 'utf8', windowsHide: true, timeout: 300000,
  });
  if (result.status !== 0) throw Error((result.stdout || '') + (result.stderr || '') + (result.error || ''));
  const data = JSON.parse(fs.readFileSync(fixture, 'utf8'));
  const source = fs.readFileSync(path.join(root, 'src-tauri/src/mobile/web/app.js'), 'utf8');
  const extract = name => {
    const start = source.indexOf('function ' + name + '(');
    assert.ok(start >= 0, name);
    let depth = 0;
    for (let index = source.indexOf('{', start); index < source.length; index++) {
      if (source[index] === '{') depth++;
      if (source[index] === '}' && --depth === 0) return source.slice(start, index + 1);
    }
    throw Error('Unclosed function: ' + name);
  };
  const context = vm.createContext({});
  vm.runInContext(extract('lingerMobileStatusIsGrokBotIdleOnline') + '\n' + extract('lingerMobileUnreadSessions'), context);
  for (const snapshot of data.restarts) {
    assert.equal(context.lingerMobileUnreadSessions(snapshot.sessionRuntimeStatuses, data.seen).length, 0,
      'The same already-read wait must stay read after each backend process restart');
  }
  assert.equal(context.lingerMobileUnreadSessions(data.fresh.sessionRuntimeStatuses, data.seen).join(), 's-restart',
    'A genuinely new answer, including identical text, must still become unread');
  console.log('PASS: 3 backend process restarts preserve phone read state; new answer remains unread; timeout windows reset.');
} finally {
  fs.rmSync(fixture, { force: true });
}
